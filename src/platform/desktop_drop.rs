//! Desktop tear-offs on Hyprland. The Wayland window host cannot position
//! toplevels. Use Hyprland's local IPC for just the new window and leave
//! placement to the compositor if that service is unavailable.

use std::path::PathBuf;
use std::sync::OnceLock;

static HYPRLAND: OnceLock<PathBuf> = OnceLock::new();

pub(crate) fn init() {
    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR")
        && std::path::Path::new(&runtime).is_absolute()
        && let Ok(instance) = std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
        && !instance.is_empty()
        && instance
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        let _ = HYPRLAND.set(PathBuf::from(runtime).join("hypr").join(instance));
    }
}

/// Hyprland offers a drag back to its source at a synthetic center point,
/// then reports motion beyond that surface on an empty output. A real motion
/// inside the grid brings it back. The host clamps negative pixels to zero.
pub(crate) fn accepts_position(
    entering_source: bool,
    position: [i32; 2],
    extent: [u32; 2],
) -> bool {
    HYPRLAND.get().is_none() || inside_surface(entering_source, position, extent)
}

fn inside_surface(entering_source: bool, [x, y]: [i32; 2], [width, height]: [u32; 2]) -> bool {
    !entering_source && x > 0 && y > 0 && (x as u32) < width && (y as u32) < height
}

/// Only a drag-created window opts into floating placement. The initial title
/// identifies this one mapping even when several windows show the same session.
pub(crate) struct Placement {
    id: u64,
}

impl Placement {
    pub fn new() -> Option<Self> {
        HYPRLAND.get()?;
        Some(Self {
            id: getrandom::u64().ok()?,
        })
    }

    pub fn title(&self) -> String {
        format!("rozi-window-{}", self.id)
    }

    pub fn place(self, size: Option<[u32; 2]>) {
        #[cfg(target_os = "linux")]
        if let Some(dir) = HYPRLAND.get() {
            let _ = hyprland::place(dir, self.id, size);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = size;
    }
}

#[cfg(target_os = "linux")]
mod hyprland {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::time::{Duration, Instant};

    fn request(dir: &Path, command: &str) -> Option<String> {
        let mut socket = UnixStream::connect(dir.join(".socket.sock")).ok()?;
        let limit = Some(Duration::from_millis(250));
        socket.set_read_timeout(limit).ok()?;
        socket.set_write_timeout(limit).ok()?;
        socket.write_all(command.as_bytes()).ok()?;
        let mut reply = String::new();
        socket.take(256).read_to_string(&mut reply).ok()?;
        Some(reply)
    }

    pub(super) fn place(dir: &Path, id: u64, size: Option<[u32; 2]>) -> Option<()> {
        let cursor = request(dir, "/cursorpos")?;
        let (x, y) = cursor.trim().split_once(", ")?;
        let (x, y) = (x.parse::<i32>().ok()?, y.parse::<i32>().ok()?);
        // Subscribe before the first lookup so a map racing it cannot be missed.
        let events = UnixStream::connect(dir.join(".socket2.sock")).ok()?;
        let mut reader = BufReader::new((&events).take(64 * 1024));
        let end = Instant::now() + Duration::from_secs(1);
        let command = placement_command(id, x, y, size);
        loop {
            if request(dir, &command)?.trim() != "pending" {
                return Some(());
            }
            loop {
                let remaining = end.checked_duration_since(Instant::now())?;
                events.set_read_timeout(Some(remaining)).ok()?;
                let mut line = String::new();
                if reader.read_line(&mut line).ok()? == 0 {
                    return None;
                }
                if line.starts_with("openwindow>>") {
                    break;
                }
            }
        }
    }

    // Only numeric values enter the compositor command. Match this process and
    // this opening, never the active window or a title supplied by a pane.
    fn placement_command(id: u64, x: i32, y: i32, size: Option<[u32; 2]>) -> String {
        let [width, height] = size.unwrap_or_default();
        let pid = std::process::id();
        // Monitor mode, reserved edges and cursor position share logical
        // coordinates, including on scaled or rotated outputs.
        format!(
            r#"/repl local w = hl.get_window("initialtitle:^rozi-window-{id}$")
if not w or not w.mapped then return "pending" end
if w.pid ~= {pid} then return end
local m = hl.get_monitor_at({x}, {y})
if not m or not w.monitor then return end
local d = hl.dsp.window
if w.monitor.id ~= m.id then
    hl.dispatch(d.move({{window=w, monitor=m.id, follow=false}}))
end
if not w.floating then hl.dispatch(d.float({{window=w, action="enable"}})) end
local r = m.reserved
local left, top = m.x + r.left, m.y + r.top
local right = m.x + m.mode.width - r.right
local bottom = m.y + m.mode.height - r.bottom
local width = math.min(right - left, {width} > 0 and {width} or w.size.x)
local height = math.min(bottom - top, {height} > 0 and {height} or w.size.y)
if width ~= w.size.x or height ~= w.size.y then
    hl.dispatch(d.resize({{window=w, x=width, y=height}}))
end
local x = math.max(left, math.min({x}, right - width))
local y = math.max(top, math.min({y}, bottom - height))
hl.dispatch(d.move({{window=w, x=x, y=y}}))"#
        )
    }
}

#[cfg(test)]
mod tests {
    use super::inside_surface;

    #[test]
    fn a_drag_over_an_empty_output_does_not_land_back_on_its_source() {
        let size = [1040, 714];
        // The initial offer is at the center even though the drag just left.
        assert!(!inside_surface(true, [524, 359], size));
        assert!(!inside_surface(false, [1249, 269], size));
        assert!(!inside_surface(false, [0, 269], size));
        assert!(!inside_surface(false, [200, 714], size));
        assert!(!inside_surface(false, [200, 0], size));
        assert!(inside_surface(false, [524, 359], size));
    }
}
