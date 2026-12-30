//! The first time a coding agent with a rozi extension is on screen, a toast says what the
//! extension adds. Shown once per agent and install.

use std::path::Path;

use tui_lipan::prelude::*;

use crate::AppRoot;
use crate::pane::pty_events::{ToastBody, notify_offer, toast_may_be_up};
use crate::state::ToastChannel;

struct Hint {
    /// The built-in agent definition.
    agent: &'static str,
    /// The extension's manifest id, and its repository's name.
    extension: &'static str,
    title: &'static str,
    offer: &'static str,
}

const HINTS: [Hint; 3] = [
    Hint {
        agent: "claude",
        extension: "claude-rozi-sessions",
        title: "Claude Code works in rozi already",
        offer: "An extension can also list each conversation and reopen yours when a session is \
                restored.",
    },
    Hint {
        agent: "codex",
        extension: "codex-rozi-sessions",
        title: "Codex works in rozi already",
        offer: "An extension can also list each thread and reopen yours when a session is \
                restored.",
    },
    Hint {
        agent: "antigravity",
        extension: "antigravity-rozi-sessions",
        title: "Antigravity works in rozi already",
        offer: "An extension can also reopen your conversation when a session is restored.",
    },
];

fn shown_file(agent: &str) -> String {
    format!("agent-extension-hint-{agent}")
}

/// The agents whose hint this install has not shown. None on Windows, where the extensions cannot
/// tell which program a pane runs.
pub(crate) fn due_at_startup() -> Vec<&'static str> {
    if cfg!(windows) {
        return Vec::new();
    }
    let env = crate::platform::paths::PlatformEnv::from_process();
    crate::platform::paths::state_dir_if_available(&env)
        .map(|dir| due_in(&dir))
        .unwrap_or_default()
}

fn due_in(state_dir: &Path) -> Vec<&'static str> {
    HINTS
        .iter()
        .map(|hint| hint.agent)
        .filter(|agent| !state_dir.join(shown_file(agent)).exists())
        .collect()
}

/// Record the hint as shown. Creating the file is the claim, so of several clients one shows it.
fn claim(agent: &str) -> bool {
    let env = crate::platform::paths::PlatformEnv::from_process();
    crate::platform::paths::private_state_dir(&env).is_ok_and(|dir| {
        crate::platform::persist::create_private_file(&dir.join(shown_file(agent)), false).is_ok()
    })
}

/// Show the hint for the agent in the focused pane, once nothing else holds the screen. It also
/// waits out other toasts, such as the reminder a skipped tour leaves.
///
/// Checked after every update, so it costs one emptiness test once every hint was shown.
pub(crate) fn show_if_due(ctx: &mut Context<AppRoot>) -> bool {
    if ctx.state.agent_extension_hints_due.is_empty()
        || ctx.state.welcome_due
        || ctx.state.usage_count_notice_due
        || ctx.state.tutorial_active()
        || ctx.state.has_modal_overlay()
        || !ctx.state.current().session_attached
    {
        return false;
    }
    let Some(hint) = focused_agent_hint(&ctx.state) else {
        return false;
    };
    if toast_may_be_up(&ctx.state) {
        return false;
    }
    ctx.state
        .agent_extension_hints_due
        .retain(|agent| *agent != hint.agent);
    // An extension already here, or turned off by name, needs no suggestion now or later.
    if !claim(hint.agent) || known_to_user(hint.extension) {
        return false;
    }
    notify_offer(
        ctx,
        ToastChannel::AgentExtension,
        hint.title,
        ToastBody::new(hint.offer).hint("Click to see it"),
        crate::Msg::ExtensionsOpenReport(hint.extension),
    );
    true
}

