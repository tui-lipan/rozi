//! The host names a user's `~/.ssh/config` defines, so the Sessions picker can offer them.
//!
//! Only names are read. What a name means stays with OpenSSH, which resolves it when rozi
//! connects. Asking `ssh -G` instead would run the commands of every `Match exec` block just to
//! draw a list.

use std::path::{Path, PathBuf};

use super::RemoteTarget;

/// OpenSSH's own limit on nested `Include`s.
const MAX_DEPTH: usize = 16;
/// Far above any hand-written configuration, and low enough that a generated or mistaken include
/// cannot stall the reader.
const MAX_FILES: usize = 256;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_HOSTS: usize = 2000;

/// Every concrete host the configuration under `home` names, in file order. Missing and unreadable
/// files contribute nothing.
pub(crate) fn hosts(home: &Path) -> Vec<RemoteTarget> {
    let mut reader = Reader {
        home,
        files: 0,
        hosts: Vec::new(),
    };
    reader.read(&home.join(".ssh").join("config"), 0);
    reader.hosts
}

struct Reader<'a> {
    home: &'a Path,
    files: usize,
    hosts: Vec<RemoteTarget>,
}

impl Reader<'_> {
    fn read(&mut self, path: &Path, depth: usize) {
        if depth > MAX_DEPTH || self.files >= MAX_FILES {
            return;
        }
        // A pipe or device among the includes would block the read.
        if !std::fs::metadata(path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= MAX_FILE_BYTES)
        {
            return;
        }
        self.files += 1;
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        for line in String::from_utf8_lossy(&bytes).lines() {
            let mut words = words(line).into_iter();
            let Some(keyword) = words.next() else {
                continue;
            };
            if keyword.eq_ignore_ascii_case("host") {
                for name in words {
                    self.add(&name);
                }
            } else if keyword.eq_ignore_ascii_case("include") {
                for pattern in words {
                    for path in self.included(&pattern) {
                        self.read(&path, depth + 1);
                    }
                }
            }
        }
    }

    /// Keep names that stand for one host. Patterns (`*`, `?`, `!`) stand for many or for none.
    fn add(&mut self, name: &str) {
        if self.hosts.len() >= MAX_HOSTS || name.contains(['*', '?', '!']) {
            return;
        }
        // `Host dev@box` is skipped: rozi would split it into a login and a host, which that block
        // does not match. Read as an argument of `ssh`, so a host may be called `ssh` too.
        let typed = format!("ssh {name}");
        let Ok(target @ RemoteTarget::Alias(_)) = super::parse_typed_target(&typed) else {
            return;
        };
        if !self.hosts.contains(&target) {
            self.hosts.push(target);
        }
    }

    /// The files an `Include` names, sorted as OpenSSH reads them. A relative one is under
    /// `~/.ssh`, whichever file it is written in.
    fn included(&self, pattern: &str) -> Vec<PathBuf> {
        let path = match pattern.strip_prefix("~/") {
            Some(rest) => self.home.join(rest),
            None => self.home.join(".ssh").join(pattern),
        };
        let mut found = vec![PathBuf::new()];
        for component in path.components() {
            let name = component.as_os_str();
            let glob = name.to_str().filter(|name| name.contains(['*', '?']));
            found = found
                .into_iter()
                .flat_map(|base| match glob {
                    None => vec![base.join(name)],
                    Some(glob) => matching_entries(&base, glob),
                })
                .take(MAX_FILES)
                .collect();
        }
        found
    }
}

fn matching_entries(directory: &Path, pattern: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut names: Vec<_> = entries
        .flatten()
        .map(|entry| entry.file_name())
        .filter(|name| {
            let name = name.to_string_lossy();
            // As in a shell, a leading dot has to be asked for.
            (!name.starts_with('.') || pattern.starts_with('.'))
                && crate::config::wildcard_match(pattern, &name)
        })
        .collect();
    names.sort();
    names.into_iter().map(|name| directory.join(name)).collect()
}

/// Split one line into its keyword and arguments: `key value`, `key=value`, `"quoted words"`, and
/// a `#` that starts a comment only where a word could start.
fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut chars = line.trim().chars().peekable();
    loop {
        // One `=` may stand between the keyword and its first argument.
        let mut separator = words.len() == 1;
        while let Some(&ch) = chars.peek() {
            if ch.is_whitespace() || (separator && ch == '=') {
                separator &= ch != '=';
                chars.next();
            } else {
                break;
            }
        }
        match chars.peek() {
            None | Some('#') => return words,
            Some(_) => {}
        }
        let mut word = String::new();
        let mut quoted = false;
        while let Some(&ch) = chars.peek() {
            if ch == '"' {
                quoted = !quoted;
            } else if !quoted && (ch.is_whitespace() || (words.is_empty() && ch == '=')) {
                break;
            } else {
                word.push(ch);
            }
            chars.next();
        }
        // OpenSSH rejects a line with an open quote, so nothing on it can be trusted.
        if quoted {
            return Vec::new();
        }
        words.push(word);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(home: &Path) -> Vec<String> {
        hosts(home).iter().map(RemoteTarget::to_spec).collect()
    }

    #[test]
    fn concrete_hosts_are_listed_across_includes_and_patterns_are_not() {
        let home = tempfile::tempdir().unwrap();
        let ssh = home.path().join(".ssh");
        std::fs::create_dir_all(ssh.join("conf.d")).unwrap();
        std::fs::create_dir_all(home.path().join("work")).unwrap();
        std::fs::write(
            ssh.join("config"),
            "# Host commented\n\
             Include conf.d/*.conf missing ~/work/hosts\n\
             Host workbox build?? !blocked *.internal\n\
             \tHostName 192.0.2.7 # Host not-a-host\n\
             HOST=\"quoted\" workbox ssh\n\
             Host -oProxyCommand=evil dev@login $(id)\n\
             Match host other exec \"touch ran\"\n\
             Host \"open\n",
        )
        .unwrap();
        // Read once per depth however it includes itself.
        std::fs::write(
            ssh.join("conf.d/b.conf"),
            "Host second\nInclude conf.d/b.conf\n",
        )
        .unwrap();
        std::fs::write(ssh.join("conf.d/a.conf"), "host first\n").unwrap();
        std::fs::write(ssh.join("conf.d/.hidden.conf"), "Host hidden\n").unwrap();
        std::fs::write(home.path().join("work/hosts"), "Host from-home\n").unwrap();

        assert_eq!(
            names(home.path()),
            ["first", "second", "from-home", "workbox", "quoted", "ssh"]
        );
    }

    #[test]
    fn a_home_without_ssh_configuration_has_no_hosts() {
        let home = tempfile::tempdir().unwrap();
        assert!(names(home.path()).is_empty());
    }

    /// Reading an include that is a pipe would wait for a writer that never comes.
    #[cfg(unix)]
    #[test]
    fn an_include_that_is_not_a_file_is_passed_over() {
        let home = tempfile::tempdir().unwrap();
        let ssh = home.path().join(".ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        let status = std::process::Command::new("mkfifo")
            .arg(ssh.join("pipe"))
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::write(
            ssh.join("config"),
            "Include pipe\nInclude conf\nHost after\n",
        )
        .unwrap();
        std::fs::create_dir_all(ssh.join("conf")).unwrap();
        assert_eq!(names(home.path()), ["after"]);
    }
}
