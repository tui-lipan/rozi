//! `rozi pair`: shows a code that lets a phone sign in to this host over SSH.

use std::cell::RefCell;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tui_lipan::TransitionConfig;
use tui_lipan::prelude::*;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::args::PairCli;
use crate::pairing::{self, End, Open, Said, Terms};
use crate::session::remote::RemoteTarget;
use crate::view::capitalized;
use crate::view::pairing_code::{
    BESIDE, GAP, PAIRED, SOON, Shape, TURNS, code, fitting, smallest, time_left,
};

/// How often it looks for the phone's answer.
const LOOK: Duration = Duration::from_millis(250);
/// The code stays green for a moment before the phone's name takes its place.
const GREEN: Duration = Duration::from_millis(700);
const GOODBYE: Duration = Duration::from_secs(4);

const CANCELLED: &str = "cancelled. The code is no longer valid.";

/// Set when the process is asked to end, so that it takes the key back first.
static STOPPED: AtomicBool = AtomicBool::new(false);

pub(crate) fn run_pair_cli(cli: PairCli) -> std::result::Result<(), String> {
    if cli.manage {
        let target = super::worktrees::resolve_target(cli.remote.as_deref())?;
        let list = pairing::devices(
            target.as_ref(),
            &crate::config::load_config().config.remote,
            cli.authorized_keys.as_deref(),
            cli.revoke.as_deref(),
        )?;
        if cli.json {
            return print_now(&serde_json::to_string(&list).map_err(|error| error.to_string())?);
        }
        if let Some(id) = cli.revoke {
            return print_now(&format!(
                "Removed paired key {id}. Existing connections stay open."
            ));
        }
        if list.devices.is_empty() {
            return print_now("No devices with a rozi pairing marker.");
        }
        for device in list.devices {
            print_now(&format!("{}  {}", device.id, device.name))?;
        }
        return Ok(());
    }
    stop_on_hangup()?;
    if cli.attended {
        end_with_input();
    }
    let end = if cli.link || !std::io::stdout().is_terminal() {
        wait_beside_link(&cli)?
    } else {
        let end = Rc::new(RefCell::new(End::Cancelled));
        App::new()
            .mount(PairScreen {
                cli: Arc::new(cli),
                end: end.clone(),
            })
            .run()
            .map_err(|error| error.to_string())?;
        // It may still be looking for a way in, and need not open one any more.
        STOPPED.store(true, Ordering::Relaxed);
        end.replace(End::Cancelled)
    };
    match end {
        End::Paired { phone, user } => {
            eprintln!("Paired with {phone}. It can sign in as {user} from now on.");
            Ok(())
        }
        End::RanOut => {
            Err("no phone answered in time. Run `rozi pair` again for a new code.".into())
        }
        End::Failed(error) => Err(error),
        End::Cancelled => Err(CANCELLED.into()),
    }
}

/// Lets a phone in to this machine, or to the one that `--remote` names.
fn open(cli: &PairCli) -> std::result::Result<Open, String> {
    if let Some(target) = super::worktrees::resolve_target(cli.remote.as_deref())? {
        return Open::there(&target, &crate::config::load_config().config.remote);
    }
    let terms = Terms {
        hosts: cli.hosts.clone(),
        also: cli.also.clone(),
        port: cli.port,
        authorized_keys: cli.authorized_keys.clone(),
    };
    Open::here(terms, || !STOPPED.load(Ordering::Relaxed))
}

/// For a terminal that cannot show a code, and for scripts.
fn wait_beside_link(cli: &PairCli) -> std::result::Result<End, String> {
    let interrupt = || {
        crate::platform::server_lifecycle::interrupt_is_hangup().map_err(|error| error.to_string())
    };
    // The far rozi tidies up by itself, and signing in there can take a while.
    if cli.remote.is_none() {
        interrupt()?;
    }
    let open = open(cli)?;
    interrupt()?;
    print_now(&open.link)?;
    Ok(wait_for(&open))
}

fn wait_for(open: &Open) -> End {
    loop {
        if let Some(end) = open.end() {
            return end;
        }
        if STOPPED.load(Ordering::Relaxed) {
            return End::Cancelled;
        }
        std::thread::sleep(LOOK);
    }
}

fn print_now(line: &str) -> std::result::Result<(), String> {
    let mut out = std::io::stdout();
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .map_err(|error| error.to_string())
}

