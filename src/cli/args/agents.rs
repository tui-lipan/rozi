use crate::control::{
    AgentTarget, AgentWaitCondition, CaptureRender, CaptureScrollback, ControlCommand,
};

use super::{ListFormat, parse_list_format};
use crate::cli::help::{HelpSection, HelpStyles, append_help_sections, row};

pub(in crate::cli) const HELP_SECTIONS: &[HelpSection] = &[
    HelpSection {
        heading: "USAGE",
        advanced_only: false,
        note: "",
        rows: &[row(
            "rozi [--session <NAME> | --here] agents <COMMAND> [OPTIONS]",
            "",
        )],
    },
    HelpSection {
        heading: "COMMANDS",
        advanced_only: false,
        note: crate::cli::help::AGENT_ENDPOINT_HELP,
        rows: &[
            row(
                "list [--format text|json]",
                "List agents already running in this session",
            ),
            row(
                "list --all [--format text|json]",
                "List agents in every session and on every host",
            ),
            row(
                "available [--format text|json]",
                "List launch IDs and commands on the session host",
            ),
            row(
                "launch <ID> [--focus] [--cwd <DIR>] [--target <PANE>]",
                "Start a listed ID with its saved arguments",
            ),
            row(
                "response --target <PANE> [--recent <N>]",
                "Read the latest agent response",
            ),
            row("go --location <JSON>", "Go to an agent, from list --all"),
            row(
                "get --target <PANE> [--format text|json]",
                "Show one agent record",
            ),
            row(
                "read --target <PANE> [--scrollback <N|full>]",
                "Read an agent's terminal",
            ),
            row(
                "wait --target <PANE> --until <STATE> --timeout <DUR>",
                "Wait until an agent reaches a state",
            ),
            row(
                "prompt --target <PANE> [--wait <STATE> --timeout <DUR>] (<TEXT>|--stdin)",
                "Safely submit a prompt",
            ),
            row(
                "question --target <PANE>",
                "Read what a blocked agent asks and its options",
            ),
            row(
                "answer --target <PANE> --question <ID> --option <N>",
                "Pick an option of that question",
            ),
            row(
                "seen --target <PANE> [--runs <N>]",
                "Mark an agent's finished runs as looked at",
            ),
            row(
                "ask --target <PANE> [--for|--follows <ID>] (-- <TEXT>|--stdin)",
                "Ask another agent; returns the request at once",
            ),
            row(
                "ask --target <PANE> --wait --timeout <DUR> [--require-reply] -- <TEXT>",
                "Ask, then wait for the answer like await",
            ),
            row(
                "reply <ID> --stdin",
                "Answer a request sent to you, text on stdin",
            ),
            row(
                "reply <ID> --later",
                "Keep a request open to answer after your turn",
            ),
            row(
                "await <ID> --timeout <DUR> [--require-reply]",
                "Wait until a request is answered",
            ),
            row("request <ID>", "Show one request"),
            row(
                "requests [--incoming|--outgoing]",
                "List requests, or those to or from you",
            ),
            row("cancel <ID>", "Cancel a request you asked"),
            row(
                "report --agent <ID> --integration <TOKEN> --state <STATE> --seq <N>",
                "Report integration state",
            ),
            row(
                "report --agent <ID> --native-session <ID> [--from-hook]",
                "Name the agent's conversation, for restore",
            ),
            row(
                "release --integration <TOKEN> --seq <N> [--target <PANE>]",
                "Release integration state",
            ),
        ],
    },
    HelpSection {
        heading: "OPTIONS",
        advanced_only: false,
        note: "",
        rows: &[
            row("    --target <PANE>", "An agent by pane id"),
            row("    --ref <JSON>", "An exact agent run, from list or get"),
            row("    --all", "Every session and connected host (UI only)"),
            row(
                "    --location <JSON>",
                "Where an agent runs, from list --all",
            ),
            row(
                "    --until <STATE>",
                "working, blocked, idle, done, error,",
            ),
            row("", "quiescent (idle, done, or error), or gone"),
            row(
                "    --wait <STATE>",
                "The --until states, or turn (includes blocked)",
            ),
            row(
                "    --result",
                "Return the agent response with a prompt wait",
            ),
            row(
                "    --response-stdin",
                "Read a report response as JSON from stdin",
            ),
            row(
                "    --capture text|ansi",
                "Return the terminal when the prompt wait resolves",
            ),
            row(
                "    --timeout <DUR>",
                "Deadline for a wait, such as 30s or 2m",
            ),
            row(
                "    --allow-working",
                "Prompt an agent that is still working",
            ),
            row("    --now", "Type a request in now, even mid-turn"),
            row("    --no-reply", "Send a message that needs no answer"),
            row(
                "    --stdin",
                "Read prompt, request, or reply text from stdin",
            ),
            row(
                "    --follows <ID>",
                "Continue the conversation of an earlier request",
            ),
            row(
                "    --require-reply",
                "Exit 3 unless the agent answered with reply",
            ),
            row(
                "    --attach <FILE>",
                "Send a file with the request (16 MiB, 16 files)",
            ),
            row("    --state <STATE>", "working, blocked, idle, or done"),
            row("    --reason <TEXT>", "Why the agent is in this state"),
            row("    --native-session <ID>", "The agent's own session id"),
            row("    --runs <N>", "Mark at most N noticed runs as looked at"),
            row("    --format text|json", "Output format"),
            row("-h, --help", "Print help"),
        ],
    },
];

pub(crate) fn print_help() {
    let styles = HelpStyles::detect();
    let mut out = styles.title_line("rozi agents", "inspect and drive coding agents");
    append_help_sections(&mut out, HELP_SECTIONS, &styles, true);
    println!("{out}");
}

/// Whether `rozi agents ...` asked for help rather than a command.
///
/// Any help flag wins, even where a prompt's text would otherwise go, so a mistyped
/// `agents prompt --help` shows help instead of submitting `--help` to an agent.
pub(super) fn wants_help(args: &[String]) -> bool {
    args.is_empty() || args.iter().any(|arg| arg == "-h" || arg == "--help")
}

/// A parsed `agents` command.
pub(super) struct ParsedAgents {
    pub(super) command: ControlCommand,
    pub(super) format: Option<ListFormat>,
    /// `ask --wait`: await the new request for this long once it is asked.
    pub(super) await_ms: Option<u64>,
    /// `ask --wait` or `await` with `--require-reply`: an answer the agent did not give with
    /// `agents reply` fails the command.
    pub(super) require_reply: bool,
    /// `ask --attach`: files to send with the request, as given.
    pub(super) attachments: Vec<String>,
}

/// As many files as one paste can carry.
const MAX_ATTACHMENTS: usize = 16;

