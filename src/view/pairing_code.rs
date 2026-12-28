//! The code of a pairing, for the terminal of `rozi pair` and for the dialog.

use std::time::Duration;

use tui_lipan::prelude::*;
use tui_lipan::{QrCode, QrEcc};

/// Dark enough for the code to stay readable while it turns.
pub(crate) const PAIRED: Color = Color::Rgb(0x2e, 0xa0, 0x43);
/// How long the code takes to turn green.
pub(crate) const TURNS: Duration = Duration::from_millis(350);
/// The time left is worth a look from here on.
pub(crate) const SOON: Duration = Duration::from_secs(30);

/// The standard asks for four, but phones read a code with less as well, and it looks better.
const MARGINS: [u16; 2] = [2, 1];
/// Rows of words above and below the code, with an empty one next to it on each side.
const STACKED: u16 = 7;
/// Columns for the words beside the code, and the gap before them.
pub(crate) const BESIDE: u16 = 30;
pub(crate) const GAP: u16 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    Stacked,
    Beside,
    /// Without any words.
    Alone,
}

impl Shape {
    fn fits(self, (width, height): (u16, u16), room: (u16, u16)) -> bool {
        let (width, height) = match self {
            Self::Stacked => (width, height + STACKED),
            Self::Beside => (width + GAP + BESIDE, height),
            Self::Alone => (width, height),
        };
        width <= room.0 && height <= room.1
    }
}

/// The code of `link`, `green` parts of the way to [`PAIRED`].
pub(crate) fn code(link: &str, margin: u16, green: f32) -> QrCode {
    QrCode::new(link.to_string())
        .ecc(QrEcc::Low)
        .quiet_zone(margin)
        .dark(Color::Rgb(0, 0, 0).blend_toward(PAIRED, green))
        // A theme may give the terminal another white.
        .light(Color::Rgb(255, 255, 255))
}

/// The cells that the code of `link` takes at least.
pub(crate) fn smallest(link: &str) -> (u16, u16) {
    let margin = MARGINS[MARGINS.len() - 1];
    code(link, margin, 0.0).size().unwrap_or_default()
}

/// The margin of the code, and where the words go: in the first of `shapes` there is room for.
/// Words matter more than a wide margin, and the code more than words.
pub(crate) fn fitting(link: &str, room: (u16, u16), shapes: &[Shape]) -> Option<(u16, Shape)> {
    MARGINS.into_iter().find_map(|margin| {
        let size = code(link, margin, 0.0).size()?;
        let shape = shapes.iter().find(|shape| shape.fits(size, room))?;
        Some((margin, *shape))
    })
}

pub(crate) fn time_left(left: Duration) -> String {
    format!("{}:{:02} left", left.as_secs() / 60, left.as_secs() % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_common_code_fits_a_small_terminal() {
        // Two addresses, and a user and a name of a usual length.
        let link = format!("ROZI://PAIR/{}", "A7".repeat(50));
        let shape = |room| {
            fitting(&link, room, &[Shape::Stacked, Shape::Beside])
                .or_else(|| fitting(&link, room, &[Shape::Alone]))
        };
        assert_eq!(shape((80, 24)), Some((2, Shape::Beside)));
        assert_eq!(shape((80, 40)), Some((2, Shape::Stacked)));
        assert_eq!(shape((40, 20)), Some((2, Shape::Alone)));
        assert_eq!(shape((35, 18)), Some((1, Shape::Alone)));
        assert_eq!(shape((34, 18)), None);
    }
}
