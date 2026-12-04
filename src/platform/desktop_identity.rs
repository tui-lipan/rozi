//! Process identity used by the desktop window and shell shortcuts.

use std::io;

pub(crate) const APP_ID: &str = "dev.tui_lipan.rozi";

pub(crate) fn report_startup_error(error: &dyn std::fmt::Display) {
    let message = format!("rozi-desktop: {error}");
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

        // A GUI-subsystem process launched from Start commonly has no standard handles. Preserve
        // redirected and console diagnostics, and use a dialog only when stderr is unavailable.
        let stderr = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
        if stderr.is_null() || stderr == INVALID_HANDLE_VALUE {
            let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
            let title: Vec<u16> = "rozi".encode_utf16().chain([0]).collect();
            // SAFETY: both strings are NUL-terminated and remain alive for the call.
            unsafe {
                MessageBoxW(
                    std::ptr::null_mut(),
                    text.as_ptr(),
                    title.as_ptr(),
                    MB_OK | MB_ICONERROR,
                );
            }
            return;
        }
    }
    eprintln!("{message}");
}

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
