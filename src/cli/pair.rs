//! `rozi pair`: shows a code that lets a phone sign in to this host over SSH.

use std::cell::RefCell;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tui_lipan::prelude::*;
use tui_lipan::{QrCode, QrEcc, TransitionConfig};

use super::args::PairCli;
use crate::pairing::{self, Offer, Pairing, Relay, Said};
use crate::session::remote::RemoteTarget;

/// How often it looks for the phone's answer.
const LOOK: Duration = Duration::from_millis(250);
/// The code turns green before the phone's name takes its place, which then stays for a moment.
const GREEN: Duration = Duration::from_millis(700);
const GOODBYE: Duration = Duration::from_secs(4);
/// The time left is worth a look from here on.
const SOON: Duration = Duration::from_secs(30);

const CANCELLED: &str = "cancelled. The code is no longer valid.";

/// Set when the process is asked to end, so that it takes the key back first.
static STOPPED: AtomicBool = AtomicBool::new(false);

pub(crate) fn run_pair_cli(cli: PairCli) -> std::result::Result<(), String> {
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

/// How a pairing ended.
enum End {
    Paired { phone: String, user: String },
    RanOut,
    Failed(String),
    Cancelled,
}

/// A pairing a phone can answer now.
struct Open {
    run: Run,
    link: Arc<str>,
    user: String,
    place: Arc<str>,
}

/// Where a pairing runs.
enum Run {
    Here(Pairing),
    There(Relay),
}

impl Open {
    /// Asks the machine and its SSH server, so it can take some seconds.
    fn new(cli: &PairCli) -> std::result::Result<Self, String> {
        if let Some(target) = super::worktrees::resolve_target(cli.remote.as_deref())? {
            let config = crate::config::load_config().config.remote;
            let relay = Relay::open(&target, &config)?;
            return Ok(Self {
                link: relay.link.as_str().into(),
                place: relay.place.as_str().into(),
                user: relay.user.clone(),
                run: Run::There(relay),
            });
        }
        let offer = Offer::find(cli.hosts.clone(), cli.port, cli.also.clone())?;
        let keys = match &cli.authorized_keys {
            Some(path) => std::path::absolute(path).map_err(|error| error.to_string())?,
            None => crate::platform::ssh_server::keys_file().ok_or("HOME is not set")?,
        };
        let env = crate::platform::paths::PlatformEnv::from_process();
        let state = crate::platform::paths::private_state_dir(&env)
            .map_err(|error| format!("could not use the state directory: {error}"))?;
        if STOPPED.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        let pairing = Pairing::open(state.join("pairing"), keys.clone()).map_err(|error| {
            format!(
                "could not let a phone in through {}: {error}",
                keys.display()
            )
        })?;
        Ok(Self {
            link: offer.link(pairing.secret())?.into(),
            run: Run::Here(pairing),
            place: format!("{}@{}", offer.user, offer.addresses[0]).into(),
            user: offer.user,
        })
    }

    fn end(&self) -> Option<End> {
        let phone = match &self.run {
            Run::Here(pairing) => pairing.paired(),
            Run::There(relay) => match relay.end() {
                Some(Err(_)) if self.left().is_zero() => None,
                Some(Err(why)) => return Some(End::Failed(why)),
                paired => paired.and_then(std::result::Result::ok),
            },
        };
        if let Some(phone) = phone {
            let user = self.user.clone();
            return Some(End::Paired { phone, user });
        }
        self.left().is_zero().then_some(End::RanOut)
    }

    fn left(&self) -> Duration {
        match &self.run {
            Run::Here(pairing) => pairing.left(),
            Run::There(relay) => relay.left(),
        }
    }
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
    let open = Open::new(cli)?;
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
    let open = Open::new(&PairCli {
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
            link.send(Msg::Opened(Box::new(Open::new(&cli))));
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
                        link.send(Msg::Opened(Box::new(Open::new(&cli))));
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
                duration: GREEN / 2,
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
                let why = Text::new(why.clone()).overflow(Overflow::Wrap);
                VStack::new()
                    .width(Length::Px(width))
                    .children([
                        why.into(),
                        line("", dim),
                        line("r try again  ·  q close", dim),
                    ])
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

/// Dark enough for the code to stay readable while it turns.
const PAIRED: Color = Color::Rgb(0x2e, 0xa0, 0x43);

/// The code with the widest margin there is room for, and as many words as fit.
fn code_view(open: &Open, copied: bool, viewport: Rect, green: f32) -> Element {
    let room = (viewport.w, viewport.h);
    let left = open.left();
    let words = Words {
        place: open.place.clone(),
        left: format!("{}:{:02} left", left.as_secs() / 60, left.as_secs() % 60),
        soon: left < SOON,
        copied,
    };
    let code = |margin| {
        QrCode::new(open.link.clone())
            .ecc(QrEcc::Low)
            .quiet_zone(margin)
            .dark(Color::Rgb(0, 0, 0).blend_toward(PAIRED, green))
            // A theme may give the terminal another white.
            .light(Color::Rgb(255, 255, 255))
    };
    let Some((code, shape)) =
        fitting(|margin| code(margin).size(), room).map(|(margin, shape)| (code(margin), shape))
    else {
        let (width, height) = code(MARGINS[MARGINS.len() - 1]).size().unwrap_or_default();
        let warning = format!(
            "The code needs {width}x{height} cells, and there are {}x{}.\n\
             Make the window larger or its text smaller.",
            room.0, room.1
        );
        let warning = Text::new(warning).style(Style::new().fg(Color::Yellow));
        return VStack::new()
            .align(Align::Center)
            .children(words.around(Some(warning.into())))
            .into();
    };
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

/// Words matter more than a wide margin, and the code more than words.
fn fitting(size: impl Fn(u16) -> Option<(u16, u16)>, room: (u16, u16)) -> Option<(u16, Shape)> {
    let fits = |margin| Some((margin, Shape::of(size(margin)?, room)?));
    let with_words = |margin| fits(margin).filter(|(_, shape)| *shape != Shape::Alone);
    MARGINS
        .into_iter()
        .find_map(with_words)
        .or_else(|| MARGINS.into_iter().find_map(fits))
}

/// Four is what the standard asks for. Phones read a code with less as well.
const MARGINS: [u16; 3] = [4, 2, 1];
/// Rows of words above and below the code, with an empty one next to it on each side.
const STACKED: u16 = 7;
/// Columns for the words beside the code, and the gap before them.
const BESIDE: u16 = 30;
const GAP: u16 = 2;

#[derive(Debug, PartialEq, Eq)]
enum Shape {
    Stacked,
    Beside,
    /// Without any words.
    Alone,
}

impl Shape {
    /// How a code of this size fits, if it does.
    fn of((width, height): (u16, u16), room: (u16, u16)) -> Option<Self> {
        if width <= room.0 && height + STACKED <= room.1 {
            Some(Self::Stacked)
        } else if width + GAP + BESIDE <= room.0 && height <= room.1 {
            Some(Self::Beside)
        } else if width <= room.0 && height <= room.1 {
            Some(Self::Alone)
        } else {
            None
        }
    }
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
    fn a_common_code_fits_a_small_terminal() {
        // Two addresses, and a user and a name of a usual length.
        let link = format!("ROZI://PAIR/{}", "A7".repeat(50));
        let shape = |room| {
            let size = |margin| {
                QrCode::new(link.clone())
                    .ecc(QrEcc::Low)
                    .quiet_zone(margin)
                    .size()
            };
            fitting(size, room)
        };
        assert_eq!(shape((80, 24)), Some((4, Shape::Beside)));
        assert_eq!(shape((80, 40)), Some((4, Shape::Stacked)));
        assert_eq!(shape((40, 20)), Some((2, Shape::Alone)));
        assert_eq!(shape((35, 18)), Some((1, Shape::Alone)));
        assert_eq!(shape((34, 18)), None);
    }
}
