//! Lines of OpenSSH's `authorized_keys`.

use std::io;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::platform::ssh_server::LoginShell;
use sha2::{Digest, Sha256};

/// Permanent entries have a distinct comment. A name alone is never evidence of pairing.
const DEVICE: &str = " rozi-device-";

/// Starts the comment of a one-time key, before the pairing's id.
const MARK: &str = "rozi-pair-";
/// A phone's name is shown to a person, in one line.
const LONGEST_NAME: usize = 64;
const ID_DIGITS: usize = 16;

/// The line of a key that can only run `rozi --pair-accept`, with no terminal and no forwarding.
/// OpenSSH refuses the key altogether from the day after tomorrow, which is late enough for any
/// time zone sshd may have. The ticket is what ends it after minutes.
pub(super) fn one_time_line(
    id: &str,
    shell: LoginShell,
    executable: &Path,
    ticket: &Path,
    keys: &Path,
    public: &[u8; 32],
) -> io::Result<String> {
    let command = shell
        .command(executable, "--pair-accept", &[ticket, keys])
        .ok_or_else(|| {
            io::Error::other(format!(
                "{}, {} or {} has characters that an SSH key's command cannot hold",
                executable.display(),
                ticket.display(),
                keys.display()
            ))
        })?;
    let until = (chrono::Local::now() + chrono::Duration::days(2)).format("%Y%m%d");
    let mut blob = Vec::new();
    for part in [b"ssh-ed25519".as_slice(), public] {
        blob.extend_from_slice(&(part.len() as u32).to_be_bytes());
        blob.extend_from_slice(part);
    }
    Ok(format!(
        "restrict,command=\"{}\",expiry-time=\"{until}\" ssh-ed25519 {} {MARK}{id}",
        // The only escape there is inside an option's quotes.
        command.replace('"', "\\\""),
        STANDARD.encode(blob),
    ))
}

/// The lines of a file with their ends, so that those of others stay as they are in every byte.
pub(super) fn lines_of(file: &[u8]) -> Vec<Vec<u8>> {
    file.split_inclusive(|byte| *byte == b'\n')
        .map(Into::into)
        .collect()
}

/// Adds a line that ends as the others do.
pub(super) fn push(lines: &mut Vec<Vec<u8>>, line: &str) {
    let end = if lines.iter().any(|line| line.ends_with(b"\r\n")) {
        "\r\n"
    } else {
        "\n"
    };
    if let Some(last) = lines.last_mut().filter(|last| !last.ends_with(b"\n")) {
        last.extend_from_slice(end.as_bytes());
    }
    lines.push(format!("{line}{end}").into_bytes());
}

pub(super) fn has(lines: &[Vec<u8>], id: &str) -> bool {
    lines.iter().any(|line| pairing_of(line) == Some(id))
}

/// The ids of the pairings that have a line and their ticket in `directory`. Another account or
/// another state directory looks after its own.
pub(super) fn pairings_of(lines: &[Vec<u8>], directory: &Path) -> Vec<String> {
    // Without what a shell's quotes change.
    let bare = |text: &str| text.replace(['\\', '/', '"', '\''], "");
    let directory = bare(&directory.to_string_lossy());
    lines
        .iter()
        .filter_map(|line| {
            let id = pairing_of(line)?;
            let ticket = format!("{directory}{id}.json");
            bare(std::str::from_utf8(line).ok()?)
                .contains(&ticket)
                .then(|| id.to_owned())
        })
        .collect()
}

pub(super) fn remove(lines: &mut Vec<Vec<u8>>, id: &str) {
    lines.retain(|line| pairing_of(line) != Some(id));
}

fn pairing_of(line: &[u8]) -> Option<&str> {
    let line = std::str::from_utf8(line).ok()?.trim_end();
    let id = line
        .starts_with("restrict,command=")
        .then(|| line.rsplit_once(' '))??
        .1
        .strip_prefix(MARK)?;
    is_id(id).then_some(id)
}

