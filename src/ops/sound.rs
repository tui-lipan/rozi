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
    let file = sounds.file_for(cue).map(std::path::PathBuf::as_path);
    let player = sounds.player.as_deref();
    if cue == Cue::Bell && file.is_none() && player.is_none() {
        match ctx.host().for_pane().ring_bell() {
            Ok(()) => return true,
            Err(tui_lipan::host::ServiceError::Unsupported) => {}
            Err(_) => return false,
        }
    }
    crate::platform::sound::play(cue, file, player);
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
