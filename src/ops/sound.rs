use crate::AppRoot;
use crate::platform::sound::Cue;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tui_lipan::Context;

/// Whether an enabled, unthrottled sound was dispatched to the platform.
pub(crate) fn cue(ctx: &mut Context<AppRoot>, cue: Cue) -> bool {
    let sounds = &ctx.state.config.sounds;
    if ctx.state.do_not_disturb
        || !sounds.enabled
        || !sounds.enabled_for(cue)
        || !should_play(
            &mut ctx.state.sound_cues,
            cue,
            Instant::now(),
            sounds.throttle_ms,
        )
    {
        return false;
    }
    crate::platform::sound::play(
        cue,
        sounds.file_for(cue).map(std::path::PathBuf::as_path),
        sounds.player.as_deref(),
    );
    true
}

/// Interactive tutorial completion chime: plays out of the box even while unattended background
/// alert sounds (`[sounds].enabled`) remain at their default `false`, while still honoring Do Not
/// Disturb, per-cue opt-outs (`[sounds].done`), and an explicit mute toggled in Quick setup.
pub(crate) fn tutorial_cue(ctx: &mut Context<AppRoot>, cue: Cue) -> bool {
    let sounds = &ctx.state.config.sounds;
    let muted_in_setup = ctx
        .state
        .tutorial
        .as_ref()
        .is_some_and(|tutorial| tutorial.sounds_muted_in_setup);
    if ctx.state.do_not_disturb || muted_in_setup || !sounds.enabled_for(cue) {
        return false;
    }
    crate::platform::sound::play(
        cue,
        sounds.file_for(cue).map(std::path::PathBuf::as_path),
        sounds.player.as_deref(),
    );
    true
}

pub(crate) fn should_play(
    map: &mut HashMap<Cue, Instant>,
    cue: Cue,
    now: Instant,
    throttle_ms: u64,
) -> bool {
    if map
        .get(&cue)
        .is_some_and(|last| now.duration_since(*last) < Duration::from_millis(throttle_ms))
    {
        return false;
    }
    map.insert(cue, now);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn throttle_is_per_cue() {
        let mut cues = HashMap::new();
        let now = Instant::now();
        assert!(should_play(&mut cues, Cue::Bell, now, 2000));
        assert!(!should_play(&mut cues, Cue::Bell, now, 2000));
        assert!(should_play(&mut cues, Cue::Done, now, 2000));
    }
}
