//! Host clipboard conventions used for Rozi's default interaction policy.

/// Native macOS windows receive Command keys from AppKit. Terminal clients use the enclosing
/// terminal's paste shortcut.
pub(crate) const fn native_macos_shortcuts() -> bool {
    cfg!(target_os = "macos")
}

/// Linux desktops conventionally expose both a regular clipboard and a primary selection.
pub const fn has_primary_selection_convention() -> bool {
    cfg!(target_os = "linux")
}
