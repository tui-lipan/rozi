//! Lines of OpenSSH's `authorized_keys`.

use std::io;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::platform::ssh_server::LoginShell;

/// Starts the comment of a one-time key, before the pairing's id.
const MARK: &str = "rozi-pair-";
/// A phone's name is shown to a person, in one line.
const LONGEST_NAME: usize = 64;

/// The line of a key that can only run `rozi --pair-accept`, with no terminal and no forwarding.
/// OpenSSH refuses the key altogether from the day after tomorrow, which is late enough for any
/// time zone sshd may have. The ticket is what ends it after minutes.
pub(super) fn one_time_line(
    id: &str,
    shell: LoginShell,
    executable: &Path,
    ticket: &Path,
    public: &[u8; 32],
) -> io::Result<String> {
    let command = shell
        .command(executable, "--pair-accept", ticket)
        .ok_or_else(|| {
            io::Error::other(format!(
                "{} or {} has characters that an SSH key's command cannot hold",
                executable.display(),
                ticket.display()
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

/// The ids of the pairings that have a line.
pub(super) fn pairings(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter_map(|line| pairing_of(line))
        .map(Into::into)
        .collect()
}

pub(super) fn remove(lines: &mut Vec<String>, id: &str) {
    lines.retain(|line| pairing_of(line) != Some(id));
}

fn pairing_of(line: &str) -> Option<&str> {
    let id = line
        .starts_with("restrict,command=")
        .then(|| line.rsplit_once(' '))??
        .1
        .strip_prefix(MARK)?;
    id.bytes()
        .all(|byte| byte.is_ascii_hexdigit())
        .then_some(id)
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
    pub(super) fn add(&self, lines: &mut Vec<String>) {
        let known = lines.iter().any(|line| {
            line.strip_prefix(&self.key)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
        });
        if !known {
            lines.push(format!("{} {}", self.key, self.name).trim_end().to_string());
        }
    }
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
        let mut lines = vec![format!("{KEY} old name")];
        PhoneKey::parse(&format!("{KEY} new name"))
            .unwrap()
            .add(&mut lines);
        assert_eq!(lines, [format!("{KEY} old name")]);
    }

    #[test]
    fn a_path_is_one_word_or_refused() {
        let line = |path: &str| {
            let (path, ticket) = (Path::new(path), Path::new("/t"));
            one_time_line("ab", LoginShell::Posix, path, ticket, &[7; 32])
        };
        let spaced = line("/opt/my \"own\" $HOME/rozi").unwrap();
        assert!(
            spaced.starts_with(
                "restrict,command=\"'/opt/my \\\"own\\\" $HOME/rozi' --pair-accept '/t'\",expiry-time=\""
            ),
            "{spaced}"
        );
        assert_eq!(pairings(&[spaced, KEY.into()]), ["ab"]);
        assert!(line("/opt/it's/rozi").is_err() && line("/opt/a\nb").is_err());
    }

    #[test]
    fn a_windows_path_keeps_its_backslashes() {
        let rozi = Path::new(r"C:\Program Files\Rozi\rozi.exe");
        let ticket = Path::new(r"C:\Users\ada\ab.json");
        let line = one_time_line("ab", LoginShell::Cmd, rozi, ticket, &[7; 32]).unwrap();
        let command = r#"restrict,command="\"C:\Program Files\Rozi\rozi.exe\" --pair-accept C:\Users\ada\ab.json","#;
        assert!(line.starts_with(command), "{line}");
    }
}
