//! Process identity used by the desktop window and shell shortcuts.

use std::io;

pub(crate) const APP_ID: &str = "dev.tui_lipan.rozi";

/// Whether this process runs from a macOS app bundle, whose own icon the Dock should show: macOS
/// draws a bundle's icon in every icon appearance, and an image set at launch would replace it.
pub(crate) fn bundle_supplies_icon() -> bool {
    #[cfg(target_os = "macos")]
    {
        std::env::current_exe().is_ok_and(|exe| in_app_bundle(&exe))
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Return the enclosing `<name>.app` bundle directory when `exe` is its `Contents/MacOS/<exe>`.
pub(crate) fn app_bundle_root(exe: &std::path::Path) -> Option<std::path::PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    if macos.file_name() == Some("MacOS".as_ref())
        && contents.file_name() == Some("Contents".as_ref())
        && app.extension().is_some_and(|extension| extension == "app")
    {
        Some(app.to_path_buf())
    } else {
        None
    }
}

/// Whether `exe` is a bundle's executable: `<name>.app/Contents/MacOS/<exe>`.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn in_app_bundle(exe: &std::path::Path) -> bool {
    app_bundle_root(exe).is_some()
}

/// Whether `exe` is the `rozi-desktop` binary inside a macOS `.app` bundle.
pub(crate) fn is_desktop_app_bundle(exe: &std::path::Path) -> bool {
    app_bundle_root(exe).is_some()
        && exe
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == "rozi-desktop" || name == "rozi-desktop (deleted)")
}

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

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn only_a_bundles_own_executable_runs_from_the_bundle() {
        assert!(super::in_app_bundle(Path::new(
            "/Applications/Rozi.app/Contents/MacOS/rozi-desktop"
        )));
        assert!(!super::in_app_bundle(Path::new(
            "/Users/me/rozi/desktop/target/release/rozi-desktop"
        )));
        assert!(!super::in_app_bundle(Path::new(
            "/Applications/Rozi.app/Contents/Resources/rozi-desktop"
        )));
    }
}
