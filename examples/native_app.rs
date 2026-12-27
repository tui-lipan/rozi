//! A session timer. Run directly in any terminal or use rozi-desktop --native-app.

use std::time::{Duration, Instant};

use tui_lipan::prelude::*;

#[path = "native_app/client.rs"]
mod client;
#[path = "../src/ops/native_app/wire.rs"]
mod wire;

struct Timer;

struct State {
    start: Instant,
    checkpoints: Vec<Duration>,
}

enum Message {
    Tick,
    Checkpoint,
}

fn elapsed(time: Duration) -> String {
    let seconds = time.as_secs();
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

impl Component for Timer {
    type Properties = ();
    type State = State;
    type Message = Message;

    fn create_state(&self, _: &()) -> State {
        State {
            start: Instant::now(),
            checkpoints: Vec::new(),
        }
    }

    fn init(&mut self, ctx: &mut Context<Self>) -> Update {
        self.update(Message::Tick, ctx)
    }

    fn update(&mut self, message: Message, ctx: &mut Context<Self>) -> Update {
        match message {
            Message::Tick => Update::render_with_command(
                ctx.link()
                    .command_after(Duration::from_secs(1), |link| link.send(Message::Tick)),
            ),
            Message::Checkpoint => {
                let time = ctx.state.start.elapsed();
                ctx.state.checkpoints.push(time);
                Update::full()
            }
        }
    }

    fn on_key(&mut self, key: KeyEvent, ctx: &mut Context<Self>) -> KeyUpdate {
        if key.is(KeyCode::Char('q')) {
            ctx.quit();
            KeyUpdate::handled(Update::none())
        } else if key.is(KeyCode::Char('n')) {
            KeyUpdate::handled(self.update(Message::Checkpoint, ctx))
        } else {
            KeyUpdate::unhandled(Update::none())
        }
    }

    fn view(&self, ctx: &Context<Self>) -> Element {
        let accent = Style::new().fg(ctx.theme().border_active).bold();
        let mut list = ScrollView::new()
            .scrollbar(true)
            .smooth_wheel_scroll(true)
            .height(Length::Flex(1));
        for (index, time) in ctx.state.checkpoints.iter().enumerate().rev() {
            list = list.child(Text::new(format!(
                "  Checkpoint {:<4}  {}",
                index + 1,
                elapsed(*time)
            )));
        }
        VStack::new()
            .child(
                Image::from_bytes(include_bytes!("../assets/logo.png").as_slice())
                    .alt("Rozi")
                    .width(Length::Percent(100))
                    .height(Length::Px(5)),
            )
            .child(
                Text::new(format!(
                    "  Session timer   {}",
                    elapsed(ctx.state.start.elapsed())
                ))
                .style(accent),
            )
            .child(
                Button::new("Add checkpoint  [n]")
                    .on_click(ctx.link().callback(|_| Message::Checkpoint)),
            )
            .child(list)
            .child(Text::new("  Scroll history · q quit"))
            .into()
    }
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    client::run(App::new(), Timer, ())
}
