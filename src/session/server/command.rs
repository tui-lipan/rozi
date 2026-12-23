//! The command running in a pane, for the Activity tab.
//!
//! A command is worth listing once it has run for a while without taking over the keyboard or the
//! screen: a build, a test run or a server, and not an editor, a pager, a REPL or `ssh`. The shell
//! integration's marks (OSC 133) say when it starts and how it ended. Without them, a program that
//! holds the pane's foreground is followed while it runs, but its result is unknown.
use super::ServerPane;
use crate::pane::launch::{PromptQuoting, quote_for_prompt};
use crate::session::protocol::{
    CommandResult, PaneCommand, PaneCommandPhase, PaneProgress, PaneRuntimeState,
};
use std::time::{Duration, Instant};
use tui_lipan::{TerminalProgress, TerminalProgressState, TerminalSemanticEvent};

/// How long a command runs before it is listed, unless it reports progress. A command that has
/// used the keyboard or the whole screen starts over, so leaving an editor lists nothing.
pub(super) const LISTED_AFTER: Duration = Duration::from_secs(10);

/// Longest command line kept. The sidebar shows far less, and every client receives it.
const LINE_MAX_CHARS: usize = 200;

#[derive(Debug, Default)]
pub(super) struct CommandWatch {
    running: Option<Running>,
    /// The last listed command, until another one starts.
    ended: Option<PaneCommand>,
}

#[derive(Debug)]
struct Running {
    started: Instant,
    started_at: u64,
    /// When it last read single keys or drew on the alternate screen.
    interactive: Option<Instant>,
    /// The foreground process group, for a command no shell marked.
    unmarked: Option<Option<u32>>,
    line: String,
    progress: Option<PaneProgress>,
    listed: bool,
}

/// What one look at the pane says about its foreground program.
#[derive(Debug, Default)]
struct Sample<'a> {
    program: Option<&'a str>,
    arguments: &'a [String],
    pid: Option<u32>,
    interactive: bool,
    progress: Option<PaneProgress>,
}

impl CommandWatch {
    /// Follow the shell's marks in the order they arrived. A shell writes the end of one command
    /// and its next prompt together, so the pane's current phase alone would miss exit statuses.
    pub(super) fn observe(&mut self, events: &[TerminalSemanticEvent]) {
        for event in events {
            if let TerminalSemanticEvent::CommandPhaseChanged(phase) = event {
                match PaneCommandPhase::from(*phase) {
                    PaneCommandPhase::Executing => self.start(None),
                    PaneCommandPhase::Completed { exit_status } => self.finish(exit_status),
                    PaneCommandPhase::Prompt | PaneCommandPhase::Input => self.finish(None),
                    PaneCommandPhase::Unknown => {}
                }
            }
        }
    }

    fn start(&mut self, unmarked: Option<Option<u32>>) {
        self.ended = None;
        self.running = Some(Running {
            started: Instant::now(),
            started_at: crate::runtime_metrics::unix_time_millis() / 1000,
            interactive: None,
            unmarked,
            line: String::new(),
            progress: None,
            listed: false,
        });
    }

    /// The command ended, as its shell or the pane's own exit reports it.
    pub(super) fn finish(&mut self, exit_status: Option<i32>) {
        if let Some(running) = self.running.take()
            && running.listed
        {
            self.ended = Some(PaneCommand {
                line: running.line,
                started_at: running.started_at,
                progress: None,
                result: Some(CommandResult {
                    finished_at: crate::runtime_metrics::unix_time_millis() / 1000,
                    exit_status,
                }),
            });
        }
    }

    /// Follow a program in a pane whose shell marks nothing. Its end says nothing about how it
    /// went, so it leaves without a result.
    fn follow_unmarked(&mut self, sample: &Sample<'_>, shell: bool) {
        let running = sample.program.is_some() && !shell;
        let followed = self.running.as_ref().and_then(|running| running.unmarked);
        if !running {
            self.running = self.running.take().filter(|r| r.unmarked.is_none());
        } else if followed != Some(sample.pid) {
            self.start(Some(sample.pid));
        }
    }

    fn sample(&mut self, now: Instant, sample: &Sample<'_>) {
        let Some(running) = &mut self.running else {
            return;
        };
        if let Some(program) = sample.program {
            running.line = command_line(program, sample.arguments);
        }
        running.progress = sample.progress;
        if sample.interactive {
            running.interactive = Some(now);
            running.listed = false;
            return;
        }
        let settled = |since: Instant| now.duration_since(since) >= LISTED_AFTER;
        running.listed |= !running.line.is_empty()
            && running.interactive.is_none_or(settled)
            && (sample.progress.is_some() || settled(running.started));
    }

    /// The command to publish: the one running once it is listed, else how the last one ended.
    fn published(&self) -> Option<Box<PaneCommand>> {
        match &self.running {
            Some(running) => running.listed.then(|| {
                Box::new(PaneCommand {
                    line: running.line.clone(),
                    started_at: running.started_at,
                    progress: running.progress,
                    result: None,
                })
            }),
            None => self.ended.clone().map(Box::new),
        }
    }
}

