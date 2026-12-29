//! The `[[agents]]` file model, and its validation into [`AgentDefinition`]s.
//!
//! One path serves three sources - the built-in catalog, `config.toml`, and an `extension.toml` -
//! so an agent Rozi ships and an agent you declare are validated by the same rules and can express
//! the same things.

use serde::Deserialize;

use super::definition::{
    AgentDefinition, AgentHistory, AgentStateOutcome, AgentStateRule, LaunchPrompt, MatchScope,
    MatchSource, Pattern, normalized_name, normalized_path,
};

/// A file that carries nothing but agent definitions - the embedded built-in catalog.
///
/// `base` is deliberately not part of the public `[[agents]]` surface: a base rule applies to
/// every agent that has not opted out, so one bad needle there would misread every pane at once.
/// A definition that wants a shared vocabulary of its own restates it, as `claude` does.
#[derive(Debug, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct AgentsFile {
    pub(super) base: Vec<AgentStateSpec>,
    pub(super) agents: Vec<AgentSpec>,
}

#[derive(Clone, Debug, Deserialize, Default, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AgentSpec {
    pub id: Option<String>,
    pub label: Option<String>,
    /// Whether the shared base rules apply. Defaults to `true`.
    pub base: Option<bool>,
    pub r#match: AgentMatchSpec,
    /// Executables that start this agent, tried in order. Unset keeps a built-in's; otherwise
    /// `match.names` are tried, though not every name an agent runs under starts one.
    pub launch: Option<Vec<String>>,
    pub states: Vec<AgentStateSpec>,
    pub resume: Option<AgentResumeSpec>,
    /// Whether Rozi may scroll this agent's transcript to read it. Unset keeps a built-in's
    /// setting; otherwise history may be read.
    pub history: Option<AgentHistorySpec>,
    /// Which launch arguments carry a prompt. Unset keeps a built-in's rule; `false` drops it.
    pub launch_prompt: Option<AgentLaunchPromptSpec>,
    /// Whether text typed in while the agent works becomes a follow-up. Unset keeps a built-in's
    /// setting; otherwise it does not.
    pub follow_ups: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum AgentLaunchPromptSpec {
    Rule(AgentLaunchPromptRuleSpec),
    Disabled(bool),
}

#[derive(Clone, Debug, Deserialize, Default, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AgentLaunchPromptRuleSpec {
    pub subcommands: Vec<String>,
    pub flags: Vec<String>,
    pub options: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum AgentHistorySpec {
    /// No synthetic input is ever sent to read history.
    None,
    /// The mouse wheel may scroll the transcript to read it.
    MouseScroll,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum AgentResumeSpec {
    Command(AgentResumeCommandSpec),
    Disabled(bool),
}

#[derive(Clone, Debug, Deserialize, Default, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AgentResumeCommandSpec {
    pub argv: Vec<String>,
    /// What to run when `argv` is refused because the conversation is still running elsewhere.
    pub attach: Vec<String>,
    /// What to run instead of `argv` for a conversation the agent's own hooks reported.
    pub reported: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Default, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AgentMatchSpec {
    pub names: Vec<String>,
    pub paths: Vec<String>,
}

impl AgentMatchSpec {
    fn is_empty(&self) -> bool {
        self.names.is_empty() && self.paths.is_empty()
    }
}

#[derive(Clone, Debug, Deserialize, Default, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AgentStateSpec {
    pub state: Option<String>,
    pub scope: Option<String>,
    pub screen: Option<PatternGroupSpec>,
    pub title: Option<PatternGroupSpec>,
    pub outranks_reports: bool,
    pub blocker: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Default, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct PatternGroupSpec {
    pub all_of: Vec<String>,
    pub any_of: Vec<String>,
    pub none_of: Vec<String>,
    /// Whether the needles in this group are regular expressions rather than literals.
    pub regex: bool,
}

impl PatternGroupSpec {
    fn is_empty(&self) -> bool {
        self.all_of.is_empty() && self.any_of.is_empty()
    }
}

/// Where a batch of specs came from, for both id namespacing and legible warnings.
#[derive(Clone, Copy, Debug)]
pub enum AgentOrigin<'a> {
    Builtin,
    Config,
    /// An extension's manifest. Its agent ids are namespaced `<extension>.<id>`, which is also why
    /// an extension can never displace a built-in agent's identity.
    Extension(&'a str),
}

impl AgentOrigin<'_> {
    fn describe(&self) -> String {
        match self {
            Self::Builtin => "built-in agent".to_string(),
            Self::Config => "agent".to_string(),
            Self::Extension(id) => format!("extension `{id}` agent"),
        }
    }

    fn public_id(&self, id: &str) -> String {
        match self {
            Self::Extension(extension) => format!("{extension}.{id}"),
            _ => id.to_string(),
        }
    }
}

