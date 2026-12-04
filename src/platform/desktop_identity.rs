//! Process identity used by the desktop window and shell shortcuts.

use std::io;

pub(crate) const APP_ID: &str = "dev.tui_lipan.rozi";

pub(crate) fn attach_cli_console() {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::System::Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE,
        };

        // SAFETY: these calls accept constant selectors and require no caller-owned memory.
        // Preserve stdout already supplied by a caller that redirects or captures it.
        unsafe {
            if GetStdHandle(STD_OUTPUT_HANDLE).is_null() {
                AttachConsole(ATTACH_PARENT_PROCESS);
            }
        }
    }
}

pub(crate) fn set() -> io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;

        let id: Vec<u16> = APP_ID.encode_utf16().chain([0]).collect();
        // SAFETY: id is a NUL-terminated UTF-16 string alive for the call.
        let result = unsafe { SetCurrentProcessExplicitAppUserModelID(id.as_ptr()) };
        if result < 0 {
            return Err(io::Error::other(format!(
                "could not set the desktop AppUserModelID (HRESULT {result:#010x})"
            )));
        }
    }
    Ok(())
}