fn focused_agent_hint(state: &crate::state::State) -> Option<&'static Hint> {
    let attachment = state.current();
    // A guest's extensions do not run beside the owner's agents.
    if attachment.is_read_only()
        || attachment
            .shared
            .as_ref()
            .is_some_and(|shared| shared.is_guest())
    {
        return None;
    }
    let (id, scratch) = state.focused_pane_target()?;
    let pane = crate::pane::lifecycle::find_pane_in_namespace(state, id, scratch)?;
    // A remote session can run on Windows too. Only its paths say so here.
    if pane
        .server_cwd_ref()
        .is_some_and(crate::platform::paths::is_windows_path_shape)
    {
        return None;
    }
    let agent = &pane.terminal.detected_agent.as_ref()?.agent.id;
    HINTS.iter().find(|hint| {
        hint.agent == agent.as_str() && state.agent_extension_hints_due.contains(&hint.agent)
    })
}

fn known_to_user(extension: &str) -> bool {
    // An unreadable config is reported where it is edited. Suggest nothing on top of that.
    let Ok(user) = crate::config::read_user_extension_config() else {
        return true;
    };
    user.disabled.iter().any(|id| id.trim() == extension)
        || crate::config::scan_extensions_with_user_config(&user)
            .entries()
            .iter()
            .any(|entry| entry.id.as_deref() == Some(extension))
}

#[cfg(test)]
mod tests {
    use tui_lipan::TestBackend;

    use super::*;
    use crate::Msg;
    use crate::pane::pty_events::ToastKey;
    use crate::session::protocol::{AgentIdentity, DetectedAgent, DetectedAgentState};

    /// The hint is checked after every message. This one does nothing by itself.
    const ANY: Msg = Msg::ExtensionsInstallErrorScrollBy(0);

    fn client_beside(agent: &str) -> TestBackend<AppRoot> {
        let mut backend = TestBackend::new(AppRoot::default());
        let state = backend.state_mut();
        state.agent_extension_hints_due = HINTS.iter().map(|hint| hint.agent).collect();
        let attachment = state.current_mut();
        attachment.session_attached = true;
        let pane = &mut attachment.workspaces[0].panes[0];
        pane.terminal.detected_agent = Some(DetectedAgent {
            agent: AgentIdentity::new(agent, agent).into(),
            state: DetectedAgentState::Idle,
            blocker: None,
        });
        // The session's host, not the machine the test runs on, decides whether to offer.
        pane.terminal.cwd = Some("/src/app".to_string());
        let id = pane.id;
        attachment.focused_pane = Some(id);
        backend
    }

    fn hint(backend: &TestBackend<AppRoot>) -> Option<String> {
        backend
            .state()
            .replaceable_toasts
            .get(&ToastKey::Channel(ToastChannel::AgentExtension))
            .map(|toast| toast.content().to_string())
    }

    fn state_dir() -> std::path::PathBuf {
        let env = crate::platform::paths::PlatformEnv::from_process();
        crate::platform::paths::private_state_dir(&env).unwrap()
    }

    fn forget_shown() {
        for hint in &HINTS {
            let _ = std::fs::remove_file(state_dir().join(shown_file(hint.agent)));
        }
    }

    #[test]
    fn an_agents_first_visit_offers_its_extension_once_after_the_tour() {
        crate::test_support::on_large_stack(|| {
            let _persist = crate::test_support::lock_persisted_state();
            let _config = crate::test_support::lock_config_file();
            forget_shown();
            let mut backend = client_beside("codex");
            let mut tour = crate::state::TutorialState::welcome();
            tour.first_launch = true;
            backend.state_mut().tutorial = Some(tour);
            backend.dispatch(ANY).unwrap();
            assert_eq!(hint(&backend), None, "the tour keeps it back");

            backend.dispatch(Msg::CloseWelcome).unwrap();
            backend.dispatch(ANY).unwrap();
            assert_eq!(hint(&backend), None, "so does the reminder it leaves");
            backend.state_mut().replaceable_toasts.clear();
            backend.dispatch(ANY).unwrap();
            let shown = hint(&backend).expect("the hint follows the tour");
            assert!(shown.starts_with("Codex works in rozi already"), "{shown}");
            assert_eq!(due_in(&state_dir()), ["claude", "antigravity"]);

            // A client that started before the other one showed it stays quiet too.
            let mut second = client_beside("codex");
            second.dispatch(ANY).unwrap();
            assert_eq!(hint(&second), None);
            forget_shown();
        });
    }