fn stop_on_hangup() -> std::result::Result<(), String> {
    let stop = Box::new(|| STOPPED.store(true, Ordering::Relaxed));
    crate::platform::server_lifecycle::on_hangup(stop).map_err(|error| error.to_string())
}

/// Whoever started this is gone once standard input closes, also when they went without a word.
fn end_with_input() {
    std::thread::spawn(|| {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        STOPPED.store(true, Ordering::Relaxed);
    });
}

/// Runs on the host that `rozi --remote <HOST> pair` named.
pub(crate) fn run_pair_serve_cli(also: Option<String>) -> std::result::Result<(), String> {
    stop_on_hangup()?;
    end_with_input();
    let open = open(&PairCli {
        also,
        ..PairCli::default()
    })?;
    let say =
        |said: &Said| print_now(&serde_json::to_string(said).map_err(|error| error.to_string())?);
    say(&Said::Open {
        link: open.link.to_string(),
        user: open.user.clone(),
        place: open.place.to_string(),
        seconds: open.left().as_secs(),
    })?;
    match wait_for(&open) {
        End::Paired { phone, .. } => say(&Said::Paired(phone)),
        End::Failed(why) => Err(why),
        End::RanOut | End::Cancelled => Err("the code is no longer valid".into()),
    }
}

/// The hosts a phone could be let in to from here.
pub(crate) fn run_pair_list_cli(json: bool) {
    let hosts = known_hosts();
    if json {
        let hosts: Vec<_> = hosts
            .iter()
            .map(|host| serde_json::json!({ "host": host.to_spec(), "name": host.display_label() }))
            .collect();
        println!("{}", serde_json::json!({ "hosts": hosts }));
    } else {
        for host in hosts {
            println!("{}", host.to_spec());
        }
    }
}

/// Those in rozi's configuration, then those saved in it, those used last, then those of `~/.ssh/config`.
fn known_hosts() -> Vec<RemoteTarget> {
    let mut registry = crate::state::HostRegistry::default();
    let recent = crate::session::read_recent_remotes();
    registry.seed(
        &crate::config::load_config().config.remote,
        &crate::session::read_saved_hosts(),
        &recent,
        &[],
    );
    let mut hosts: Vec<_> = registry.iter().map(|entry| entry.target.clone()).collect();
    if let Some(home) = crate::platform::paths::home_directory() {
        for host in crate::session::remote::ssh_config::hosts(home.as_ref()) {
            if !hosts.contains(&host) && !only_has_git(host.host()) {
                hosts.push(host);
            }
        }
    }
    hosts
}

/// Many people name these in `~/.ssh/config` for a key, and nobody signs in there.
fn only_has_git(host: &str) -> bool {
    ["github.com", "gitlab.com", "bitbucket.org", "codeberg.org"]
        .iter()
        .any(|forge| host.starts_with(forge))
}

pub(crate) fn run_pair_hold_cli(ticket: PathBuf, public: &str) -> std::result::Result<(), String> {
    pairing::hold(&ticket, public)
}

pub(crate) fn run_pair_accept_cli(ticket: &Path, keys: &Path) -> std::result::Result<(), String> {
    pairing::accept(ticket, keys, std::io::stdin().lock())?;
    println!(
        "{}",
        serde_json::json!({ "rozi": env!("CARGO_PKG_VERSION") })
    );
    Ok(())
}

struct PairScreen {
    cli: Arc<PairCli>,
    /// What to say in the terminal once the screen is gone.
    end: Rc<RefCell<End>>,
}

#[derive(Default)]
enum Stage {
    #[default]
    Opening,
    Open(Open),
    Paired {
        open: Open,
        phone: String,
        since: Instant,
    },
    /// Nothing more comes of it, and why.
    Over(String),
}

#[derive(Default)]
struct State {
    stage: Stage,
    copied: bool,
}

enum Msg {
    Opened(Box<std::result::Result<Open, String>>),
    Look,
}

fn look_again(ctx: &Context<PairScreen>) -> Command {
    ctx.link().command_after(LOOK, |link| {
        link.send(Msg::Look);
    })
}

impl Component for PairScreen {
    type Message = Msg;
    type Properties = ();
    type State = State;

    fn create_state(&self, _props: &()) -> State {
        State::default()
    }

