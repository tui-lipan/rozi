//! Private v1 protocol shared by the desktop and the copyable app helper.
//! Each message is one bounded JSON line. Only the child writes screens.

use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, Read, Write};
use tui_lipan::prelude::Color;

pub const ARG: &str = "--rozi-native-v1";
pub const CELL_W: u32 = 10;
pub const CELL_H: u32 = 20;
pub const MAX_PIXELS: usize = 512 * 1024;
const MAX_LINE: u64 = 4 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
pub enum Input {
    Resize(u16, u16),
    Focus(bool),
    Key {
        binding: String,
        character: Option<char>,
    },
    Move(u16, u16),
    Button {
        down: bool,
        x: u16,
        y: u16,
    },
    Scroll {
        x: u16,
        y: u16,
        dx: f32,
        dy: f32,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Screen {
    pub columns: u16,
    pub rows: u16,
    pub runs: Vec<Run>,
    pub pictures: Vec<Picture>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Run {
    pub x: u16,
    pub y: u16,
    pub ink: Ink,
    pub text: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ink {
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub reverse: bool,
    pub strike: bool,
}

/// Cell-aligned destination and raw RGBA at the agreed cell size, encoded in base64.
/// A child can never ask the desktop to read a file or decode arbitrary image formats.
#[derive(Debug, Serialize, Deserialize)]
pub struct Picture {
    pub x: u16,
    pub y: u16,
    pub columns: u16,
    pub rows: u16,
    pub rgba: String,
}

pub fn read<T: for<'a> Deserialize<'a>>(reader: &mut impl BufRead) -> io::Result<Option<T>> {
    let mut line = Vec::new();
    if reader.take(MAX_LINE + 1).read_until(b'\n', &mut line)? == 0 {
        return Ok(None);
    }
    if line.len() as u64 > MAX_LINE || line.last() != Some(&b'\n') {
        return Err(io::Error::other("oversized or truncated app message"));
    }
    Ok(Some(serde_json::from_slice(&line)?))
}

pub fn write(writer: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, value)?;
    writer.write_all(b"\n")?;
    writer.flush()
}