    #[test]
    fn no_hint_for_an_extension_turned_off_or_a_session_that_cannot_use_it() {
        crate::test_support::on_large_stack(|| {
            let _persist = crate::test_support::lock_persisted_state();
            let _config = crate::test_support::lock_config_file();
            forget_shown();
            let path = crate::config::config_path();
            let original = std::fs::read(&path).ok();

            let mut windows_host = client_beside("claude");
            windows_host.state_mut().current_mut().workspaces[0].panes[0]
                .terminal
                .cwd = Some(r"C:\src\app".to_string());
            windows_host.dispatch(ANY).unwrap();
            let mut viewer = client_beside("claude");
            viewer.state_mut().current_mut().reconnect_read_only = true;
            viewer.dispatch(ANY).unwrap();
            assert_eq!((hint(&windows_host), hint(&viewer)), (None, None));
            assert_eq!(due_in(&state_dir()).len(), 3, "a later session can show it");

            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                "[extensions]\ndisabled = [\"claude-rozi-sessions\"]\n",
            )
            .unwrap();
            let mut turned_off = client_beside("claude");
            turned_off.dispatch(ANY).unwrap();
            let quiet = hint(&turned_off);
            match original {
                Some(original) => std::fs::write(&path, original).unwrap(),
                None => std::fs::remove_file(&path).unwrap(),
            }
            assert_eq!(quiet, None);
            forget_shown();
        });
    }

    #[test]
    fn the_offered_report_opens_when_the_index_arrives_unless_the_user_moved_on() {
        crate::test_support::on_large_stack(|| {
            let _config = crate::test_support::lock_config_file();
            let index = || -> Vec<crate::extension_catalog::CatalogEntry> {
                let entry = |repository: &str, id: &str| {
                    serde_json::json!({
                        "repository": repository,
                        "source": format!("https://github.com/{repository}.git"),
                        "commit": "5b5c8b9323e260a7c10a63d792274ca155d51e26",
                        "manifest_path": "extension.toml",
                        "id": id,
                        "title": id,
                        "description": "",
                        "version": "0.1.0",
                        "api": 1,
                        "min_rozi": null,
                        "platforms": [],
                        "homepage": null,
                        "stars": 0,
                        "updated_at": "2026-09-21T00:00:00Z",
                        "commands": 0,
                        "services": 1,
                        "agents": 0,
                        "sidebar_tabs": 0,
                        "navigation_targets": 0,
                        "suggested_keybindings": 0
                    })
                };
                serde_json::from_value(serde_json::json!([
                    entry("someone/lookalike", "claude-rozi-sessions"),
                    entry("tui-lipan/claude-rozi-sessions", "claude-rozi-sessions"),
                ]))
                .unwrap()
            };
            let opened_report = |moved_on: bool| {
                let mut backend = TestBackend::new(AppRoot::default());
                backend
                    .dispatch(Msg::ExtensionsOpenReport("claude-rozi-sessions"))
                    .unwrap();
                if moved_on {
                    backend.dispatch(Msg::ExtensionsTabSelected(1)).unwrap();
                }
                let epoch = backend.state().extensions.as_ref().unwrap().catalog_epoch;
                backend
                    .dispatch(Msg::ExtensionsCatalogLoaded {
                        epoch,
                        result: Ok(index()),
                    })
                    .unwrap();
                let extensions = backend.state().extensions.as_ref().unwrap();
                extensions
                    .catalog_detail
                    .as_ref()
                    .map(|detail| detail.entry.repository.clone())
            };
            assert_eq!(
                opened_report(false).as_deref(),
                Some("tui-lipan/claude-rozi-sessions")
            );
            assert_eq!(opened_report(true), None);
        });
    }
}