    fn init(&mut self, ctx: &mut Context<Self>) -> Update {
        let cli = self.cli.clone();
        Update::command_only(ctx.link().command(move |link| {
            // Looking goes on until the end, for the process can be asked to stop at any time.
            link.send(Msg::Look);
            link.send(Msg::Opened(Box::new(open(&cli))));
        }))
    }

    fn update(&mut self, msg: Msg, ctx: &mut Context<Self>) -> Update {
        match msg {
            Msg::Opened(opened) => {
                ctx.state.stage = match *opened {
                    Ok(open) => Stage::Open(open),
                    Err(error) => {
                        self.end.replace(End::Failed(error.clone()));
                        Stage::Over(error)
                    }
                };
                Update::full()
            }
            Msg::Look => {
                self.look(ctx);
                Update::render_with_command(look_again(ctx))
            }
        }
    }

    fn on_key(&mut self, key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
        let stage = &ctx.state.stage;
        match key.code {
            _ if matches!(stage, Stage::Paired { .. }) => ctx.quit(),
            KeyCode::Char('q') | KeyCode::Esc => ctx.quit(),
            KeyCode::Char('c') if key.mods.ctrl => ctx.quit(),
            KeyCode::Char('c') => {
                let Stage::Open(open) = stage else {
                    return KeyUpdate::unhandled(Update::none());
                };
                ctx.state.copied = ctx.clipboard().copy(&open.link).is_ok();
            }
            KeyCode::Char('r') if matches!(stage, Stage::Over(_)) => {
                ctx.state.stage = Stage::Opening;
                ctx.state.copied = false;
                self.end.replace(End::Cancelled);
                let cli = self.cli.clone();
                return KeyUpdate::handled(Update::render_with_command(ctx.link().command(
                    move |link| {
                        link.send(Msg::Opened(Box::new(open(&cli))));
                    },
                )));
            }
            _ => return KeyUpdate::unhandled(Update::none()),
        }
        KeyUpdate::handled(Update::full())
    }

    fn view(&self, ctx: &Context<Self>) -> Element {
        let dim = Style::new().dim();
        let line = |text: &str, style| -> Element { Text::new(text).style(style).into() };
        let green = ctx.transition(
            "green",
            if matches!(ctx.state.stage, Stage::Paired { .. }) {
                1.0_f32
            } else {
                0.0
            },
            TransitionConfig {
                duration: TURNS,
                ..TransitionConfig::default()
            },
        );
        let content = match &ctx.state.stage {
            Stage::Opening => Spinner::new()
                .label("Looking for a way into this machine")
                .label_style(dim)
                .into(),
            Stage::Open(open) => code_view(open, ctx.state.copied, ctx.viewport(), 0.0),
            Stage::Paired { open, since, .. } if since.elapsed() < GREEN => {
                code_view(open, false, ctx.viewport(), green)
            }
            Stage::Paired { open, phone, .. } => VStack::new()
                .align(Align::Center)
                .children([
                    line(&format!("✓ {phone} is in"), Style::new().fg(PAIRED).bold()),
                    line("", dim),
                    line(
                        &format!("It can sign in as {} from now on.", open.user),
                        Style::new(),
                    ),
                    line("any key closes", dim),
                ])
                .into(),
            Stage::Over(why) => {
                let width = ctx.viewport().w.saturating_sub(4).clamp(1, 60);
                let keys = ["", "r try again  ·  q close"].map(|text| line(text, dim));
                VStack::new()
                    .align(Align::Center)
                    .children(centered(&capitalized(why), width, Style::new()).chain(keys))
                    .into()
            }
        };
        Center::new().child(content).into()
    }
}

impl PairScreen {
    /// Moves on when a phone answered or the time is up.
    fn look(&self, ctx: &mut Context<Self>) {
        if STOPPED.load(Ordering::Relaxed) {
            return ctx.quit();
        }
        if let Stage::Paired { since, .. } = &ctx.state.stage {
            if since.elapsed() > GOODBYE {
                ctx.quit();
            }
            return;
        }
        let Stage::Open(open) = &ctx.state.stage else {
            return;
        };
        let Some(end) = open.end() else { return };
        let Stage::Open(open) = std::mem::take(&mut ctx.state.stage) else {
            return;
        };
        ctx.state.stage = match &end {
            End::Paired { phone, .. } => Stage::Paired {
                open,
                phone: phone.clone(),
                since: Instant::now(),
            },
            // Dropping the pairing takes its key back.
            End::Failed(why) => Stage::Over(why.clone()),
            _ => Stage::Over("No phone answered in time, so the code is no longer valid.".into()),
        };
        self.end.replace(end);
    }
}