fn valid_local_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_')
}

/// Validate one batch of specs.
///
/// `inherit` supplies match rules to a definition that declares none, which is what lets a config
/// entry retune a built-in agent's screen patterns without restating how to recognize its process.
/// Every rejection is reported; a definition is dropped whole rather than loaded in a surprising
/// partial form, but one invalid *rule* only costs that rule.
pub fn build_definitions(
    raw: Vec<AgentSpec>,
    origin: AgentOrigin<'_>,
    inherit: &[AgentDefinition],
    warnings: &mut Vec<String>,
) -> Vec<AgentDefinition> {
    let noun = origin.describe();
    let mut built: Vec<AgentDefinition> = Vec::new();
    for spec in raw {
        let local = spec.id.as_deref().unwrap_or_default().trim().to_string();
        if !valid_local_id(&local) {
            warnings.push(format!(
                "Ignored {noun} with invalid id `{local}` (expected lowercase letters, digits, `-`, or `_`)"
            ));
            continue;
        }
        let id = origin.public_id(&local);
        if built.iter().any(|existing| existing.id() == id) {
            warnings.push(format!("Ignored duplicate {noun} `{id}`"));
            continue;
        }
        let inherited = inherit.iter().find(|candidate| candidate.id() == id);

        let (names, paths) = if spec.r#match.is_empty() {
            match inherited {
                Some(inherited) => (inherited.names.clone(), inherited.paths.clone()),
                None => {
                    warnings.push(format!(
                        "Ignored {noun} `{id}` with no `match.names` or `match.paths`: nothing could ever match it"
                    ));
                    continue;
                }
            }
        } else {
            (
                spec.r#match
                    .names
                    .iter()
                    .map(|name| normalized_name(name))
                    .filter(|name| !name.is_empty())
                    .collect(),
                spec.r#match
                    .paths
                    .iter()
                    .map(|path| normalized_path(path))
                    .filter(|path| !path.is_empty())
                    .collect(),
            )
        };

        let states = spec
            .states
            .into_iter()
            .filter_map(|state| build_state_rule(state, &noun, &id, warnings))
            .collect();
        let (resume_argv, attach_argv, reported_resume_argv) = match spec.resume {
            Some(AgentResumeSpec::Command(resume)) => {
                let argv = validate_resume_argv(resume.argv, &noun, &id, warnings);
                let attach = argv
                    .as_ref()
                    .and_then(|_| validate_attach_argv(resume.attach, &noun, &id, warnings));
                let reported = argv
                    .as_ref()
                    .and_then(|_| validate_reported_argv(resume.reported, &noun, &id, warnings));
                (argv, attach, reported)
            }
            Some(AgentResumeSpec::Disabled(false)) => (None, None, None),
            Some(AgentResumeSpec::Disabled(true)) => {
                warnings.push(format!(
                    "Ignored {noun} `{id}` resume capability: use a resume table or `resume = false`"
                ));
                (None, None, None)
            }
            None => (
                inherited.and_then(|definition| definition.resume_argv.clone()),
                inherited.and_then(|definition| definition.attach_argv.clone()),
                inherited.and_then(|definition| definition.reported_resume_argv.clone()),
            ),
        };

        let launch_prompt = match spec.launch_prompt {
            Some(AgentLaunchPromptSpec::Rule(rule)) => Some(LaunchPrompt {
                subcommands: rule.subcommands,
                flags: rule.flags,
                options: rule.options,
            }),
            Some(AgentLaunchPromptSpec::Disabled(false)) => None,
            Some(AgentLaunchPromptSpec::Disabled(true)) => {
                warnings.push(format!(
                    "Ignored {noun} `{id}` launch_prompt: use a launch_prompt table or `launch_prompt = false`"
                ));
                None
            }
            None => inherited.and_then(|definition| definition.launch_prompt.clone()),
        };

        let launch = match spec.launch {
            Some(launch) => launch
                .into_iter()
                .map(|program| program.trim().to_string())
                .filter(|program| !program.is_empty())
                .collect(),
            None => inherited
                .map(|definition| definition.launch.clone())
                .unwrap_or_else(|| names.clone()),
        };
        let label = spec
            .label
            .map(|label| label.trim().to_string())
            .filter(|label| !label.is_empty())
            .unwrap_or_else(|| id.clone());
        built.push(AgentDefinition {
            identity: crate::session::protocol::AgentIdentity::new(id, label).into(),
            names,
            paths,
            launch,
            base: spec.base.unwrap_or(true),
            states,
            resume_argv,
            attach_argv,
            reported_resume_argv,
            history: match spec.history {
                Some(AgentHistorySpec::MouseScroll) => AgentHistory::MouseScroll,
                Some(AgentHistorySpec::None) => AgentHistory::None,
                None => {
                    inherited.map_or_else(AgentHistory::default, |definition| definition.history)
                }
            },
            launch_prompt,
            follow_ups: spec
                .follow_ups
                .unwrap_or_else(|| inherited.is_some_and(|definition| definition.follow_ups)),
        });
    }
    built
}