pub(super) fn parse_agents(
    mut args: Vec<String>,
    cli: &mut super::CliArgs,
) -> std::result::Result<ParsedAgents, String> {
    if args.first().map(String::as_str) == Some("ask") {
        return parse_ask(args.into_iter().skip(1).collect());
    }
    let mut require_reply = false;
    if args.first().map(String::as_str) == Some("await") {
        let before = args.len();
        args.retain(|arg| arg != "--require-reply");
        require_reply = args.len() < before;
    }
    parse_agents_args(args, cli).map(|(command, format)| ParsedAgents {
        command,
        format,
        await_ms: None,
        require_reply,
        attachments: Vec::new(),
    })
}

fn parse_agents_args(
    args: Vec<String>,
    cli: &mut super::CliArgs,
) -> std::result::Result<(ControlCommand, Option<ListFormat>), String> {
    let mut iter = args.into_iter();
    let subcommand = iter.next().ok_or_else(|| {
        "agents requires a subcommand (list, available, launch, go, get, read, response, question, answer, seen, wait, prompt, ask, reply, await, request, requests, cancel, report, or release)"
            .to_string()
    })?;
    let args = iter.collect::<Vec<_>>();
    match subcommand.as_str() {
        "list" => {
            let (format, mut rest) = take_format(args, "agents list")?;
            let all = rest.iter().any(|arg| arg == "--all");
            rest.retain(|arg| arg != "--all");
            reject_rest(rest, "agents list")?;
            let command = if all {
                ControlCommand::AgentsOverview
            } else {
                ControlCommand::AgentsList
            };
            Ok((command, format))
        }
        "go" => {
            let mut location = None;
            let mut iter = args.into_iter();
            while let Some(flag) = iter.next() {
                match flag.as_str() {
                    "--location" => {
                        let value =
                            super::require_value(&mut iter, "--location requires a JSON object")?;
                        let parsed = serde_json::from_str(&value)
                            .map_err(|error| format!("--location is not a location: {error}"))?;
                        if location.replace(parsed).is_some() {
                            return Err("agents go --location specified more than once".into());
                        }
                    }
                    other => return Err(unexpected("agents go", other)),
                }
            }
            let location = location.ok_or_else(|| "agents go requires --location".to_string())?;
            Ok((ControlCommand::AgentGo { location }, None))
        }
        "response" => {
            let (target, format, rest) = parse_target_and_format(args, "agents response")?;
            let mut rest = rest.into_iter();
            let limit = match rest.next().as_deref() {
                None => return Ok((ControlCommand::AgentResponse { target }, format)),
                Some("--recent") => super::require_value(&mut rest, "--recent requires a number")?
                    .parse()
                    .ok()
                    .filter(|limit| *limit > 0)
                    .ok_or("--recent requires a number from 1")?,
                Some(other) => return Err(unexpected("agents response", other)),
            };
            reject_rest(rest.collect(), "agents response")?;
            let limit = Some(limit);
            Ok((ControlCommand::AgentResponses { target, limit }, format))
        }
        "get" => {
            let (target, format, rest) = parse_target_and_format(args, "agents get")?;
            reject_rest(rest, "agents get")?;
            Ok((ControlCommand::AgentGet { target }, format))
        }
        "available" => {
            let (format, rest) = take_format(args, "agents available")?;
            reject_rest(rest, "agents available")?;
            Ok((ControlCommand::AgentsAvailable, format))
        }
        "question" => {
            let (target, format, rest) = parse_target_and_format(args, "agents question")?;
            reject_rest(rest, "agents question")?;
            Ok((ControlCommand::AgentQuestion { target }, format))
        }
        "answer" => parse_answer(args),
        "seen" => parse_seen(args),
        "read" => parse_read(args),
        "wait" => parse_wait(args),
        "prompt" => parse_prompt(args, std::io::stdin()),
        "ask" => unreachable!("parse_agents parses ask with its wait"),
        "reply" => parse_reply(args),
        "await" => parse_await(args),
        "request" => parse_request_id(args, "agents request")
            .map(|(id, format)| (ControlCommand::AgentRequest { id }, format)),
        "requests" => parse_requests(args),
        "cancel" => parse_request_id(args, "agents cancel")
            .map(|(id, format)| (ControlCommand::AgentCancel { id }, format)),
        "report" => parse_report(args, cli),
        "release" => parse_release(args, cli),
        other => Err(format!(
            "unknown agents subcommand `{other}`; expected list, available, launch, go, get, read, response, question, answer, seen, wait, prompt, ask, reply, await, request, requests, cancel, report, or release"
        )),
    }
}

fn parse_answer(
    args: Vec<String>,
) -> std::result::Result<(ControlCommand, Option<ListFormat>), String> {
    let (target, format, rest) = parse_target_and_format(args, "agents answer")?;
    let mut question = None;
    let mut option = None;
    let mut iter = rest.into_iter();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--question" => {
                let value = super::require_value(&mut iter, "--question requires an id")?;
                if question.replace(value).is_some() {
                    return Err("agents answer --question specified more than once".into());
                }
            }
            "--option" => {
                let value = super::require_value(&mut iter, "--option requires a number")?;
                let number = value
                    .parse()
                    .ok()
                    .filter(|&number: &usize| number > 0)
                    .ok_or_else(|| "--option requires a number from 1".to_string())?;
                if option.replace(number).is_some() {
                    return Err("agents answer --option specified more than once".into());
                }
            }
            other => return Err(unexpected("agents answer", other)),
        }
    }
    let question = question.ok_or_else(|| {
        "agents answer requires --question, the id from `agents question`".to_string()
    })?;
    let option = option.ok_or_else(|| "agents answer requires --option".to_string())?;
    Ok((
        ControlCommand::AgentAnswer {
            target,
            question,
            option,
        },
        format,
    ))
}

fn parse_seen(
    args: Vec<String>,
) -> std::result::Result<(ControlCommand, Option<ListFormat>), String> {
    let (target, format, rest) = parse_target_and_format(args, "agents seen")?;
    let mut runs = None;
    let mut iter = rest.into_iter();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--runs" => {
                let value = super::require_value(&mut iter, "--runs requires an integer")?;
                let parsed = value
                    .parse()
                    .map_err(|_| "--runs requires an unsigned integer".to_string())?;
                if runs.replace(parsed).is_some() {
                    return Err("agents seen --runs specified more than once".into());
                }
            }
            other => return Err(unexpected("agents seen", other)),
        }
    }
    Ok((ControlCommand::AgentSeen { target, runs }, format))
}