pub(super) fn is_id(id: &str) -> bool {
    id.len() == ID_DIGITS && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// A public key without any options, and the phone's name for it.
pub(super) struct PhoneKey {
    /// Its type and the key itself.
    key: String,
    name: String,
}

impl PhoneKey {
    /// Nothing that is not plainly a key gets into the file: no option, and no second line.
    pub(super) fn parse(line: &str) -> Option<Self> {
        let line = line.trim_end_matches(['\r', '\n']);
        if line.contains(char::is_control) {
            return None;
        }
        let mut parts = line.splitn(3, ' ');
        let (kind, encoded) = (parts.next()?, parts.next()?);
        if !matches!(kind, "ssh-ed25519" | "ecdsa-sha2-nistp256") {
            return None;
        }
        // The key says its type once more.
        let blob = STANDARD.decode(encoded).ok()?;
        let (length, rest) = blob.split_first_chunk::<4>()?;
        rest.strip_prefix(kind.as_bytes())
            .filter(|key| u32::from_be_bytes(*length) as usize == kind.len() && key.len() > 32)?;
        let name: String = parts
            .next()
            .unwrap_or("")
            .trim()
            .chars()
            .take(LONGEST_NAME)
            .collect();
        Some(Self {
            key: format!("{kind} {encoded}"),
            name,
        })
    }

    pub(super) fn name(&self) -> &str {
        if self.name.is_empty() {
            "a phone"
        } else {
            &self.name
        }
    }

    /// Adds it, unless it is there already.
    pub(super) fn add(&self, lines: &mut Vec<Vec<u8>>, id: &str) {
        let known = lines.iter().any(|line| {
            line.strip_prefix(self.key.as_bytes())
                .is_some_and(|rest| rest.first().is_none_or(u8::is_ascii_whitespace))
        });
        if !known {
            push(lines, &format!("{}{DEVICE}{id} {}", self.key, self.name()));
        }
    }
}

/// Bind the identifier to the exact entry so a stale selection cannot remove a
/// replacement, even if a phone pairs again with the same key.
pub(super) fn device(line: &[u8]) -> Option<super::Device> {
    let line = std::str::from_utf8(line)
        .ok()?
        .trim_end_matches(['\r', '\n']);
    let (key, comment) = line.split_once(DEVICE)?;
    let (id, name) = comment.split_once(' ')?;
    if !is_id(id)
        || name.trim().is_empty()
        || name.chars().count() > LONGEST_NAME
        || name.contains(char::is_control)
        || PhoneKey::parse(key)?.key != key
    {
        return None;
    }
    let digest = Sha256::digest(line.as_bytes());
    Some(super::Device {
        id: digest[..8].iter().map(|b| format!("{b:02x}")).collect(),
        name: name.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGPKSUEcM0ZbAY7Wu/DzRt7yBnuqiFDl4gGjjgXjxWm0";

    #[test]
    fn only_a_plain_key_is_taken() {
        assert_eq!(
            PhoneKey::parse(&format!("{KEY} My phone\n"))
                .unwrap()
                .name(),
            "My phone"
        );
        assert_eq!(PhoneKey::parse(KEY).unwrap().name(), "a phone");
        for bad in [
            format!("command=\"rm -rf ~\" {KEY}"),
            format!("{KEY} phone\n{KEY} another"),
            format!("{KEY} phone\u{1b}[2J"),
            KEY.replace("ssh-ed25519 ", "ecdsa-sha2-nistp256 "),
            KEY.replace("ssh-ed25519 ", "ssh-rsa "),
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5".into(),
            "ssh-ed25519 !".into(),
            String::new(),
        ] {
            assert!(PhoneKey::parse(&bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn a_known_key_is_not_added_twice() {
        for old in [format!("{KEY} old name"), format!("{KEY}\r\n")] {
            let mut lines = lines_of(old.as_bytes());
            PhoneKey::parse(&format!("{KEY} new name"))
                .unwrap()
                .add(&mut lines, "0123456789abcdef");
            assert_eq!(lines.concat(), old.as_bytes());
        }
    }

    #[test]
    fn only_a_managed_entry_is_listed_and_a_repair_gets_a_new_id() {
        let old = format!("{KEY} rozi-device-0123456789abcdef Office phone");
        let new = old.replace("0123456789abcdef", "fedcba9876543210");
        let entry = device(old.as_bytes()).unwrap();
        assert_eq!(entry.name, "Office phone");
        assert_ne!(entry.id, device(new.as_bytes()).unwrap().id);
        assert_eq!(
            entry.id,
            device(format!("{old}\r\n").as_bytes()).unwrap().id
        );
        for unmanaged in [
            format!("{KEY} Office phone"),
            format!("# {old}"),
            format!("restrict {old}"),
            format!("{KEY} desk rozi-device-0123456789abcdef Office phone"),
            format!("{KEY} rozi-device-id Someone"),
        ] {
            assert!(device(unmanaged.as_bytes()).is_none());
        }
    }

    #[test]
    fn lines_of_others_keep_every_byte() {
        // A comment in an old encoding, an end from Windows, and no end at all.
        let old = [b"# Miko\xb3aj\r\n".as_slice(), KEY.as_bytes()].concat();
        let mut lines = lines_of(&old);
        push(&mut lines, "new");
        assert_eq!(lines.concat(), [&old, b"\r\nnew\r\n".as_slice()].concat());
    }

    #[test]
    fn each_state_directory_looks_after_its_own_pairings() {
        let id = "0123456789abcdef";
        for (shell, directory, other) in [
            (LoginShell::Posix, "/home/ada/state", "/home/bob/state"),
            (
                LoginShell::Cmd,
                r"C:\Users\Ada L\state",
                r"C:\Users\Bob\state",
            ),
            (LoginShell::PowerShell, r"C:\it's\state", r"C:\its\other"),
        ] {
            let ticket = format!("{directory}/{id}.json");
            let ticket = Path::new(&ticket);
            // A quote in a path is refused by the first.
            let line = one_time_line(
                id,
                shell,
                Path::new("/rozi"),
                ticket,
                Path::new("/k"),
                &[7; 32],
            );
            let lines = [line.unwrap().into_bytes()];
            assert_eq!(pairings_of(&lines, Path::new(directory)), [id]);
            assert!(pairings_of(&lines, Path::new(other)).is_empty());
            assert!(has(&lines, id) && !has(&lines, ""));
        }
    }

    #[test]
    fn a_path_is_one_word_or_refused() {
        let line = |path: &str| {
            let (path, ticket, keys) = (Path::new(path), Path::new("/t"), Path::new("/k"));
            one_time_line("ab", LoginShell::Posix, path, ticket, keys, &[7; 32])
        };
        let spaced = line("/opt/my \"own\" $HOME/rozi").unwrap();
        assert!(
            spaced.starts_with(
                "restrict,command=\"'/opt/my \\\"own\\\" $HOME/rozi' --pair-accept '/t' '/k'\",expiry-time=\""
            ),
            "{spaced}"
        );
        assert!(line("/opt/it's/rozi").is_err() && line("/opt/a\nb").is_err());
    }

    #[test]
    fn a_windows_path_keeps_its_backslashes() {
        let rozi = Path::new(r"C:\Program Files\Rozi\rozi.exe");
        let ticket = Path::new(r"C:\Users\ada\ab.json");
        let keys = Path::new(r"C:\Users\Ada L\keys");
        let line = one_time_line("ab", LoginShell::Cmd, rozi, ticket, keys, &[7; 32]).unwrap();
        // sshd puts the whole in quotes once more, and cmd.exe takes only those off.
        let command = r#"restrict,command="\"C:\Program Files\Rozi\rozi.exe\" --pair-accept C:\Users\ada\ab.json \"C:\Users\Ada L\keys\"","#;
        assert!(line.starts_with(command), "{line}");
    }
}