/// The code with the widest margin there is room for, and as many words as fit.
fn code_view(open: &Open, copied: bool, viewport: Rect, green: f32) -> Element {
    let room = (viewport.w, viewport.h);
    let left = open.left();
    let words = Words {
        place: open.place.clone(),
        left: time_left(left),
        soon: left < SOON,
        copied,
    };
    let fits = |shapes: &[Shape]| fitting(&open.link, room, shapes);
    let Some((margin, shape)) =
        fits(&[Shape::Stacked, Shape::Beside]).or_else(|| fits(&[Shape::Alone]))
    else {
        let (width, height) = smallest(&open.link);
        let warning = format!(
            "The code needs {width}x{height} cells, and there are {}x{}.\n\
             Make the window larger or its text smaller.",
            room.0, room.1
        );
        let warning = centered(&warning, room.0.max(1), Style::new().fg(Color::Yellow));
        let warning = VStack::new()
            .align(Align::Center)
            .height(Length::Auto)
            .children(warning);
        return VStack::new()
            .align(Align::Center)
            .children(words.around(Some(warning.into())))
            .into();
    };
    let code = code(&open.link, margin, green);
    match shape {
        Shape::Stacked => VStack::new()
            .align(Align::Center)
            .children(words.around(Some(code.into())))
            .into(),
        Shape::Beside => HStack::new()
            .align(Align::Center)
            .gap(GAP)
            .child(code)
            .child(
                VStack::new()
                    .width(Length::Px(BESIDE))
                    .height(Length::Auto)
                    .children(words.around(None)),
            )
            .into(),
        Shape::Alone => code.into(),
    }
}

/// A row for each line of `text`, for a wrapped [`Text`] keeps its lines to the left.
fn centered(text: &str, width: u16, style: Style) -> impl Iterator<Item = Element> {
    lines(text, width)
        .into_iter()
        .map(move |line| Text::new(line).style(style).into())
}

/// `text` in lines of up to `width` cells. Only words that need more, such as paths, are broken.
fn lines(text: &str, width: u16) -> Vec<String> {
    let width = usize::from(width);
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            if !line.is_empty() {
                if line.width() + 1 + word.width() <= width {
                    line.push(' ');
                } else {
                    lines.push(std::mem::take(&mut line));
                }
            }
            for letter in word.graphemes(true) {
                if !line.is_empty() && line.width() + letter.width() > width {
                    lines.push(std::mem::take(&mut line));
                }
                line.push_str(letter);
            }
        }
        lines.push(line);
    }
    lines
}

struct Words {
    place: Arc<str>,
    left: String,
    /// Not much is left.
    soon: bool,
    copied: bool,
}

impl Words {
    /// What to do above, and what is going on below, with `middle` in between.
    fn around(&self, middle: Option<Element>) -> Vec<Element> {
        let dim = Style::new().dim();
        let copy = if self.copied {
            "copied"
        } else {
            "copy the link"
        };
        let mut words: Vec<Element> = vec![
            Text::new("Scan with rozi on your phone")
                .style(Style::new().bold())
                .into(),
            Text::new("Hosts, then Add host").style(dim).into(),
            Text::new("").into(),
        ];
        if let Some(middle) = middle {
            words.extend([middle, Text::new("").into()]);
        }
        words.extend([
            Text::new(self.place.clone())
                .overflow(Overflow::Ellipsis)
                .into(),
            Text::new(self.left.clone())
                .style(if self.soon {
                    Style::new().fg(Color::Yellow)
                } else {
                    Style::new()
                })
                .into(),
            Text::new(format!("c {copy}  ·  q cancel"))
                .style(dim)
                .into(),
        ]);
        words
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_break_between_words_and_only_long_words_break_themselves() {
        assert_eq!(lines("one two three", 7), ["one two", "three"]);
        assert_eq!(lines("one\ntwo", 7), ["one", "two"]);
        assert_eq!(
            lines(r"in C:\ssh\keys: no", 7),
            ["in", r"C:\ssh\", "keys:", "no"]
        );
        assert_eq!(lines("日本語", 4), ["日本", "語"]);
    }
}