fn parse_report(
    args: Vec<String>,
    cli: &mut super::CliArgs,
) -> std::result::Result<(ControlCommand, Option<ListFormat>), String> {
    let mut target = None;
    let mut agent = None;
    let mut integration = None;
    let mut state = None;
    let mut reason = None;
    let mut native_session = None;
    let mut from_hook = false;
    let mut unless_quiet = None;
    let mut ended = false;
    let mut response = None;
    let mut seq = None;
    let mut iter = args.into_iter();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--target" => {
                target = Some(super::parse_target(&mut iter, cli)?);
            }
            "--unless-quiet" => {
                let value = super::require_value(&mut iter, "--unless-quiet requires a state")?;
                unless_quiet = Some(parse_report_state(&value)?);
            }
            "--response-stdin" => {
                use std::io::Read;
                let mut bytes = Vec::new();
                std::io::stdin()
                    .take(7 * 1024 * 1024 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|error| format!("--response-stdin: {error}"))?;
                if bytes.len() > 7 * 1024 * 1024 {
                    return Err("response JSON exceeds 7 MiB".into());
                }
                response = Some(
                    serde_json::from_slice(&bytes)
                        .map_err(|error| format!("--response-stdin: {error}"))?,
                );
            }
            "--ended" => ended = true,
            "--state" => {
                let value = super::require_value(&mut iter, "--state requires a state")?;
                state = Some(parse_report_state(&value)?);
            }
            "--agent" => agent = Some(super::require_value(&mut iter, "--agent requires an id")?),
            "--integration" => {
                integration = Some(super::require_value(
                    &mut iter,
                    "--integration requires a token",
                )?)
            }
            "--reason" => {
                // Reasons are arbitrary text, including words that look like flags.
                reason = Some(
                    iter.next()
                        .ok_or_else(|| "--reason requires text".to_string())?,
                );
            }
            "--from-hook" => from_hook = true,
            "--native-session" => {
                native_session = Some(super::require_value(
                    &mut iter,
                    "--native-session requires a value",
                )?)
            }
            "--seq" => {
                let value = super::require_value(&mut iter, "--seq requires an integer")?;
                seq = Some(
                    value
                        .parse()
                        .map_err(|_| "--seq requires an unsigned integer".to_string())?,
                );
            }
            other => return Err(format!("unexpected agents report argument `{other}`")),
        }
    }
    let agent = agent.ok_or_else(|| "agents report requires --agent".to_string())?;
    let Some(state) = state else {
        // Without a state, a report only names the conversation: it claims nothing, so nothing
        // that belongs to a claim may come with it.
        let claim_flags = [
            (integration.is_some(), "--integration"),
            (seq.is_some(), "--seq"),
            (reason.is_some(), "--reason"),
            (unless_quiet.is_some(), "--unless-quiet"),
            (ended, "--ended"),
            (response.is_some() && !from_hook, "--response-stdin"),
        ];
        if let Some((_, flag)) = claim_flags.iter().find(|(given, _)| *given) {
            return Err(format!("{flag} requires --state"));
        }
        return Ok((
            ControlCommand::AgentSession {
                target,
                agent,
                from_hook,
                response,
                native_session: native_session.ok_or_else(|| {
                    "agents report requires --state or --native-session".to_string()
                })?,
            },
            None,
        ));
    };
    if from_hook {
        return Err("--from-hook applies to a report without --state".into());
    }
    Ok((
        ControlCommand::AgentReport {
            response,
            target,
            agent,
            integration: integration
                .ok_or_else(|| "agents report requires --integration".to_string())?,
            state,
            reason,
            native_session,
            unless_quiet,
            ended,
            seq: seq.ok_or_else(|| "agents report requires --seq".to_string())?,
        },
        None,
    ))
}

fn parse_release(
    args: Vec<String>,
    cli: &mut super::CliArgs,
) -> std::result::Result<(ControlCommand, Option<ListFormat>), String> {
    let mut target = None;
    let mut integration = None;
    let mut seq = None;
    let mut iter = args.into_iter();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--target" => target = Some(super::parse_target(&mut iter, cli)?),
            "--seq" => {
                seq = Some(
                    super::require_value(&mut iter, "--seq requires an integer")?
                        .parse()
                        .map_err(|_| "--seq requires an unsigned integer".to_string())?,
                )
            }
            "--integration" => {
                integration = Some(super::require_value(
                    &mut iter,
                    "--integration requires a token",
                )?)
            }
            other => return Err(format!("unexpected agents release argument `{other}`")),
        }
    }
    Ok((
        ControlCommand::AgentRelease {
            target,
            integration: integration
                .ok_or_else(|| "agents release requires --integration".to_string())?,
            seq: seq.ok_or_else(|| "agents release requires --seq".to_string())?,
        },
        None,
    ))
}

fn parse_report_state(
    value: &str,
) -> std::result::Result<crate::session::protocol::AgentState, String> {
    match value {
        "working" => Ok(crate::session::protocol::AgentState::Working),
        "blocked" => Ok(crate::session::protocol::AgentState::Blocked),
        "idle" => Ok(crate::session::protocol::AgentState::Idle),
        "done" => Ok(crate::session::protocol::AgentState::Done),
        "error" => Ok(crate::session::protocol::AgentState::Error),
        _ => Err(format!("unknown agent state `{value}`")),
    }
}

fn parse_prompt(
    args: Vec<String>,
    input: impl std::io::Read,
) -> std::result::Result<(ControlCommand, Option<ListFormat>), String> {
    let mut target = None;
    let mut prompt = None;
    let mut stdin = false;
    let mut wait = None;
    let mut timeout_ms = None;
    let mut allow_working = false;
    let mut capture = None;
    let mut result = false;
    let mut format = None;
    let mut iter = args.into_iter();
    while let Some(argument) = iter.next() {
        match argument.as_str() {
            "--target" | "--ref" => set_target(&mut target, &argument, &mut iter)?,
            "--wait" => {
                let value = super::require_value(&mut iter, "--wait requires a condition")?;
                if wait.replace(parse_condition(&value)?).is_some() {
                    return Err("agents prompt --wait specified more than once".into());
                }
            }
            "--timeout" => {
                let value = super::require_value(&mut iter, "--timeout requires a duration")?;
                if timeout_ms
                    .replace(super::parse_duration_ms(&value, "--timeout")?)
                    .is_some()
                {
                    return Err("agents prompt --timeout specified more than once".into());
                }
            }
            "--capture" => {
                let value = super::require_value(&mut iter, "--capture requires text or ansi")?;
                let render = CaptureRender::parse_cli(&value)?;
                if !matches!(render, CaptureRender::Text | CaptureRender::Ansi) {
                    return Err("agents prompt --capture requires text or ansi".into());
                }
                if capture.replace(render).is_some() {
                    return Err("agents prompt --capture specified more than once".into());
                }
            }
            "--result" => result = true,
            "--allow-working" => allow_working = true,
            "--stdin" => stdin = true,
            "--format" => set_format(&mut format, &mut iter, "agents prompt")?,
            // Everything after `--` is the text, whatever it looks like, as for `agents ask`.
            "--" => {
                let rest = iter.by_ref().collect::<Vec<_>>().join(" ");
                if prompt.replace(rest).is_some() {
                    return Err("agents prompt takes one text".into());
                }
            }
            value if prompt.is_none() => prompt = Some(value.to_string()),
            other => {
                // `agents prompt 3 'text'`: the first word was taken for the prompt.
                if target.is_none()
                    && let Some(pane) = prompt.as_deref().filter(|value| is_pane_id(value))
                {
                    return Err(positional_target("agents prompt", pane));
                }
                return Err(format!("unexpected agents prompt argument `{other}`"));
            }
        }
    }
    if (capture.is_some() || result) && (wait.is_none() || wait == Some(AgentWaitCondition::Gone)) {
        return Err(
            "agents prompt --capture/--result requires --wait with an outcome other than gone"
                .into(),
        );
    }
    match (wait, timeout_ms) {
        (Some(_), None) => {
            return Err(
                "agents prompt --wait requires --timeout, such as --timeout 2m".to_string(),
            );
        }
        (None, Some(_)) => {
            return Err("agents prompt --timeout only applies with --wait".to_string());
        }
        _ => {}
    }
    Ok((
        ControlCommand::AgentPrompt {
            result,
            target: require_target(target, "agents prompt")?,
            prompt: prompt_text("agents prompt", prompt, stdin, input)?,
            wait,
            timeout_ms,
            allow_working,
            capture,
        },
        format,
    ))
}

