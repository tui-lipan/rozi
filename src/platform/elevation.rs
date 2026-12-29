//! Running this binary as an administrator, once the person agreed in Windows' own prompt.

use std::io;

/// A copy of this binary that runs as an administrator.
pub struct Elevated {
    #[cfg(windows)]
    process: std::os::windows::io::OwnedHandle,
}

impl Elevated {
    /// Waits for the person's answer. No argument may contain a double quote.
    #[cfg(windows)]
    pub fn start(arguments: &[&str]) -> io::Result<Self> {
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::Foundation::ERROR_CANCELLED;
        use windows_sys::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
        };
        use windows_sys::Win32::UI::Shell::{
            SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, SW_HIDE, SetForegroundWindow,
        };

        if arguments.iter().any(|argument| argument.contains('"')) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let wide =
            |text: &std::ffi::OsStr| -> Vec<u16> { text.encode_wide().chain(Some(0)).collect() };
        let program = wide(crate::platform::paths::rozi_of_this_release()?.as_os_str());
        let arguments = arguments.iter().map(|argument| format!("\"{argument}\""));
        let arguments = wide(arguments.collect::<Vec<_>>().join(" ").as_ref());
        let verb = wide("runas".as_ref());
        // SAFETY: every string is NUL-terminated and outlives the call, `info` has the size it
        // says, COM is let go of only if it was taken, and the process handle has no other owner.
        unsafe {
            let com = CoInitializeEx(
                std::ptr::null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            );
            let mut info = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
                // Without a window in front the prompt can end up as a button in the taskbar.
                hwnd: GetForegroundWindow(),
                lpVerb: verb.as_ptr(),
                lpFile: program.as_ptr(),
                lpParameters: arguments.as_ptr(),
                nShow: SW_HIDE,
                ..std::mem::zeroed()
            };
            let started = ShellExecuteExW(&mut info) != 0;
            let error = io::Error::last_os_error();
            // The prompt leaves no window in front, so keys would go nowhere.
            if GetForegroundWindow().is_null() && !info.hwnd.is_null() {
                SetForegroundWindow(info.hwnd);
            }
            if com >= 0 {
                CoUninitialize();
            }
            if !started || info.hProcess.is_null() {
                return Err(if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
                    io::Error::other("the prompt of Windows was not accepted")
                } else {
                    error
                });
            }
            Ok(Self {
                process: std::os::windows::io::OwnedHandle::from_raw_handle(info.hProcess.cast()),
            })
        }
    }

    #[cfg(not(windows))]
    pub fn start(_arguments: &[&str]) -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub fn has_ended(&self) -> bool {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
            use windows_sys::Win32::System::Threading::WaitForSingleObject;
            // SAFETY: the handle is open for as long as `self` lives.
            unsafe { WaitForSingleObject(self.process.as_raw_handle().cast(), 0) == WAIT_OBJECT_0 }
        }
        #[cfg(not(windows))]
        {
            true
        }
    }
}