fn validate_resume_argv(
    argv: Vec<String>,
    noun: &str,
    id: &str,
    warnings: &mut Vec<String>,
) -> Option<Vec<String>> {
    if has_one_placeholder(&argv, &["{session}"]) {
        Some(argv)
    } else {
        warnings.push(format!(
            "Ignored {noun} `{id}` resume capability: `argv` must be non-empty and contain `{{session}}` exactly once as a whole non-program argument"
        ));
        None
    }
}

/// The optional `attach` command. Leaving it out is fine; an invalid one is dropped on its own,
/// and plain resume still works.
fn validate_attach_argv(
    argv: Vec<String>,
    noun: &str,
    id: &str,
    warnings: &mut Vec<String>,
) -> Option<Vec<String>> {
    if argv.is_empty() {
        return None;
    }
    if has_one_placeholder(&argv, &["{session}", "{short_session}"]) {
        Some(argv)
    } else {
        warnings.push(format!(
            "Ignored {noun} `{id}` resume `attach`: it must be non-empty and contain `{{session}}` or `{{short_session}}` exactly once as a whole non-program argument"
        ));
        None
    }
}

/// The optional `reported` command. Leaving it out is fine; an invalid one is dropped on its own,
/// and plain resume still works.
fn validate_reported_argv(
    argv: Vec<String>,
    noun: &str,
    id: &str,
    warnings: &mut Vec<String>,
) -> Option<Vec<String>> {
    if argv.is_empty() {
        return None;
    }
    if has_one_placeholder(&argv, &["{session}"]) {
        Some(argv)
    } else {
        warnings.push(format!(
            "Ignored {noun} `{id}` resume `reported`: it must be non-empty and contain `{{session}}` exactly once as a whole argument other than the program"
        ));
        None
    }
}

/// Whether exactly one argument is one of `placeholders`, it is not the program, no placeholder is
/// embedded in a longer argument, and nothing is empty.
fn has_one_placeholder(argv: &[String], placeholders: &[&str]) -> bool {
    let whole = argv
        .iter()
        .enumerate()
        .filter(|(_, argument)| placeholders.contains(&argument.as_str()))
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let embedded = argv.iter().any(|argument| {
        !placeholders.contains(&argument.as_str())
            && (argument.contains("{session}") || argument.contains("{short_session}"))
    });
    !argv.is_empty()
        && whole.len() == 1
        && whole[0] != 0
        && !embedded
        && argv.iter().all(|argument| !argument.is_empty())
}

/// Validate the shared base rules. Same rule grammar, no owning agent.
pub(super) fn build_base_rules(
    raw: Vec<AgentStateSpec>,
    warnings: &mut Vec<String>,
) -> Vec<AgentStateRule> {
    raw.into_iter()
        .filter_map(|spec| build_state_rule(spec, "built-in", "base", warnings))
        .collect()
}

