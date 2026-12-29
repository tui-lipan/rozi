//! This machine's OpenSSH server, as far as letting a key in goes.
//!
//! Windows differs from every other system twice. An account in the Administrators group has its
//! keys in one protected file for all of them, unless `sshd_config` says otherwise. And commands
//! go to cmd.exe, or to another shell that the registry names.

use std::io;
use std::path::{Path, PathBuf};

/// What the server hands a command to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginShell {
    Posix,
    #[cfg_attr(not(windows), allow(dead_code))]
    Cmd,
    #[cfg_attr(not(windows), allow(dead_code))]
    PowerShell,
}

impl LoginShell {
    pub fn current() -> Self {
        #[cfg(windows)]
        {
            Self::of_windows(windows_impl::default_shell().as_deref())
        }
        #[cfg(not(windows))]
        {
            Self::Posix
        }
    }

    /// From the path of `DefaultShell` in the registry.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn of_windows(path: Option<&str>) -> Self {
        let name = path
            .and_then(|path| path.rsplit(['\\', '/']).next())
            .unwrap_or("cmd.exe")
            .to_ascii_lowercase();
        match name.trim_end_matches(".exe") {
            "powershell" | "pwsh" => Self::PowerShell,
            "cmd" => Self::Cmd,
            _ => Self::Posix,
        }
    }

    /// A command line that runs `program` with one `option` and its `values`. None for a path that
    /// this shell has no safe spelling for.
    pub fn command(self, program: &Path, option: &str, values: &[&Path]) -> Option<String> {
        let program = self.word(program)?;
        let values: Vec<_> = values
            .iter()
            .map(|value| self.word(value))
            .collect::<Option<_>>()?;
        // PowerShell takes a quoted first word for text, not for a program.
        let call = if self == Self::PowerShell { "& " } else { "" };
        Some(format!("{call}{program} {option} {}", values.join(" ")))
    }

    fn word(self, path: &Path) -> Option<String> {
        let path = path.to_str()?;
        if path.contains(char::is_control) {
            return None;
        }
        match self {
            // Single quotes mean the same to every shell in use, except for what is refused here.
            Self::Posix => {
                let path = if cfg!(windows) {
                    path.replace('\\', "/")
                } else {
                    path.to_owned()
                };
                (!path.contains(['\'', '\\'])).then(|| format!("'{path}'"))
            }
            // Variables are replaced inside quotes too.
            Self::Cmd => {
                let plain = |c: char| {
                    c.is_ascii_alphanumeric() || matches!(c, '\\' | ':' | '.' | '_' | '-')
                };
                if path.chars().all(plain) {
                    return Some(path.to_owned());
                }
                (!path.contains(['"', '%'])).then(|| format!("\"{path}\""))
            }
            // It ends such text at a typographic quote as well.
            Self::PowerShell => {
                let mut word = String::from("'");
                for c in path.chars() {
                    if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
                        word.push(c);
                    }
                    word.push(c);
                }
                word.push('\'');
                Some(word)
            }
        }
    }
}

/// The file with the keys that may sign in as this account.
pub fn keys_file() -> Option<PathBuf> {
    #[cfg(windows)]
    if let Some(shared) = windows_impl::administrators_file()
        && windows_impl::is_administrator()
        && windows_impl::administrators_share_keys()
    {
        return Some(shared);
    }
    let home = super::paths::home_directory()?;
    Some(PathBuf::from(home).join(".ssh").join("authorized_keys"))
}

/// Whether Windows asks an administrator before this process may change `file`.
pub fn needs_administrator(file: &Path) -> bool {
    is_administrators_file(file) && !super::process::running_elevated()
}

fn is_administrators_file(file: &Path) -> bool {
    #[cfg(windows)]
    {
        windows_impl::administrators_file().is_some_and(|shared| {
            shared.as_os_str().eq_ignore_ascii_case(file)
                || super::persist::same_file(&shared, file)
        })
    }
    #[cfg(not(windows))]
    {
        let _ = file;
        false
    }
}

/// What everyone who changes `file` locks, where accounts share it. Only administrators can.
pub fn shared_lock(file: &Path) -> io::Result<Option<std::fs::File>> {
    #[cfg(windows)]
    if is_administrators_file(file) {
        return windows_impl::administrators_lock().map(Some);
    }
    let _ = file;
    Ok(None)
}