fn parse_ask(args: Vec<String>) -> std::result::Result<ParsedAgents, String> {
    let mut target = None;
    let mut prompt: Option<String> = None;
    let mut format = None;
    let mut wait = false;
    let mut timeout_ms = None;
    let mut parent = None;
    let mut follows = None;
    let mut require_reply = false;
    let mut now = false;
    let mut no_reply = false;
    let mut stdin = false;
    let mut attachments = Vec::new();
    let mut iter = args.into_iter();
    while let Some(argument) = iter.next() {
        match argument.as_str() {
            "--target" | "--ref" => set_target(&mut target, &argument, &mut iter)?,
            "--format" => set_format(&mut format, &mut iter, "agents ask")?,
            "--attach" => {
                attachments.push(super::require_value(&mut iter, "--attach requires a file")?);
                if attachments.len() > MAX_ATTACHMENTS {
                    return Err(format!(
                        "agents ask takes at most {MAX_ATTACHMENTS} files with --attach"
                    ));
                }
            }
            "--follows" => {
                let id = super::require_value(&mut iter, "--follows requires a request id")?;
                if follows.replace(id).is_some() {
                    return Err("agents ask --follows specified more than once".into());
                }
            }
            "--require-reply" => require_reply = true,
            "--now" => now = true,
            "--no-reply" => no_reply = true,
            "--stdin" => stdin = true,
            "--for" => {
                let id = super::require_value(&mut iter, "--for requires a request id")?;
                if parent.replace(id).is_some() {
                    return Err("agents ask --for specified more than once".into());
                }
            }
            "--wait" => wait = true,
            "--timeout" => {
                let value = super::require_value(&mut iter, "--timeout requires a duration")?;
                if timeout_ms
                    .replace(super::parse_duration_ms(&value, "--timeout")?)
                    .is_some()
                {
                    return Err("agents ask --timeout specified more than once".into());
                }
            }
            // Everything after `--` is the text, whatever it looks like.
            "--" => {
                let rest = iter.by_ref().collect::<Vec<_>>().join(" ");
                if prompt.replace(rest).is_some() {
                    return Err("agents ask takes one text".into());
                }
            }
            value if prompt.is_none() && !value.starts_with('-') => {
                prompt = Some(value.to_string());
            }
            other => return Err(unexpected("agents ask", other)),
        }
    }
    if no_reply && (wait || require_reply) {
        return Err("--no-reply cannot be combined with --wait or --require-reply".into());
    }
    let await_ms = match (wait, timeout_ms) {
        (true, Some(timeout_ms)) => Some(timeout_ms),
        (true, None) => {
            return Err("agents ask --wait requires --timeout, such as --timeout 30m".into());
        }
        (false, Some(_)) => return Err("agents ask --timeout needs --wait".into()),
        (false, None) => None,
    };
    if require_reply && await_ms.is_none() {
        return Err("agents ask --require-reply needs --wait".into());
    }
    if parent.is_some() && follows.is_some() {
        return Err("agents ask takes --for or --follows, not both".into());
    }
    Ok(ParsedAgents {
        command: ControlCommand::AgentAsk {
            target: require_target(target, "agents ask")?,
            prompt: prompt_text("agents ask", prompt, stdin, std::io::stdin())?,
            parent,
            follows,
            asker_label: None,
            asker_address: None,
            attachments: Vec::new(),
            now,
            no_reply,
        },
        format,
        await_ms,
        require_reply,
        attachments,
    })
}

fn prompt_text(
    command: &str,
    prompt: Option<String>,
    stdin: bool,
    input: impl std::io::Read,
) -> Result<String, String> {
    match (prompt, stdin) {
        (Some(text), false) => Ok(text),
        (None, true) => read_text(
            input,
            &format!("{command} --stdin"),
            "the text",
            crate::session::protocol::MAX_AGENT_PROMPT_BYTES,
        ),
        (Some(_), true) => Err(format!("{command} takes either text or --stdin")),
        (None, false) => Err(format!("{command} requires text or --stdin")),
    }
}

fn parse_reply(
    args: Vec<String>,
) -> std::result::Result<(ControlCommand, Option<ListFormat>), String> {
    let (id, format, rest) = take_request_id(args, "agents reply")?;
    if rest == ["--later"] {
        return Ok((ControlCommand::AgentReplyLater { id }, format));
    }
    if rest != ["--stdin"] {
        return Err(
            "agents reply reads the answer from stdin: agents reply <ID> --stdin, or agents reply <ID> --later"
                .into(),
        );
    }
    let limit = crate::session::protocol::MAX_AGENT_RESPONSE_BYTES;
    let text = read_text(
        std::io::stdin(),
        "agents reply --stdin",
        "the answer",
        limit,
    )?;
    Ok((ControlCommand::AgentReply { id, text }, format))
}

/// Text piped to stdin, without its trailing whitespace. More than `limit` bytes is refused before
/// anything is trimmed, so text cut off past the limit never passes for the whole of it.
fn read_text(
    input: impl std::io::Read,
    command: &str,
    what: &str,
    limit: usize,
) -> std::result::Result<String, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    input
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{command}: {error}"))?;
    if bytes.len() > limit {
        return Err(format!("{command}: {what} is limited to {}", size(limit)));
    }
    let text = String::from_utf8(bytes).map_err(|_| format!("{command}: {what} is not UTF-8"))?;
    Ok(text.trim_end().to_string())
}

fn size(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{} MiB", bytes / (1024 * 1024))
    } else {
        format!("{} KiB", bytes / 1024)
    }
}