fn build_state_rule(
    spec: AgentStateSpec,
    noun: &str,
    id: &str,
    warnings: &mut Vec<String>,
) -> Option<AgentStateRule> {
    let declared = spec.state.as_deref().unwrap_or_default();
    let Some(state) = AgentStateOutcome::parse(declared) else {
        warnings.push(format!(
            "Ignored {noun} `{id}` rule with unknown state `{declared}` (expected blocked, working, idle, or unknown)"
        ));
        return None;
    };
    let (source, group) = match (spec.screen, spec.title) {
        (Some(group), None) => (MatchSource::Screen, group),
        (None, Some(group)) => (MatchSource::Title, group),
        (None, None) => {
            warnings.push(format!(
                "Ignored {noun} `{id}` `{declared}` rule with neither a `screen` nor a `title` table"
            ));
            return None;
        }
        (Some(_), Some(_)) => {
            warnings.push(format!(
                "Ignored {noun} `{id}` `{declared}` rule: set exactly one of `screen` or `title`"
            ));
            return None;
        }
    };
    if group.is_empty() {
        warnings.push(format!(
            "Ignored {noun} `{id}` `{declared}` rule with no `all_of` or `any_of` needles"
        ));
        return None;
    }
    let scope = match spec
        .scope
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => MatchScope::All,
        Some(value) => match MatchScope::parse(value) {
            Some(scope) => scope,
            None => {
                warnings.push(format!(
                    "Ignored {noun} `{id}` `{declared}` rule scope `{value}` (expected all or footer)"
                ));
                MatchScope::All
            }
        },
    };
    if scope == MatchScope::Footer && source == MatchSource::Title {
        warnings.push(format!(
            "Ignored {noun} `{id}` `{declared}` rule scope (only applies to a `screen` table)"
        ));
    }

    let outranks_reports = spec.outranks_reports && state == AgentStateOutcome::Blocked;
    if spec.outranks_reports && !outranks_reports {
        warnings.push(format!(
            "Ignored {noun} `{id}` `{declared}` rule `outranks_reports` (only applies to a `blocked` rule)"
        ));
    }

    let blocker = spec.blocker.filter(|kind| {
        if state == AgentStateOutcome::Blocked
            && matches!(
                kind.as_str(),
                "approval" | "trust" | "question" | "login" | "usage-limit"
            )
        {
            true
        } else {
            warnings.push(format!("Ignored {noun} `{id}` rule blocker `{kind}`"));
            false
        }
    });
    let mut compile = |needles: Vec<String>| -> Option<Vec<Pattern>> {
        needles
            .into_iter()
            .map(|needle| build_pattern(&needle, group.regex, noun, id, declared, warnings))
            .collect()
    };
    Some(AgentStateRule {
        state,
        blocker,
        source,
        scope,
        outranks_reports,
        all_of: compile(group.all_of)?,
        any_of: compile(group.any_of)?,
        none_of: compile(group.none_of)?,
    })
}

