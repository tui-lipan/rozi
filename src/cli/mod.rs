//! The `rozi` command line.
//!
//! [`args`] turns an argv into a [`ParsedCli`]; the remaining modules are the subcommand families
//! that run one. `main.rs` is the only caller — it matches on the parse and dispatches here.
//!
//! Human-facing report formatting lives in [`output`] rather than in each subcommand, so a table
//! rendered by `sessions list` and one rendered by `extensions list` cannot drift apart.

pub(crate) mod api;
pub(crate) mod args;
mod context;
pub(crate) mod control;
pub(crate) mod doctor;
pub(crate) mod extension;
pub(crate) mod help;
pub(crate) mod output;
mod pair;
pub(crate) mod record;
pub(crate) mod session;
pub(crate) mod skill;
pub(crate) mod update;
pub(crate) mod worktrees;

pub(crate) use api::{
    run_api_command_cli, run_api_commands_cli, run_api_describe_cli, run_api_schema_cli,
};
pub(crate) use args::{
    CliArgs, ExtensionsCommand, NewSession, ParsedCli, SessionCommand, SessionsCommand,
    parse_cli_args, print_agents_help, print_extensions_check_help, print_extensions_help,
    print_extensions_install_help, print_extensions_remove_help, print_extensions_update_help,
    print_ports_help, print_record_help, print_sessions_help, print_worktrees_help, usage_hint,
};
pub(crate) use control::{
    run_agent_answer, run_agent_launch, run_control_cli, run_pick_cli, run_prompt_cli,
    run_publish_cli, run_subscribe_cli,
};
pub(crate) use extension::{
    run_check_extension_cli, run_deploy_extension_cli, run_install_extension_cli,
    run_list_extensions_cli, run_logs_extension_cli, run_new_extension_cli,
    run_remove_extension_cli, run_update_extension_cli,
};
pub(crate) use help::{print_help, print_version};
pub(crate) use pair::{
    run_pair_accept_cli, run_pair_cli, run_pair_hold_cli, run_pair_list_cli, run_pair_serve_cli,
};
pub(crate) use record::run_record_cli;
pub(crate) use session::{
    run_kill_session_cli, run_list_sessions_cli, run_new_detached_session_cli, run_remote_call_cli,
    run_remote_control_cli, run_remote_peer_bridge_cli, run_remote_read_file_cli,
    run_remote_serve_cli, run_remote_worktrees_cli, run_restart_session_cli, run_server_cli,
    run_upgrade_session_cli,
};
pub(crate) use skill::{print_skill_help, run_skill_cli};
pub(crate) use update::{recover_managed_installation, run_install_cli, run_update_cli};
pub(crate) use worktrees::run_worktrees_cli;

#[cfg(test)]
mod tests {
    use super::extension::format_extensions_text;
    use super::output::{OutputStyles, format_panes_text};
    use super::session::format_sessions_text;

    /// Every human report says why it is empty rather than printing nothing, and they all say it
    /// the same way. The wording is shared convention, not a per-command choice, so it is asserted
    /// across the three together.
    #[test]
    fn empty_human_reports_say_what_was_not_found() {
        assert_eq!(
            format_sessions_text(&[], OutputStyles::plain()),
            "No sessions found.\n"
        );
        assert_eq!(
            format_panes_text(None, OutputStyles::plain()),
            "No panes found.\n"
        );
        // Extensions add the one thing that answers the question: extensions live in the data
        // directory, and the config directory next to it is the obvious wrong guess.
        assert_eq!(
            format_extensions_text(
                &[],
                std::path::Path::new("/data/rozi/extensions"),
                false,
                OutputStyles::plain()
            ),
            "No extensions found in /data/rozi/extensions.\n"
        );
    }
}
