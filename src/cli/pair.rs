//! `rozi pair`: shows a code that lets a phone sign in to this host over SSH.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tui_lipan::prelude::*;
use tui_lipan::{QrCode, QrEcc};

use super::args::PairCli;
use crate::pairing::{self, Offer, Pairing};

/// How often it looks for the phone's answer.
const LOOK: Duration = Duration::from_millis(250);

/// Set when the process is asked to end, so that it takes the key back first.
static STOPPED: AtomicBool = AtomicBool::new(false);

pub(crate) fn run_pair_cli(cli: PairCli) -> std::result::Result<(), String> {
    if cfg!(not(unix)) {
        return Err(
            "pairing works on Linux, macOS and NetBSD. On Windows, add the key that the phone shows to `authorized_keys` by hand."
                .into(),
        );
    }
    let offer = Offer::find(cli.hosts, cli.port)?;
    let keys = match cli.authorized_keys {
        Some(path) => std::path::absolute(path).map_err(|error| error.to_string())?,
        None => PathBuf::from(crate::platform::paths::home_directory().ok_or("HOME is not set")?)
            .join(".ssh/authorized_keys"),
    };
    let env = crate::platform::paths::PlatformEnv::from_process();
    let state = crate::platform::paths::private_state_dir(&env)
        .map_err(|error| format!("could not use the state directory: {error}"))?;
    let stop = Box::new(|| STOPPED.store(true, Ordering::Relaxed));
    crate::platform::server_lifecycle::on_hangup(stop).map_err(|error| error.to_string())?;
    let pairing = Pairing::open(state.join("pairing"), keys.clone()).map_err(|error| {
        format!(
            "could not let a phone in through {}: {error}",
            keys.display()
        )
    })?;
    let pairing = Rc::new(pairing);
    let link = offer.link(pairing.secret());
    if cli.link || !std::io::stdout().is_terminal() {
        println!("{link}");
        std::io::stdout()
            .flush()
            .map_err(|error| error.to_string())?;
        crate::platform::server_lifecycle::interrupt_is_hangup()
            .map_err(|error| error.to_string())?;
        while !is_over(&pairing) {
            std::thread::sleep(LOOK);
        }
    } else {
        App::new()
            .mount(PairScreen {
                pairing: pairing.clone(),
                link: link.into(),
                place: format!("{}@{}", offer.user, offer.addresses[0]).into(),
            })
            .run()
            .map_err(|error| error.to_string())?;
    }
    match pairing.paired() {
        Some(phone) => {
            eprintln!(
                "Paired with {phone}. It can sign in as {} from now on.",
                offer.user
            );
            Ok(())
        }
        None if pairing.left().is_zero() => {
            Err("no phone answered in time. Run `rozi pair` again for a new code.".into())
        }
        None => Err("cancelled. The code is no longer valid.".into()),
    }
}

pub(crate) fn run_pair_accept_cli(ticket: PathBuf) -> std::result::Result<(), String> {
    pairing::accept(&ticket, std::io::stdin().lock())?;
    println!(
        "{}",
        serde_json::json!({ "rozi": env!("CARGO_PKG_VERSION") })
    );
    Ok(())
}

fn is_over(pairing: &Pairing) -> bool {
    STOPPED.load(Ordering::Relaxed) || pairing.left().is_zero() || pairing.paired().is_some()
}

struct PairScreen {
    pairing: Rc<Pairing>,
    link: std::sync::Arc<str>,
    place: std::sync::Arc<str>,
}

#[derive(Default)]
struct State {
    copied: bool,
}

#[derive(Clone, Debug)]
enum Msg {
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
        Update::command_only(look_again(ctx))
    }

    fn update(&mut self, Msg::Look: Msg, ctx: &mut Context<Self>) -> Update {
        if is_over(&self.pairing) {
            ctx.quit();
            return Update::none();
        }
        Update::render_with_command(look_again(ctx))
    }

    fn on_key(&mut self, key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => ctx.quit(),
            KeyCode::Char('c') if key.mods.ctrl => ctx.quit(),
            KeyCode::Char('c') => {
                ctx.state.copied = ctx.clipboard().copy(&self.link).is_ok();
            }
            _ => return KeyUpdate::unhandled(Update::none()),
        }
        KeyUpdate::handled(Update::full())
    }

    fn view(&self, ctx: &Context<Self>) -> Element {
        let viewport = ctx.viewport();
        let room = (viewport.w, viewport.h);
        let left = self.pairing.left().as_secs();
        let words = Words {
            place: self.place.clone(),
            left: format!("{}:{:02} left", left / 60, left % 60),
            copied: ctx.state.copied,
        };
        let code = |margin| {
            QrCode::new(self.link.clone())
                .ecc(QrEcc::Low)
                .quiet_zone(margin)
        };
        // The widest margin there is room for, first with the words above and below.
        let shown = MARGINS.into_iter().find_map(|margin| {
            let size = code(margin).size()?;
            Shape::of(size, room).map(|shape| (code(margin), shape))
        });
        let content: Element = match shown {
            Some((code, Shape::Stacked)) => VStack::new()
                .align(Align::Center)
                .children(words.around(Some(code.into())))
                .into(),
            Some((code, Shape::Beside)) => HStack::new()
                .align(Align::Center)
                .gap(GAP)
                .child(code)
                .child(
                    VStack::new()
                        .width(Length::Px(BESIDE))
                        .children(words.around(None)),
                )
                .into(),
            None => {
                let (width, height) = code(MARGINS[MARGINS.len() - 1]).size().unwrap_or_default();
                let warning = format!(
                    "The code needs {}x{height} cells, and there are {}x{}.\n\
                     Make the window larger or its text smaller.",
                    width + GAP + BESIDE,
                    room.0,
                    room.1
                );
                let warning = Text::new(warning).style(Style::new().fg(Color::Yellow));
                VStack::new()
                    .align(Align::Center)
                    .children(words.around(Some(warning.into())))
                    .into()
            }
        };
        Center::new().child(content).into()
    }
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
}

impl Shape {
    /// How a code of this size fits, if it does.
    fn of((width, height): (u16, u16), room: (u16, u16)) -> Option<Self> {
        if width <= room.0 && height + STACKED <= room.1 {
            Some(Self::Stacked)
        } else if width + GAP + BESIDE <= room.0 && height <= room.1 {
            Some(Self::Beside)
        } else {
            None
        }
    }
}

struct Words {
    place: std::sync::Arc<str>,
    left: String,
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
            Text::new(self.left.clone()).into(),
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
        // Three addresses and names of a usual length.
        let link = format!("rozi://pair?{}", "x".repeat(140));
        let size = |margin| {
            QrCode::new(link.clone())
                .ecc(QrEcc::Low)
                .quiet_zone(margin)
                .size()
                .unwrap()
        };
        assert_eq!(Shape::of(size(1), (80, 24)), Some(Shape::Beside));
        assert_eq!(Shape::of(size(4), (80, 40)), Some(Shape::Stacked));
        assert_eq!(Shape::of(size(1), (60, 24)), None);
    }
}