fn parse_await(
    args: Vec<String>,
) -> std::result::Result<(ControlCommand, Option<ListFormat>), String> {
    let (id, format, rest) = take_request_id(args, "agents await")?;
    let mut timeout_ms = None;
    let mut iter = rest.into_iter();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--timeout" => {
                let value = super::require_value(&mut iter, "--timeout requires a duration")?;
                if timeout_ms
                    .replace(super::parse_duration_ms(&value, "--timeout")?)
                    .is_some()
                {
                    return Err("agents await --timeout specified more than once".into());
                }
            }
            other => return Err(unexpected("agents await", other)),
        }
    }
    let timeout_ms = timeout_ms
        .ok_or_else(|| "agents await requires --timeout, such as --timeout 10m".to_string())?;
    Ok((
        ControlCommand::AgentAwait {
            id,
            timeout_ms: Some(timeout_ms),
        },
        format,
    ))
}

fn parse_requests(
    args: Vec<String>,
) -> std::result::Result<(ControlCommand, Option<ListFormat>), String> {
    let (format, rest) = take_format(args, "agents requests")?;
    let mut direction = None;
    for flag in rest {
        let value = match flag.as_str() {
            "--incoming" => crate::control::AgentRequestDirection::Incoming,
            "--outgoing" => crate::control::AgentRequestDirection::Outgoing,
            other => return Err(unexpected("agents requests", other)),
        };
        if direction.replace(value).is_some() {
            return Err("agents requests takes --incoming or --outgoing, not both".into());
        }
    }
    Ok((ControlCommand::AgentRequests { direction }, format))
}

fn parse_request_id(
    args: Vec<String>,
    command: &str,
) -> std::result::Result<(String, Option<ListFormat>), String> {
    let (id, format, rest) = take_request_id(args, command)?;
    reject_rest(rest, command)?;
    Ok((id, format))
}

/// The request id a command takes as its first argument, its `--format`, and whatever else it
/// was given.
fn take_request_id(
    args: Vec<String>,
    command: &str,
) -> std::result::Result<(String, Option<ListFormat>, Vec<String>), String> {
    let (format, mut rest) = take_format(args, command)?;
    if rest.first().is_none_or(|first| first.starts_with('-')) {
        return Err(format!(
            "{command} takes a request id first: {command} <ID>"
        ));
    }
    let id = rest.remove(0);
    Ok((id, format, rest))
}

fn parse_read(
    args: Vec<String>,
) -> std::result::Result<(ControlCommand, Option<ListFormat>), String> {
    let mut target = None;
    let mut scrollback = None;
    let mut format = None;
    let mut iter = args.into_iter();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--target" | "--ref" => set_target(&mut target, &flag, &mut iter)?,
            "--scrollback" => {
                let value = super::require_value(&mut iter, "--scrollback requires a value")?;
                if scrollback
                    .replace(CaptureScrollback::parse_cli(&value)?)
                    .is_some()
                {
                    return Err("agents read --scrollback specified more than once".into());
                }
            }
            "--format" => set_format(&mut format, &mut iter, "agents read")?,
            other => return Err(unexpected("agents read", other)),
        }
    }
    Ok((
        ControlCommand::AgentRead {
            target: require_target(target, "agents read")?,
            scrollback,
        },
        format,
    ))
}

fn parse_wait(
    args: Vec<String>,
) -> std::result::Result<(ControlCommand, Option<ListFormat>), String> {
    let mut target = None;
    let mut until = None;
    let mut timeout_ms = None;
    let mut format = None;
    let mut iter = args.into_iter();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--target" | "--ref" => set_target(&mut target, &flag, &mut iter)?,
            "--until" => {
                let value = super::require_value(&mut iter, "--until requires a condition")?;
                if until.replace(parse_condition(&value)?).is_some() {
                    return Err("agents wait --until specified more than once".into());
                }
            }
            "--timeout" => {
                let value = super::require_value(&mut iter, "--timeout requires a duration")?;
                if timeout_ms
                    .replace(super::parse_duration_ms(&value, "--timeout")?)
                    .is_some()
                {
                    return Err("agents wait --timeout specified more than once".into());
                }
            }
            "--format" => set_format(&mut format, &mut iter, "agents wait")?,
            other => return Err(unexpected("agents wait", other)),
        }
    }
    if until == Some(AgentWaitCondition::Turn) {
        return Err("turn is a post-prompt condition; use agents prompt --wait turn".into());
    }
    Ok((
        ControlCommand::AgentWait {
            target: require_target(target, "agents wait")?,
            until: until.ok_or_else(|| {
                "agents wait requires --until working|blocked|idle|done|error|quiescent|gone"
                    .to_string()
            })?,
            timeout_ms: Some(timeout_ms.ok_or_else(|| {
                "agents wait requires --timeout, such as --timeout 2m".to_string()
            })?),
        },
        format,
    ))
}

fn parse_target_and_format(
    args: Vec<String>,
    command: &str,
) -> std::result::Result<(AgentTarget, Option<ListFormat>, Vec<String>), String> {
    let mut target = None;
    let mut format = None;
    let mut rest = Vec::new();
    let mut iter = args.into_iter();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--target" | "--ref" => set_target(&mut target, &flag, &mut iter)?,
            "--format" => set_format(&mut format, &mut iter, command)?,
            _ => rest.push(flag),
        }
    }
    if target.is_none()
        && let Some(pane) = rest.first().filter(|value| is_pane_id(value))
    {
        return Err(positional_target(command, pane));
    }
    Ok((require_target(target, command)?, format, rest))
}

fn take_format(
    args: Vec<String>,
    command: &str,
) -> std::result::Result<(Option<ListFormat>, Vec<String>), String> {
    let mut format = None;
    let mut rest = Vec::new();
    let mut iter = args.into_iter();
    while let Some(flag) = iter.next() {
        if flag == "--format" {
            set_format(&mut format, &mut iter, command)?;
        } else {
            rest.push(flag);
        }
    }
    Ok((format, rest))
}

fn set_target(
    target: &mut Option<AgentTarget>,
    flag: &str,
    iter: &mut impl Iterator<Item = String>,
) -> std::result::Result<(), String> {
    if target.is_some() {
        return Err("agent target specified more than once".into());
    }
    let value = super::require_value(iter, &format!("{flag} requires a value"))?;
    *target = Some(if flag == "--target" {
        match value.parse() {
            Ok(pane) => AgentTarget::Pane(pane),
            // No handle has this spelling. The CLI binds it before any handle lookup.
            Err(_) if value == "self" => AgentTarget::Handle(value),
            Err(_) => AgentTarget::Handle(
                crate::session::protocol::parse_agent_handle(&value)
                    .ok_or_else(|| {
                        format!(
                            "--target requires a pane id or an agent handle such as codex-2, not `{value}`"
                        )
                    })?
                    .to_string(),
            ),
        }
    } else {
        AgentTarget::Ref(
            serde_json::from_str(&value)
                .map_err(|error| format!("--ref requires an AgentRef JSON object: {error}"))?,
        )
    });
    Ok(())
}