/// Replaces a file of keys, creating it if there is none, so that the server accepts it.
pub fn replace_keys_file(file: &Path, contents: &[u8]) -> io::Result<()> {
    #[cfg(windows)]
    if is_administrators_file(file) {
        return super::persist::replace_file_created_by(
            file,
            contents,
            windows_impl::create_for_administrators,
        );
    }
    if let Some(parent) = file.parent().filter(|parent| !parent.exists()) {
        create_private_directory(parent)?;
    }
    super::persist::replace_file_keeping_access(file, contents)
}

/// As `ssh` makes `~/.ssh`. sshd ignores keys in a directory others can write to.
fn create_private_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    std::fs::create_dir(path)
}

/// The server's public keys as lines of `kind key comment`, where they can be read from its files.
pub fn public_host_keys() -> String {
    #[cfg(windows)]
    if let Some(directory) = windows_impl::directory() {
        return ["ed25519", "ecdsa", "rsa"]
            .iter()
            .filter_map(|kind| {
                std::fs::read_to_string(directory.join(format!("ssh_host_{kind}_key.pub"))).ok()
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    String::new()
}

/// Whether `sshd_config` sends administrators to the file they share, as the one that comes with
/// Windows does.
#[cfg(any(windows, test))]
fn config_shares_keys(config: &str) -> bool {
    config.lines().any(|line| {
        let line = line.trim().to_ascii_lowercase();
        line.starts_with("authorizedkeysfile") && line.contains("administrators_authorized_keys")
    })
}

#[cfg(windows)]
mod windows_impl {
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::io::FromRawHandle;
    use std::path::{Path, PathBuf};
    use std::ptr;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_SUCCESS, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, IsWellKnownSid, SECURITY_ATTRIBUTES, SID_AND_ATTRIBUTES, TOKEN_GROUPS,
        TOKEN_QUERY, TokenGroups, WinBuiltinAdministratorsSid,
    };
    use windows_sys::Win32::Storage::FileSystem::{CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL};
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramData, SHGetKnownFolderPath};

    /// The server insists that nobody else may write to it. Microsoft's instructions let nobody
    /// else read it either.
    const ADMINISTRATORS_ONLY: &str = "O:BAG:BAD:PAI(A;;FA;;;SY)(A;;FA;;;BA)";

    fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        text.as_ref().encode_wide().chain(Some(0)).collect()
    }

    /// Asked of the system, for a variable can name another folder.
    pub(super) fn directory() -> Option<PathBuf> {
        let mut raw = ptr::null_mut();
        // SAFETY: `raw` is a live out-pointer. The string is NUL-terminated on success, and freed
        // in either case, as the function asks for.
        unsafe {
            let result = SHGetKnownFolderPath(&FOLDERID_ProgramData, 0, ptr::null_mut(), &mut raw);
            let path = (result >= 0 && !raw.is_null()).then(|| {
                let length = (0..).take_while(|&at| *raw.add(at) != 0).count();
                std::ffi::OsString::from_wide(std::slice::from_raw_parts(raw, length))
            });
            CoTaskMemFree(raw.cast());
            Some(PathBuf::from(path?).join("ssh"))
        }
    }

    pub(super) fn administrators_file() -> Option<PathBuf> {
        Some(directory()?.join("administrators_authorized_keys"))
    }

    pub(super) fn administrators_lock() -> io::Result<File> {
        let directory = directory().ok_or(io::ErrorKind::NotFound)?;
        let path = directory.join("rozi-pair.lock");
        match create_for_administrators(&path) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
        crate::platform::persist::open_private_lock(&path)
    }

    pub(super) fn administrators_share_keys() -> bool {
        directory()
            .and_then(|directory| std::fs::read_to_string(directory.join("sshd_config")).ok())
            .is_none_or(|config| super::config_shares_keys(&config))
    }

    pub(super) fn default_shell() -> Option<String> {
        let (key, value) = (wide(r"SOFTWARE\OpenSSH"), wide("DefaultShell"));
        let mut text = [0_u16; 1024];
        let mut size = size_of_val(&text) as u32;
        // SAFETY: both names are NUL-terminated, and `size` is the size of `text` in bytes.
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                ptr::null_mut(),
                text.as_mut_ptr().cast(),
                &mut size,
            )
        };
        let length = text.iter().position(|&unit| unit == 0)?;
        (status == ERROR_SUCCESS && length > 0).then(|| String::from_utf16_lossy(&text[..length]))
    }

    /// Whether the account is in the Administrators group. A process that is not elevated has the
    /// group too, only not for use, and the server looks at the account.
    pub(super) fn is_administrator() -> bool {
        let mut token: HANDLE = ptr::null_mut();
        // SAFETY: the pseudo-handle needs no closing, and `token` is closed once. The buffer has
        // the size the first call asked for, is aligned for `TOKEN_GROUPS`, and outlives the SIDs.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return false;
            }
            let mut needed = 0;
            GetTokenInformation(token, TokenGroups, ptr::null_mut(), 0, &mut needed);
            let mut buffer = vec![0_u64; (needed as usize).div_ceil(8).max(1)];
            let read = GetTokenInformation(
                token,
                TokenGroups,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut needed,
            ) != 0;
            CloseHandle(token);
            if !read {
                return false;
            }
            let groups = buffer.as_ptr().cast::<TOKEN_GROUPS>();
            let first = (&raw const (*groups).Groups).cast::<SID_AND_ATTRIBUTES>();
            std::slice::from_raw_parts(first, (*groups).GroupCount as usize)
                .iter()
                .any(|group| IsWellKnownSid(group.Sid, WinBuiltinAdministratorsSid) != 0)
        }
    }

    /// A new file that only administrators and the system can open.
    pub(super) fn create_for_administrators(path: &Path) -> io::Result<File> {
        let (path, rights) = (wide(path), wide(ADMINISTRATORS_ONLY));
        let mut descriptor = ptr::null_mut();
        // SAFETY: both strings are NUL-terminated. The descriptor lives until after the file was
        // created and is freed once, and the new handle has no other owner.
        unsafe {
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                rights.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            let handle = CreateFileW(
                path.as_ptr(),
                GENERIC_WRITE,
                0,
                &attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            );
            let error = io::Error::last_os_error();
            LocalFree(descriptor.cast());
            if handle == INVALID_HANDLE_VALUE {
                return Err(error);
            }
            Ok(File::from_raw_handle(handle.cast()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_shell_gets_its_own_quotes() {
        let command = |shell: LoginShell, program: &str| {
            shell.command(Path::new(program), "--pair-accept", &[Path::new("t")])
        };
        let plain = r"C:\rozi\rozi.exe";
        let spaced = r"C:\Program Files\Rozi\rozi.exe";
        let cmd = |program| command(LoginShell::Cmd, program);
        assert_eq!(cmd(plain).unwrap(), format!("{plain} --pair-accept t"));
        assert_eq!(
            cmd(spaced).unwrap(),
            format!("\"{spaced}\" --pair-accept t")
        );
        assert_eq!(cmd(r"C:\100%\rozi.exe"), None);
        assert_eq!(
            command(LoginShell::PowerShell, r"C:\Ada's ’box’\rozi.exe").unwrap(),
            r"& 'C:\Ada''s ’’box’’\rozi.exe' --pair-accept 't'"
        );
        assert_eq!(
            command(LoginShell::Posix, "/opt/my rozi").unwrap(),
            "'/opt/my rozi' --pair-accept 't'"
        );
        for shell in [LoginShell::Posix, LoginShell::Cmd, LoginShell::PowerShell] {
            assert_eq!(command(shell, "/opt/a\nb"), None, "{shell:?}");
        }
    }

    #[test]
    fn the_registry_names_the_shell() {
        let shell = LoginShell::of_windows;
        assert_eq!(shell(None), LoginShell::Cmd);
        assert_eq!(shell(Some(r"C:\Windows\System32\CMD.EXE")), LoginShell::Cmd);
        let powershell = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";
        assert_eq!(shell(Some(powershell)), LoginShell::PowerShell);
        assert_eq!(
            shell(Some("C:/Program Files/PowerShell/7/pwsh.exe")),
            LoginShell::PowerShell
        );
        assert_eq!(
            shell(Some(r"C:\Program Files\Git\bin\bash.exe")),
            LoginShell::Posix
        );
    }

    #[test]
    fn administrators_share_keys_unless_the_config_was_changed() {
        let shipped = "AuthorizedKeysFile\t.ssh/authorized_keys\r\n\
            Match Group administrators\r\n\
            \x20      AuthorizedKeysFile __PROGRAMDATA__/ssh/administrators_authorized_keys\r\n";
        assert!(config_shares_keys(shipped));
        assert!(!config_shares_keys(
            &shipped.replace("       Auth", "#      Auth")
        ));
    }
}