/// Bring the pane's command up to date with `runtime`, the state just read from it.
pub(super) fn sync(pane: &mut ServerPane, runtime: &PaneRuntimeState) -> Option<Box<PaneCommand>> {
    let mut sample = Sample {
        program: runtime.foreground_program.as_deref(),
        arguments: &runtime.foreground_arguments,
        pid: runtime.foreground_pid,
        ..Sample::default()
    };
    if runtime.command_phase == PaneCommandPhase::Unknown && pane.pty.is_some() {
        pane.command
            .follow_unmarked(&sample, runtime.foreground_shell);
    }
    if pane.command.running.is_some() {
        sample.interactive = pane.screen().is_alternate_screen() || reads_keys(pane);
        sample.progress = pane.screen().progress().map(PaneProgress::from);
        pane.command.sample(Instant::now(), &sample);
    }
    pane.command.published()
}

#[cfg(unix)]
fn reads_keys(pane: &ServerPane) -> bool {
    pane.pty
        .as_ref()
        .is_some_and(|pty| pty.line_input() == Some(false))
}

/// ConPTY does not say how a program reads its input, so only the alternate screen tells there.
#[cfg(not(unix))]
fn reads_keys(_pane: &ServerPane) -> bool {
    false
}

impl From<TerminalProgress> for PaneProgress {
    fn from(progress: TerminalProgress) -> Self {
        Self {
            percent: progress.percent,
            failing: progress.state == TerminalProgressState::Error,
            paused: progress.state == TerminalProgressState::Paused,
        }
    }
}

fn command_line(program: &str, arguments: &[String]) -> String {
    // Quoted as it would be typed, so `sh -c 'make; make install'` does not read as two commands.
    let quoted = |word: &String| quote_for_prompt(word, PromptQuoting::Posix);
    let words = std::iter::once(program.to_string()).chain(arguments.iter().map(quoted));
    let mut line = String::new();
    for word in words {
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&word);
        if let Some((end, _)) = line.char_indices().nth(LINE_MAX_CHARS) {
            line.truncate(end);
            break;
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use tui_lipan::TerminalCommandPhase::{Completed, Executing, Prompt};

    fn phases(watch: &mut CommandWatch, phases: &[tui_lipan::TerminalCommandPhase]) {
        let events: Vec<_> = phases
            .iter()
            .map(|phase| TerminalSemanticEvent::CommandPhaseChanged(*phase))
            .collect();
        watch.observe(&events);
    }

    fn cargo(arguments: &[String]) -> Sample<'_> {
        Sample {
            program: Some("cargo"),
            arguments,
            ..Sample::default()
        }
    }

    #[test]
    fn a_long_command_is_listed_and_keeps_its_exit_status() {
        let test = ["test".to_string()];
        let mut watch = CommandWatch::default();
        let start = Instant::now();
        phases(&mut watch, &[Executing]);
        watch.sample(start + Duration::from_secs(5), &cargo(&test));
        assert_eq!(watch.published(), None, "a short command stays out");
        watch.sample(start + LISTED_AFTER + Duration::from_secs(1), &cargo(&test));
        let listed = watch.published().expect("listed");
        assert_eq!((listed.line.as_str(), listed.result), ("cargo test", None));

        // The end, the prompt and the next command can all arrive in one read.
        phases(
            &mut watch,
            &[
                Completed {
                    exit_status: Some(101),
                },
                Prompt,
            ],
        );
        let ended = watch.published().expect("kept until the next command");
        assert_eq!(ended.line, "cargo test");
        assert_eq!(ended.result.unwrap().exit_status, Some(101));
        phases(&mut watch, &[Executing]);
        assert_eq!(watch.published(), None);
    }

    #[test]
    fn progress_lists_a_command_at_once() {
        let mut watch = CommandWatch::default();
        phases(&mut watch, &[Executing]);
        let progress = PaneProgress {
            percent: Some(40),
            ..PaneProgress::default()
        };
        watch.sample(
            Instant::now(),
            &Sample {
                progress: Some(progress),
                ..cargo(&[])
            },
        );
        assert_eq!(watch.published().unwrap().progress, Some(progress));
    }

    /// An editor restores the terminal a moment before it exits, so a look in between must not
    /// take it for a command that ran quietly all along.
    #[test]
    fn a_program_in_use_is_never_listed() {
        let mut watch = CommandWatch::default();
        let start = Instant::now();
        phases(&mut watch, &[Executing]);
        let quit = start + Duration::from_secs(600);
        watch.sample(
            quit,
            &Sample {
                interactive: true,
                ..cargo(&[])
            },
        );
        watch.sample(quit + Duration::from_millis(250), &cargo(&[]));
        assert_eq!(watch.published(), None);
        phases(
            &mut watch,
            &[
                Completed {
                    exit_status: Some(0),
                },
                Prompt,
            ],
        );
        assert_eq!(watch.published(), None);
    }

    #[test]
    fn a_command_without_marks_leaves_without_a_result() {
        let sample = |pid| Sample {
            pid: Some(pid),
            ..cargo(&[])
        };
        let mut watch = CommandWatch::default();
        let later = Instant::now() + LISTED_AFTER + Duration::from_secs(1);
        watch.follow_unmarked(&sample(7), false);
        watch.sample(later, &sample(7));
        assert!(watch.published().is_some());
        watch.follow_unmarked(&sample(8), false);
        assert_eq!(
            watch.published(),
            None,
            "another program starts its own time"
        );
        watch.sample(later, &sample(8));
        assert!(watch.published().is_some());
        watch.follow_unmarked(&sample(9), true);
        assert_eq!(watch.published(), None);
    }
}