fn set_format(
    format: &mut Option<ListFormat>,
    iter: &mut impl Iterator<Item = String>,
    command: &str,
) -> std::result::Result<(), String> {
    let value = super::require_value(iter, "--format requires text or json")?;
    if format
        .replace(parse_list_format(&value, command)?)
        .is_some()
    {
        return Err(format!("{command} --format specified more than once"));
    }
    Ok(())
}

fn require_target(
    target: Option<AgentTarget>,
    command: &str,
) -> std::result::Result<AgentTarget, String> {
    target.ok_or_else(|| format!("{command} requires --target PANE|HANDLE or --ref JSON"))
}

fn parse_condition(value: &str) -> std::result::Result<AgentWaitCondition, String> {
    match value {
        "working" => Ok(AgentWaitCondition::Working),
        "blocked" => Ok(AgentWaitCondition::Blocked),
        "idle" => Ok(AgentWaitCondition::Idle),
        "done" => Ok(AgentWaitCondition::Done),
        "error" => Ok(AgentWaitCondition::Error),
        "quiescent" => Ok(AgentWaitCondition::Quiescent),
        "turn" => Ok(AgentWaitCondition::Turn),
        "gone" => Ok(AgentWaitCondition::Gone),
        _ => Err(format!("unknown agent wait condition `{value}`")),
    }
}

fn reject_rest(rest: Vec<String>, command: &str) -> std::result::Result<(), String> {
    match rest.first() {
        Some(value) => Err(unexpected(command, value)),
        None => Ok(()),
    }
}

fn unexpected(command: &str, value: &str) -> String {
    if is_pane_id(value) {
        positional_target(command, value)
    } else {
        format!("unexpected {command} argument `{value}`")
    }
}

fn is_pane_id(value: &str) -> bool {
    value.parse::<crate::pane::id::PaneId>().is_ok()
}

/// The error for a pane id written where only a flag may go, as in `agents get 3`.
fn positional_target(command: &str, pane: &str) -> String {
    format!("{command} takes its pane as a flag: `{command} --target {pane}`")
}

#[cfg(test)]
mod tests {
    use super::super::{ParsedCli, parse_cli_args};
    use super::*;

    fn parse_agents(args: Vec<String>) -> Result<ParsedAgents, String> {
        super::parse_agents(args, &mut Default::default())
    }

    fn parse_agents_args(
        args: Vec<String>,
    ) -> Result<(ControlCommand, Option<ListFormat>), String> {
        super::parse_agents_args(args, &mut Default::default())
    }

    #[test]
    fn response_commands_keep_capture_and_semantic_output_independent() {
        let parse = |values: &[&str]| {
            parse_agents_args(values.iter().map(|value| (*value).into()).collect())
        };
        let (command, _) = parse(&[
            "prompt",
            "--target",
            "3",
            "review",
            "--wait",
            "turn",
            "--timeout",
            "2m",
            "--result",
            "--capture",
            "text",
        ])
        .unwrap();
        assert!(matches!(
            command,
            ControlCommand::AgentPrompt {
                result: true,
                capture: Some(CaptureRender::Text),
                wait: Some(AgentWaitCondition::Turn),
                ..
            }
        ));
        let (command, _) = parse(&["response", "--target", "3"]).unwrap();
        assert!(matches!(
            command,
            ControlCommand::AgentResponse {
                target: AgentTarget::Pane(3)
            }
        ));
        // A handle is looked up before sending, written bare or as agents write it in text.
        for handle in ["codex-2", "rozi:codex-2"] {
            let (command, _) = parse(&["get", "--target", handle]).unwrap();
            assert!(matches!(
                command,
                ControlCommand::AgentGet {
                    target: AgentTarget::Handle(handle)
                } if handle == "codex-2"
            ));
        }
        for not_a_handle in ["codex", "codex-02", "rozi:dev/codex-2", "Codex-2"] {
            assert!(
                parse(&["get", "--target", not_a_handle]).is_err(),
                "{not_a_handle}"
            );
        }
        assert!(parse(&["prompt", "--target", "3", "review", "--result"]).is_err());
        let (command, _) = parse(&["prompt", "--target", "3", "--", "--help me"]).unwrap();
        assert!(matches!(
            command,
            ControlCommand::AgentPrompt { prompt, .. } if prompt == "--help me"
        ));
        assert!(
            parse(&[
                "prompt",
                "--target",
                "3",
                "review",
                "--wait",
                "gone",
                "--timeout",
                "2m",
                "--result"
            ])
            .is_err()
        );
    }

    #[test]
    fn option_values_never_consume_the_next_flag() {
        for (command, flags) in [
            ("list", vec!["--format"]),
            ("go", vec!["--location"]),
            ("get", vec!["--target", "--ref", "--format"]),
            (
                "read",
                vec!["--target", "--ref", "--scrollback", "--format"],
            ),
            (
                "wait",
                vec!["--target", "--ref", "--until", "--timeout", "--format"],
            ),
            (
                "prompt",
                vec![
                    "--target",
                    "--ref",
                    "--wait",
                    "--timeout",
                    "--capture",
                    "--format",
                ],
            ),
            (
                "report",
                vec![
                    "--target",
                    "--agent",
                    "--integration",
                    "--state",
                    "--seq",
                    "--native-session",
                ],
            ),
            ("release", vec!["--target", "--integration", "--seq"]),
        ] {
            for flag in flags {
                for following in [None, Some("--timeout"), Some("-h")] {
                    let mut args = vec![command.to_string(), flag.to_string()];
                    if let Some(next) = following {
                        args.push(next.to_string());
                    }
                    let error = parse_agents_args(args).unwrap_err();
                    assert!(
                        error.starts_with(&format!("{flag} requires")),
                        "{command} {flag}: {error}"
                    );
                }
            }
        }
        for args in [
            "wait --target --until done --timeout 1m",
            "prompt --ref --wait done --timeout 1m hello",
        ] {
            let error = parse_agents_args(args.split_whitespace().map(str::to_string).collect())
                .unwrap_err();
            assert!(error.contains("requires a value (got the flag"), "{error}");
        }
    }