/// Compile one needle. `None` invalidates the whole rule: a dropped needle would silently widen
/// an `all_of` or narrow a `none_of` into a rule the author did not write.
fn build_pattern(
    needle: &str,
    regex: bool,
    noun: &str,
    id: &str,
    declared: &str,
    warnings: &mut Vec<String>,
) -> Option<Pattern> {
    if needle.is_empty() {
        warnings.push(format!(
            "Ignored {noun} `{id}` `{declared}` rule with an empty needle"
        ));
        return None;
    }
    if !regex {
        // Rules read text the detector has already lowercased, so an author may write a needle in
        // whatever case the agent draws it in.
        return Some(Pattern::Literal(needle.to_lowercase()));
    }
    match regex_lite::Regex::new(needle) {
        Ok(regex) => Some(Pattern::Regex(regex)),
        Err(err) => {
            warnings.push(format!(
                "Ignored {noun} `{id}` `{declared}` rule with invalid regex `{needle}`: {err}"
            ));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Vec<AgentSpec> {
        toml::from_str::<AgentsFile>(text)
            .expect("agents parse")
            .agents
    }

    fn build(text: &str, origin: AgentOrigin<'_>) -> (Vec<AgentDefinition>, Vec<String>) {
        let mut warnings = Vec::new();
        let built = build_definitions(parse(text), origin, &[], &mut warnings);
        (built, warnings)
    }

    #[test]
    fn a_minimal_definition_needs_only_an_id_and_a_match() {
        let (built, warnings) = build(
            r#"
            [[agents]]
            id = "mycoolagent"
            match = { names = ["MCA.exe"], paths = ["@Acme\\MCA"] }
            "#,
            AgentOrigin::Config,
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(built.len(), 1);
        assert_eq!(built[0].label(), "mycoolagent", "label defaults to the id");
        assert_eq!(built[0].names, vec!["mca".to_string()]);
        assert_eq!(built[0].paths, vec!["@acme/mca".to_string()]);
        assert!(built[0].base, "the shared vocabulary applies by default");
        assert!(built[0].states.is_empty());
    }

    #[test]
    fn a_reported_resume_command_is_optional_and_checked_on_its_own() {
        let agent = |reported: &str| {
            build(
                &format!(
                    r#"
                    [[agents]]
                    id = "mca"
                    match = {{ names = ["mca"] }}
                    [agents.resume]
                    argv = ["mca", "--resume", "{{session}}"]
                    {reported}
                    "#
                ),
                AgentOrigin::Config,
            )
        };
        let command = |parts: &[&str]| Some(parts.iter().map(|part| part.to_string()).collect());

        let (built, warnings) = agent(r#"reported = ["mca", "--own", "{session}"]"#);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            built[0].reported_resume_command("id"),
            command(&["mca", "--own", "id"])
        );
        assert_eq!(
            built[0].resume_command("id"),
            command(&["mca", "--resume", "id"])
        );

        let (built, warnings) = agent("");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            built[0].reported_resume_command("id"),
            command(&["mca", "--resume", "id"]),
            "an agent with one way to resume uses it for both"
        );

        let (built, warnings) = agent(r#"reported = ["mca", "--own"]"#);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(
            built[0].reported_resume_command("id"),
            command(&["mca", "--resume", "id"]),
            "an invalid one leaves plain resume working"
        );
    }

    #[test]
    fn resume_session_is_one_opaque_argv_element() {
        let (built, warnings) = build(
            r#"
            [[agents]]
            id = "claude"
            match = { names = ["claude"] }
            [agents.resume]
            argv = ["claude", "--resume", "{session}"]
            "#,
            AgentOrigin::Config,
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            built[0].resume_command("a value; $(not shell)"),
            Some(vec![
                "claude".to_string(),
                "--resume".to_string(),
                "a value; $(not shell)".to_string(),
            ])
        );
    }

    #[test]
    fn attach_fills_the_whole_and_the_short_session_reference() {
        let (built, warnings) = build(
            r#"
            [[agents]]
            id = "mca"
            match = { names = ["mca"] }
            [agents.resume]
            argv = ["mca", "--resume", "{session}"]
            attach = ["mca", "attach", "{short_session}"]
            "#,
            AgentOrigin::Config,
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            built[0].attach_command("1c51ce68-faf1-401e"),
            Some(vec![
                "mca".to_string(),
                "attach".to_string(),
                "1c51ce68".to_string()
            ])
        );

        // An attach that embeds the placeholder is dropped; resume survives.
        let (built, warnings) = build(
            r#"
            [[agents]]
            id = "mca"
            match = { names = ["mca"] }
            [agents.resume]
            argv = ["mca", "--resume", "{session}"]
            attach = ["mca", "attach", "x-{session}"]
            "#,
            AgentOrigin::Config,
        );
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(built[0].attach_argv.is_none());
        assert!(built[0].resume_argv.is_some());
    }

    #[test]
    fn embedded_resume_placeholder_is_rejected_without_losing_detection() {
        let (built, warnings) = build(
            r#"
            [[agents]]
            id = "unsafe"
            match = { names = ["unsafe"] }
            [agents.resume]
            argv = ["unsafe", "--resume={session}"]
            "#,
            AgentOrigin::Config,
        );
        assert_eq!(built.len(), 1);
        assert!(built[0].resume_argv.is_none());
        assert!(warnings.iter().any(|warning| warning.contains("whole")));
    }

    #[test]
    fn extension_agents_are_namespaced_and_cannot_displace_a_builtin() {
        let (built, warnings) = build(
            r#"
            [[agents]]
            id = "claude"
            match = { names = ["my-claude"] }
            "#,
            AgentOrigin::Extension("git-tools"),
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(built[0].id(), "git-tools.claude");
    }

    #[test]
    fn an_empty_match_inherits_from_the_definition_it_overrides() {
        let mut warnings = Vec::new();
        let inherit = vec![AgentDefinition {
            identity: crate::session::protocol::AgentIdentity::new("claude", "Claude Code").into(),
            names: vec!["claude".into()],
            paths: vec!["@anthropic-ai/claude-code".into()],
            launch: vec!["claude".into()],
            base: true,
            states: Vec::new(),
            resume_argv: Some(vec!["claude".into(), "--resume".into(), "{session}".into()]),
            attach_argv: None,
            reported_resume_argv: None,
            history: AgentHistory::None,
            launch_prompt: None,
            follow_ups: false,
        }];
        let built = build_definitions(
            parse(
                r#"
                [[agents]]
                id = "claude"
                label = "Claude"
                [[agents.states]]
                state = "working"
                screen = { any_of = ["thinking"] }
                "#,
            ),
            AgentOrigin::Config,
            &inherit,
            &mut warnings,
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(built[0].names, vec!["claude".to_string()]);
        assert_eq!(built[0].label(), "Claude");
        assert_eq!(built[0].states.len(), 1);
        assert_eq!(
            built[0].resume_argv,
            Some(vec![
                "claude".to_string(),
                "--resume".to_string(),
                "{session}".to_string(),
            ])
        );

        // An explicit `resume = false` still disables what the definition declared.
        warnings.clear();
        let built = build_definitions(
            parse(
                r#"
                [[agents]]
                id = "claude"
                resume = false
                "#,
            ),
            AgentOrigin::Config,
            &inherit,
            &mut warnings,
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(built[0].resume_argv.is_none());
    }

    #[test]
    fn history_defaults_on_and_an_override_keeps_an_opt_out() {
        let opted_out = AgentDefinition {
            identity: crate::session::protocol::AgentIdentity::new("grok", "Grok").into(),
            names: vec!["grok".into()],
            paths: Vec::new(),
            launch: vec!["cli".into()],
            base: true,
            states: Vec::new(),
            resume_argv: None,
            attach_argv: None,
            reported_resume_argv: None,
            history: AgentHistory::None,
            launch_prompt: None,
            follow_ups: false,
        };
        let cases = [
            (
                "id = \"fresh\"\nmatch = { names = [\"fresh\"] }",
                None,
                AgentHistory::MouseScroll,
            ),
            ("id = \"grok\"", Some(&opted_out), AgentHistory::None),
            (
                "id = \"grok\"\nhistory = \"mouse-scroll\"",
                Some(&opted_out),
                AgentHistory::MouseScroll,
            ),
            (
                "id = \"fresh\"\nmatch = { names = [\"fresh\"] }\nhistory = \"none\"",
                None,
                AgentHistory::None,
            ),
        ];
        for (definition, inherited, expected) in cases {
            let mut warnings = Vec::new();
            let inherit: Vec<_> = inherited.into_iter().cloned().collect();
            let built = build_definitions(
                parse(&format!("[[agents]]\n{definition}\n")),
                AgentOrigin::Config,
                &inherit,
                &mut warnings,
            );
            assert!(warnings.is_empty(), "{warnings:?}");
            assert_eq!(built[0].history, expected, "{definition}");
        }
    }

    /// Retuning a built-in's screen rules must not drop how it starts or reads a launch prompt.
    #[test]
    fn an_override_keeps_how_the_agent_launches_unless_it_says_otherwise() {
        let builtin = AgentDefinition {
            identity: crate::session::protocol::AgentIdentity::new("codex", "Codex").into(),
            names: vec!["codex".into()],
            paths: Vec::new(),
            launch: vec!["cli".into()],
            base: true,
            states: Vec::new(),
            resume_argv: None,
            attach_argv: None,
            reported_resume_argv: None,
            history: AgentHistory::None,
            launch_prompt: Some(LaunchPrompt::default()),
            follow_ups: true,
        };
        let build = |definition: &str| {
            let mut warnings = Vec::new();
            let built = build_definitions(
                parse(&format!("[[agents]]\nid = \"codex\"\n{definition}\n")),
                AgentOrigin::Config,
                std::slice::from_ref(&builtin),
                &mut warnings,
            );
            assert!(warnings.is_empty(), "{warnings:?}");
            built[0].clone()
        };
        let kept = build("[[agents.states]]\nstate = \"working\"\nscreen = { any_of = [\"x\"] }");
        assert!(kept.launch_prompt.is_some());
        assert!(kept.follow_ups);
        assert_eq!(kept.launch, ["cli"]);
        assert!(build("launch_prompt = false").launch_prompt.is_none());
        assert!(!build("follow_ups = false").follow_ups);
        assert_eq!(build("launch = [\"other\"]").launch, ["other"]);
    }

    #[test]
    fn an_unmatchable_or_misnamed_definition_is_dropped_with_a_reason() {
        let (built, warnings) = build(
            r#"
            [[agents]]
            id = "no-match-at-all"
            [[agents]]
            id = "Bad Id"
            match = { names = ["x"] }
            [[agents]]
            id = "dup"
            match = { names = ["a"] }
            [[agents]]
            id = "dup"
            match = { names = ["b"] }
            "#,
            AgentOrigin::Config,
        );
        assert_eq!(built.len(), 1);
        assert_eq!(built[0].names, vec!["a".to_string()]);
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("nothing could ever match"))
        );
        assert!(warnings.iter().any(|w| w.contains("invalid id")));
        assert!(warnings.iter().any(|w| w.contains("duplicate")));
    }

    #[test]
    fn an_invalid_rule_costs_that_rule_and_not_the_agent() {
        let (built, warnings) = build(
            r#"
            [[agents]]
            id = "a"
            match = { names = ["a"] }
            [[agents.states]]
            state = "sideways"
            screen = { any_of = ["x"] }
            [[agents.states]]
            state = "working"
            [[agents.states]]
            state = "working"
            screen = { any_of = ["x"] }
            title = { any_of = ["y"] }
            [[agents.states]]
            state = "working"
            screen = { none_of = ["only-a-veto"] }
            [[agents.states]]
            state = "blocked"
            screen = { regex = true, any_of = ["("] }
            [[agents.states]]
            state = "working"
            scope = "footer"
            screen = { any_of = ["esc to interrupt"] }
            "#,
            AgentOrigin::Config,
        );
        assert_eq!(built.len(), 1);
        assert_eq!(built[0].states.len(), 1, "only the last rule survives");
        assert_eq!(built[0].states[0].scope, MatchScope::Footer);
        assert_eq!(warnings.len(), 5, "{warnings:?}");
        assert!(warnings.iter().any(|w| w.contains("unknown state")));
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("neither a `screen` nor a `title`"))
        );
        assert!(warnings.iter().any(|w| w.contains("exactly one of")));
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("no `all_of` or `any_of`"))
        );
        assert!(warnings.iter().any(|w| w.contains("invalid regex")));
    }

    #[test]
    fn literal_needles_are_lowercased_because_rules_read_lowercased_text() {
        let (built, _) = build(
            r#"
            [[agents]]
            id = "a"
            match = { names = ["a"] }
            [[agents.states]]
            state = "working"
            screen = { any_of = ["Esc To Interrupt"] }
            "#,
            AgentOrigin::Config,
        );
        assert_eq!(built[0].states[0].any_of[0].source(), "esc to interrupt");
    }

    #[test]
    fn a_scope_on_a_title_rule_warns_rather_than_silently_reading_the_footer() {
        let (built, warnings) = build(
            r#"
            [[agents]]
            id = "a"
            match = { names = ["a"] }
            [[agents.states]]
            state = "working"
            scope = "footer"
            title = { any_of = ["working"] }
            "#,
            AgentOrigin::Config,
        );
        assert_eq!(built[0].states.len(), 1);
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("only applies to a `screen` table"))
        );
    }
}
