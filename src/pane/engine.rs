//! The emulator engine behind this process's terminal screens.
//!
//! `[session] terminal_engine` picks it. The session server and each UI client resolve it
//! from their own config once, before they build a screen, and keep it for the life of the
//! process, so one process never mixes engines and a config reload does not switch it. The two
//! processes need not agree: what crosses between them - live output, attach replays, resurrection
//! seeds, an upgrade handoff - is VT bytes, which all three engines parse.

use std::sync::OnceLock;

use tui_lipan::{TerminalEngineKind, TerminalScreen};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalEngine {
    Alacritty,
    /// libghostty-vt, available with the `ghostty-engine` feature.
    Ghostty,
    /// tui-lipan's Rust terminal engine.
    #[default]
    Native,
}

impl TerminalEngine {
    /// The engines this build can run, in `--version` order.
    pub(crate) const COMPILED: &'static [Self] = &[
        #[cfg(feature = "alacritty-engine")]
        Self::Alacritty,
        #[cfg(feature = "ghostty-engine")]
        Self::Ghostty,
        Self::Native,
    ];

    /// The config value naming this engine.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Alacritty => "alacritty",
            Self::Ghostty => "ghostty",
            Self::Native => "native",
        }
    }

    /// Whether this engine supports native binary history snapshots (`TLNH`).
    pub(crate) const fn supports_native_history_snapshot(self) -> bool {
        cfg!(feature = "native-engine") && matches!(self, Self::Native)
    }
}

static ACTIVE: OnceLock<TerminalEngine> = OnceLock::new();

/// Fix this process's engine from its config. Call before the first screen is built; the first
/// call wins. Unit tests ignore it and run on [`default_engine`], so one test's config cannot
/// switch the engine under the rest of the binary.
pub(crate) fn install(engine: TerminalEngine) {
    if cfg!(not(test)) {
        let _ = ACTIVE.set(engine);
    }
}

/// The engine this process's screens run on.
pub(crate) fn active() -> TerminalEngine {
    *ACTIVE.get_or_init(default_engine)
}

/// Unit tests can select a compiled engine without affecting production startup.
fn default_engine() -> TerminalEngine {
    #[cfg(test)]
    if let Some(name) = std::env::var_os("ROZI_TEST_TERMINAL_ENGINE")
        && let Some(&engine) = TerminalEngine::COMPILED.iter().find(|e| name == e.name())
    {
        return engine;
    }
    TerminalEngine::default()
}

/// A bare screen on this process's engine. Panes use [`super::new_terminal_screen`]; this is for
/// tests and tools that need a screen without pane setup.
pub(crate) fn screen(rows: u16, cols: u16, scrollback: usize) -> TerminalScreen {
    let kind = match active() {
        #[cfg(feature = "alacritty-engine")]
        TerminalEngine::Alacritty => TerminalEngineKind::Alacritty,
        #[cfg(feature = "ghostty-engine")]
        TerminalEngine::Ghostty => TerminalEngineKind::Ghostty,
        _ => TerminalEngineKind::Native,
    };
    TerminalScreen::with_engine(kind, rows, cols, scrollback)
}