    #[test]
    fn report_reasons_accept_literal_dash_prefixed_text() {
        for reason in ["-blocked", "--timeout", "-", "", "waiting for input"] {
            let (command, _) = parse_agents_args(
                [
                    "report",
                    "--agent",
                    "claude",
                    "--integration",
                    "hook-abc",
                    "--state",
                    "blocked",
                    "--reason",
                    reason,
                    "--seq",
                    "42",
                ]
                .into_iter()
                .map(str::to_string)
                .collect(),
            )
            .unwrap();
            assert!(matches!(command, ControlCommand::AgentReport {
                reason: Some(actual), seq: 42, ..
            } if actual == reason));
        }
        assert_eq!(
            parse_agents_args(vec!["report".into(), "--reason".into()]).unwrap_err(),
            "--reason requires text"
        );
        let (command, _) = parse_agents_args(
            [
                "report",
                "--agent",
                "claude",
                "--integration",
                "token",
                "--state",
                "working",
                "--unless-quiet",
                "done",
                "--ended",
                "--seq",
                "1",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
        )
        .unwrap();
        assert!(matches!(
            command,
            ControlCommand::AgentReport {
                unless_quiet: Some(crate::session::protocol::AgentState::Done),
                ended: true,
                ..
            }
        ));
        let report = |args: &str| {
            parse_agents_args(args.split_whitespace().map(str::to_string).collect())
                .map(|(command, _)| command)
        };
        // Without a state, a report only names the conversation, and claims nothing.
        assert!(matches!(
            report("report --agent antigravity --native-session c-1"),
            Ok(ControlCommand::AgentSession { agent, native_session, target: None, from_hook: false, response: None })
                if agent == "antigravity" && native_session == "c-1"
        ));
        assert_eq!(
            report("response --target 3 --recent 5").unwrap(),
            ControlCommand::AgentResponses {
                target: AgentTarget::Pane(3),
                limit: Some(5)
            }
        );
        assert!(report("response --target 3 --recent 0").is_err());
        assert_eq!(
            report("report --agent agy --native-session c-1 --integration t --seq 1").unwrap_err(),
            "--integration requires --state"
        );

        let (command, _) = parse_agents_args(vec![
            "report".into(),
            "--target".into(),
            "3".into(),
            "--agent".into(),
            "claude".into(),
            "--integration".into(),
            "hook-abc".into(),
            "--state".into(),
            "working".into(),
            "--native-session".into(),
            "opaque-123".into(),
            "--seq".into(),
            "42".into(),
        ])
        .unwrap();
        assert_eq!(
            command,
            ControlCommand::AgentReport {
                response: None,
                target: Some(3),
                agent: "claude".into(),
                integration: "hook-abc".into(),
                state: crate::session::protocol::AgentState::Working,
                reason: None,
                native_session: Some("opaque-123".into()),
                seq: 42,
                unless_quiet: None,
                ended: false,
            }
        );
    }

    #[test]
    fn prompt_capture_requires_a_turn_outcome() {
        let parse = |tail: &[&str]| {
            parse_agents_args(
                ["prompt", "--target", "3"]
                    .into_iter()
                    .chain(tail.iter().copied())
                    .map(str::to_string)
                    .collect(),
            )
        };
        let (command, _) = parse(&[
            "--wait",
            "turn",
            "--timeout",
            "1m",
            "--capture",
            "text",
            "hello",
        ])
        .unwrap();
        assert!(matches!(
            command,
            ControlCommand::AgentPrompt {
                wait: Some(AgentWaitCondition::Turn),
                capture: Some(CaptureRender::Text),
                ..
            }
        ));
        for tail in [
            vec!["--capture", "text", "hello"],
            vec![
                "--capture",
                "png",
                "--wait",
                "turn",
                "--timeout",
                "1m",
                "hello",
            ],
            vec![
                "--capture",
                "text",
                "--wait",
                "gone",
                "--timeout",
                "1m",
                "hello",
            ],
        ] {
            assert!(parse(&tail).is_err());
        }
        assert!(
            parse_agents_args(
                [
                    "wait",
                    "--target",
                    "3",
                    "--until",
                    "turn",
                    "--timeout",
                    "1m"
                ]
                .map(str::to_string)
                .to_vec()
            )
            .is_err()
        );
    }

    #[test]
    fn agents_namespace_owns_its_help() {
        for args in [
            vec!["agents"],
            vec!["agents", "--help"],
            vec!["agents", "-h"],
            vec!["agents", "wait", "--help"],
            vec!["--session", "dev", "agents", "--help"],
            // Never submitted to the agent as prompt text.
            vec!["agents", "prompt", "--target", "3", "--help"],
        ] {
            assert!(
                matches!(
                    parse_cli_args(args.iter().map(|arg| (*arg).to_string()).collect()),
                    Ok(ParsedCli::AgentsHelp)
                ),
                "{args:?} should print agents help"
            );
        }
    }

    #[test]
    fn parses_wait_with_a_semantic_deadline() {
        let (command, format) = parse_agents_args(vec![
            "wait".into(),
            "--target".into(),
            "3".into(),
            "--until".into(),
            "quiescent".into(),
            "--timeout".into(),
            "6h".into(),
            "--format".into(),
            "json".into(),
        ])
        .unwrap();
        assert_eq!(format, Some(ListFormat::Json));
        assert_eq!(
            command,
            ControlCommand::AgentWait {
                target: AgentTarget::Pane(3),
                until: AgentWaitCondition::Quiescent,
                timeout_ms: Some(21_600_000),
            }
        );

        let args = |list: &[&str]| list.iter().map(|arg| (*arg).to_string()).collect();
        let (command, _) = parse_agents_args(args(&[
            "wait",
            "--target",
            "3",
            "--until",
            "error",
            "--timeout",
            "2m",
        ]))
        .unwrap();
        assert_eq!(
            command,
            ControlCommand::AgentWait {
                target: AgentTarget::Pane(3),
                until: AgentWaitCondition::Error,
                timeout_ms: Some(120_000),
            }
        );
        let (command, _) = parse_agents_args(args(&[
            "prompt",
            "--target",
            "3",
            "--wait",
            "error",
            "--timeout",
            "2m",
            "Fix it",
        ]))
        .unwrap();
        assert!(matches!(
            command,
            ControlCommand::AgentPrompt {
                wait: Some(AgentWaitCondition::Error),
                ..
            }
        ));

        let (command, _) = parse_agents_args(vec![
            "prompt".into(),
            "--target".into(),
            "3".into(),
            "--wait".into(),
            "idle".into(),
            "--timeout".into(),
            "45s".into(),
            "fix the test".into(),
        ])
        .unwrap();
        assert_eq!(
            command,
            ControlCommand::AgentPrompt {
                result: false,
                target: AgentTarget::Pane(3),
                prompt: "fix the test".into(),
                wait: Some(AgentWaitCondition::Idle),
                timeout_ms: Some(45_000),
                capture: None,
                allow_working: false,
            }
        );
    }

    /// `list --all` asks for every agent anywhere, and `go` takes back the location it printed.
    #[test]
    fn list_all_and_go_round_trip_a_location() {
        let args = |list: &[&str]| list.iter().map(|arg| (*arg).to_string()).collect();
        let (command, format) =
            parse_agents_args(args(&["list", "--all", "--format", "json"])).unwrap();
        assert_eq!(command, ControlCommand::AgentsOverview);
        assert_eq!(format, Some(ListFormat::Json));
        let (command, _) = parse_agents_args(args(&[
            "go",
            "--location",
            r#"{"host":"workbox","session":"backend","pane":4,"row":{"publisher":"sessions","id":"fix"}}"#,
        ]))
        .unwrap();
        let ControlCommand::AgentGo { location } = command else {
            panic!("agent-go");
        };
        assert_eq!(location.host.as_deref(), Some("workbox"));
        assert_eq!(location.pane, 4);
        assert_eq!(
            location.row.as_ref().map(|row| row.id.as_str()),
            Some("fix")
        );
        let error = parse_agents_args(args(&["go"])).unwrap_err();
        assert!(error.contains("requires --location"), "{error}");
    }

    #[test]
    fn waits_need_a_deadline() {
        let args = |list: &[&str]| list.iter().map(|arg| (*arg).to_string()).collect();
        let error =
            parse_agents_args(args(&["wait", "--target", "3", "--until", "idle"])).unwrap_err();
        assert!(error.contains("requires --timeout"), "{error}");
        let error = parse_agents_args(args(&["prompt", "--target", "3", "--wait", "idle", "go"]))
            .unwrap_err();
        assert!(error.contains("--wait requires --timeout"), "{error}");
        let error = parse_agents_args(args(&["prompt", "--target", "3", "--timeout", "5s", "go"]))
            .unwrap_err();
        assert!(error.contains("only applies with --wait"), "{error}");
    }

    #[test]
    fn a_bare_pane_id_points_at_target() {
        let args = |list: &[&str]| list.iter().map(|arg| (*arg).to_string()).collect();
        for (command, expected) in [
            (vec!["get", "3"], "`agents get --target 3`"),
            (vec!["read", "3"], "`agents read --target 3`"),
            (
                vec!["wait", "3", "--until", "idle"],
                "`agents wait --target 3`",
            ),
            (vec!["prompt", "3", "fix it"], "`agents prompt --target 3`"),
        ] {
            let error = parse_agents_args(args(&command)).unwrap_err();
            assert!(error.contains(expected), "{command:?}: {error}");
        }
    }

    #[test]
    fn prompt_reads_stdin_only_when_selected_as_its_text() {
        let parse = |args: &[&str]| {
            let args = ["--target", "codex-3"]
                .iter()
                .chain(args)
                .map(|s| s.to_string())
                .collect();
            parse_prompt(args, "  line one\n--two 🦀\n".as_bytes()).map(|pair| pair.0)
        };
        assert!(matches!(
            parse(&["--stdin", "--wait", "turn", "--timeout", "1m", "--result"]),
            Ok(ControlCommand::AgentPrompt { prompt, wait: Some(AgentWaitCondition::Turn), result: true, .. })
                if prompt == "  line one\n--two 🦀"
        ));
        assert!(matches!(
            parse(&["--", "--stdin"]),
            Ok(ControlCommand::AgentPrompt { prompt, .. }) if prompt == "--stdin"
        ));
        assert!(parse(&["review", "--stdin"]).is_err());
        assert!(parse(&["--stdin", "--", "review"]).is_err());
    }

    #[test]
    fn ask_takes_everything_after_the_separator_as_its_text() {
        let args = |list: &[&str]| list.iter().map(|arg| (*arg).to_string()).collect();
        let parsed = parse_agents(args(&[
            "ask", "--target", "3", "--now", "--", "--why", "not?",
        ]))
        .unwrap();
        assert_eq!(
            parsed.command,
            ControlCommand::AgentAsk {
                target: AgentTarget::Pane(3),
                prompt: "--why not?".into(),
                parent: None,
                follows: None,
                asker_label: None,
                asker_address: None,
                attachments: Vec::new(),
                now: true,
                no_reply: false,
            }
        );
        assert_eq!(parsed.await_ms, None);
        let waiting = parse_agents(args(&[
            "ask",
            "--target",
            "3",
            "--wait",
            "--timeout",
            "1h30m",
            "--",
            "review",
        ]))
        .unwrap();
        assert_eq!(waiting.await_ms, Some(5_400_000));
        for incomplete in [&["--wait"][..], &["--timeout", "1m"][..]] {
            let mut list = vec!["ask", "--target", "3"];
            list.extend_from_slice(incomplete);
            list.extend(["--", "review"]);
            assert!(parse_agents(args(&list)).is_err(), "{incomplete:?}");
        }
        let message =
            parse_agents(args(&["ask", "--target", "3", "--no-reply", "--", "FYI"])).unwrap();
        assert!(matches!(
            message.command,
            ControlCommand::AgentAsk { no_reply: true, .. }
        ));
        assert!(
            parse_agents(args(&[
                "ask",
                "--target",
                "3",
                "--no-reply",
                "--wait",
                "--timeout",
                "1m",
                "--",
                "FYI"
            ]))
            .is_err()
        );
        let error = parse_agents_args(args(&["await", "--timeout", "1m", "rq_1"])).unwrap_err();
        assert!(error.contains("takes a request id first"), "{error}");
    }

    #[test]
    fn text_past_the_limit_is_refused_even_when_only_whitespace_reaches_it() {
        let read = |input: &str| super::read_text(input.as_bytes(), "ask", "the text", 8);
        let refused = Err("ask: the text is limited to 0 KiB".to_string());
        assert_eq!(read("12345678 \n"), refused);
        assert_eq!(read("do it        and more"), refused);
        assert_eq!(read("do it\n"), Ok("do it".to_string()));
    }

    #[test]
    fn seen_parses_targets_runs_and_format() {
        let args = |list: &[&str]| list.iter().map(|arg| (*arg).to_string()).collect();
        let (command, format) = parse_agents_args(args(&[
            "seen", "--target", "3", "--runs", "2", "--format", "json",
        ]))
        .unwrap();
        assert_eq!(
            command,
            ControlCommand::AgentSeen {
                target: AgentTarget::Pane(3),
                runs: Some(2),
            }
        );
        assert_eq!(format, Some(ListFormat::Json));

        let (command, format) = parse_agents_args(args(&["seen", "--target", "codex-2"])).unwrap();
        assert_eq!(
            command,
            ControlCommand::AgentSeen {
                target: AgentTarget::Handle("codex-2".into()),
                runs: None,
            }
        );
        assert_eq!(format, None);

        let reference = crate::session::protocol::AgentRef::for_test(4, 2, None);
        let ref_json = serde_json::to_string(&reference).unwrap();
        let (command, _) =
            parse_agents_args(args(&["seen", "--ref", &ref_json, "--runs", "0"])).unwrap();
        assert_eq!(
            command,
            ControlCommand::AgentSeen {
                target: AgentTarget::Ref(reference),
                runs: Some(0),
            }
        );

        assert!(parse_agents_args(args(&["seen"])).is_err());
        assert!(parse_agents_args(args(&["seen", "--target", "3", "--runs", "-1"])).is_err());
        assert!(
            parse_agents_args(args(&[
                "seen", "--target", "3", "--runs", "1", "--runs", "2"
            ]))
            .is_err()
        );
    }
}
