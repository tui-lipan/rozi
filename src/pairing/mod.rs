//! Lets a phone sign in over SSH without anyone copying a key.
//!
//! `rozi pair` makes a throwaway key and lets it do one thing in `authorized_keys`: run the hidden
//! [`accept`], which reads the phone's own public key and puts it in its place. The throwaway key
//! and the fingerprint of the host's key travel to the phone in a QR code, so nothing here listens
//! on a port and the phone knows it reached the right machine.
//!
//! A pairing is open for exactly as long as `rozi pair` runs, which holds a lock on its ticket.
//! The kernel lets go of that lock however the process ends, so a line it could not remove is
//! worth nothing, and the next pairing removes it.
//!
//! On Windows only an administrator may change the file with the keys of administrators. There,
//! `rozi pair` starts a second rozi as one, after Windows asked the person: [`hold`] keeps the
//! line in the file for as long as the pairing is open.

mod authorized_keys;
mod link;
mod offer;
mod relay;

use std::fs::{self, File, TryLockError};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::platform::elevation::Elevated;
use crate::platform::persist;
use crate::platform::ssh_server::{self, LoginShell};
pub(crate) use offer::Offer;
pub(crate) use relay::{Relay, Said};

/// How long a code can be used.
pub(crate) const LIFETIME: Duration = Duration::from_secs(5 * 60);
/// More than any public key and its comment.
const LONGEST_KEY: u64 = 4096;
/// Bytes that nobody can guess, and few enough to keep the code small.
const SECRET: usize = 16;
/// How long the administrator's rozi may take to add the line, once it was allowed.
const HOLD_STARTS: Duration = Duration::from_secs(20);
const LOOK: Duration = Duration::from_millis(100);

/// What `accept` and the waiting `rozi pair` tell each other.
#[derive(Serialize, Deserialize)]
struct Ticket {
    authorized_keys: PathBuf,
    /// Unix seconds.
    until: u64,
    /// The name of the phone that was let in.
    paired: Option<String>,
    /// How the [`hold`] of this pairing went, where there is one.
    #[serde(default)]
    held: Option<Result<(), String>>,
}

/// A pairing that a phone can answer. Dropping it closes it and takes its key back.
pub(crate) struct Pairing {
    id: String,
    directory: PathBuf,
    ticket: PathBuf,
    authorized_keys: PathBuf,
    until: SystemTime,
    secret: [u8; SECRET],
    /// Held for as long as the pairing is open.
    _open: File,
}

impl Pairing {
    pub(crate) fn open(directory: PathBuf, authorized_keys: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&directory)?;
        let (mut id, mut secret) = ([0; 8], [0; SECRET]);
        for bytes in [&mut id[..], &mut secret[..]] {
            getrandom::fill(bytes).map_err(|error| io::Error::other(error.to_string()))?;
        }
        let id: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
        let ticket = directory.join(format!("{id}.json"));
        let open = persist::open_private_lock(&lock_of(&ticket))?;
        open.lock()?;
        let until = SystemTime::now() + LIFETIME;
        let pairing = Self {
            id,
            directory,
            ticket,
            authorized_keys,
            until,
            secret,
            _open: open,
        };
        pairing.write()?;
        Ok(pairing)
    }

    fn write(&self) -> io::Result<()> {
        write_ticket(
            &self.ticket,
            &Ticket {
                authorized_keys: self.authorized_keys.clone(),
                until: unix(self.until),
                paired: None,
                held: None,
            },
        )?;
        let public = ed25519_dalek::SigningKey::from_bytes(&Sha256::digest(self.secret).into())
            .verifying_key()
            .to_bytes();
        if ssh_server::needs_administrator(&self.authorized_keys) {
            return self.have_it_held(&public);
        }
        add_line(&self.ticket, &self.id, &public, &self.authorized_keys)
    }

    fn have_it_held(&self, public: &[u8; 32]) -> io::Result<()> {
        // What an administrator creates belongs to all of them, so this account does it first.
        drop(turn(&self.directory)?);
        let ticket = self.ticket.to_str().ok_or(io::ErrorKind::InvalidFilename)?;
        let public: String = public.iter().map(|byte| format!("{byte:02x}")).collect();
        let holder = Elevated::start(&["--pair-hold", ticket, &public])?;
        let given_up = Instant::now() + HOLD_STARTS;
        loop {
            // It says so before it ends.
            let last = holder.has_ended() || Instant::now() > given_up;
            match read_ticket(&self.ticket)
                .ok()
                .and_then(|ticket| ticket.held)
            {
                Some(held) => return held.map_err(io::Error::other),
                None if last => return Err(io::Error::other("the administrator's rozi ended")),
                None => std::thread::sleep(LOOK),
            }
        }
    }

    /// Its SHA-256 is the seed of the ed25519 key that the phone signs in with, once.
    pub(crate) fn secret(&self) -> &[u8; SECRET] {
        &self.secret
    }

    pub(crate) fn left(&self) -> Duration {
        self.until
            .duration_since(SystemTime::now())
            .unwrap_or_default()
    }

    /// The name of the phone that is in now.
    pub(crate) fn paired(&self) -> Option<String> {
        read_ticket(&self.ticket).ok()?.paired
    }
}

impl Drop for Pairing {
    fn drop(&mut self) {
        // Elsewhere the one who holds the line sees that the ticket is gone.
        if !ssh_server::needs_administrator(&self.authorized_keys) {
            let _ = edit(&self.directory, &self.authorized_keys, |lines| {
                authorized_keys::remove(lines, &self.id);
            });
        }
        let _ = fs::remove_file(&self.ticket);
        let _ = fs::remove_file(lock_of(&self.ticket));
    }
}

fn add_line(ticket: &Path, id: &str, public: &[u8; 32], keys: &Path) -> io::Result<()> {
    let directory = ticket.parent().ok_or(io::ErrorKind::InvalidFilename)?;
    let executable = std::env::current_exe()?;
    let shell = LoginShell::current();
    let line = authorized_keys::one_time_line(id, shell, &executable, ticket, public)?;
    edit(directory, keys, |lines| {
        remove_closed(lines, directory);
        lines.push(line);
    })
}

/// Runs as an administrator: keeps the line of a pairing in the file that this account's keys are
/// in, until the pairing closes.
pub(crate) fn hold(ticket: &Path, public: &str) -> Result<(), String> {
    let keys = ssh_server::keys_file().ok_or("this account has no place for keys")?;
    hold_in(&keys, ticket, public)
}

fn hold_in(keys: &Path, ticket: &Path, public: &str) -> Result<(), String> {
    let (directory, id) = place_of(ticket).ok_or(CLOSED)?;
    let public = public_key_of(public).ok_or("this is not a public key")?;
    if !is_open(ticket) {
        return Err(CLOSED.into());
    }
    let added = add_line(ticket, id, &public, keys)
        .map_err(|error| format!("could not write {}: {error}", keys.display()));
    let told = turn(directory).and_then(|_turn| {
        let mut known = read_ticket(ticket)?;
        known.held = Some(added.clone());
        write_ticket(ticket, &known)
    });
    let until = SystemTime::now() + LIFETIME;
    while added.is_ok() && told.is_ok() && is_open(ticket) && SystemTime::now() < until {
        std::thread::sleep(LOOK);
    }
    edit(directory, keys, |lines| authorized_keys::remove(lines, id))
        .map_err(|error| error.to_string())?;
    added
}

fn public_key_of(hex: &str) -> Option<[u8; 32]> {
    let digits = hex.as_bytes();
    let mut key = [0; 32];
    if digits.len() != 2 * key.len() || !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    for (byte, pair) in key.iter_mut().zip(hex.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(key)
}

/// The directory of a ticket, and the id of its pairing.
fn place_of(ticket: &Path) -> Option<(&Path, &str)> {
    let id = ticket.file_stem()?.to_str()?;
    id.bytes()
        .all(|byte| byte.is_ascii_hexdigit())
        .then_some((ticket.parent()?, id))
}

const CLOSED: &str = "This code is no longer valid. Run `rozi pair` again.";

/// Runs on the host as the throwaway key's only command: puts the public key it reads in that
/// key's place. The first phone to answer is the only one.
pub(crate) fn accept(ticket: &Path, from: impl Read) -> Result<(), String> {
    let (directory, id) = place_of(ticket).ok_or(CLOSED)?;
    let mut line = String::new();
    from.take(LONGEST_KEY)
        .read_to_string(&mut line)
        .map_err(|error| format!("could not read the phone's key: {error}"))?;
    let key = authorized_keys::PhoneKey::parse(&line)
        .ok_or("what the phone sent is not a public key this host can take")?;
    let _turn = turn(directory).map_err(|error| error.to_string())?;
    let mut known = read_ticket(ticket).map_err(|_| CLOSED)?;
    if !is_open(ticket) || known.paired.is_some() || known.until < unix(SystemTime::now()) {
        return Err(CLOSED.into());
    }
    // This may run with more rights than whoever can write the ticket, so the file has to be the
    // one with the pairing's own line.
    let mut ours = false;
    rewrite(&known.authorized_keys, |lines| {
        ours = authorized_keys::pairings(lines)
            .iter()
            .any(|there| there == id);
        if ours {
            authorized_keys::remove(lines, id);
            key.add(lines);
        }
    })
    .map_err(|error| {
        format!(
            "could not write {}: {error}",
            known.authorized_keys.display()
        )
    })?;
    if !ours {
        return Err(CLOSED.into());
    }
    known.paired = Some(key.name().to_string());
    write_ticket(ticket, &known).map_err(|error| error.to_string())
}

/// Drops what pairings left behind that ended without tidying up.
fn remove_closed(lines: &mut Vec<String>, directory: &Path) {
    for id in authorized_keys::pairings(lines) {
        let ticket = directory.join(format!("{id}.json"));
        if !is_open(&ticket) {
            authorized_keys::remove(lines, &id);
            let _ = fs::remove_file(&ticket);
            let _ = fs::remove_file(lock_of(&ticket));
        }
    }
}

/// Whether the `rozi pair` that wrote this ticket still runs.
fn is_open(ticket: &Path) -> bool {
    File::open(lock_of(ticket))
        .is_ok_and(|lock| matches!(lock.try_lock(), Err(TryLockError::WouldBlock)))
}

fn lock_of(ticket: &Path) -> PathBuf {
    ticket.with_extension("lock")
}

/// Several pairings and phones change the same file, one after another.
fn turn(directory: &Path) -> io::Result<File> {
    let lock = persist::open_private_lock(&directory.join("edit"))?;
    lock.lock()?;
    Ok(lock)
}

fn edit(directory: &Path, path: &Path, change: impl FnOnce(&mut Vec<String>)) -> io::Result<()> {
    let _turn = turn(directory)?;
    rewrite(path, change)
}

fn rewrite(path: &Path, change: impl FnOnce(&mut Vec<String>)) -> io::Result<()> {
    let before = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let mut lines: Vec<String> = before.lines().map(Into::into).collect();
    change(&mut lines);
    let mut after = lines.join("\n");
    if !after.is_empty() {
        after.push('\n');
    }
    if after == before {
        return Ok(());
    }
    ssh_server::replace_keys_file(path, &after)
}

fn read_ticket(path: &Path) -> io::Result<Ticket> {
    serde_json::from_slice(&fs::read(path)?).map_err(Into::into)
}

fn write_ticket(path: &Path, ticket: &Ticket) -> io::Result<()> {
    let bytes = serde_json::to_vec(ticket)?;
    let mut tries = 0;
    loop {
        match persist::replace_file(path, &bytes) {
            // Windows does not replace a file while somebody reads it, which takes a moment.
            Err(error)
                if cfg!(windows)
                    && error.kind() == io::ErrorKind::PermissionDenied
                    && tries < 50 =>
            {
                tries += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            done => return done,
        }
    }
}

fn unix(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHONE: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBMZv9tqkoauDTjhgsdpQR+iRWCDh+VDfGnLuhKa3B+hUFYuIeNRg2ir9CRroRUJKmw+mtl+L6gddfQBn/w7yqFM= Pixel 9";
    const OWN: &str = "# mine\nssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGPKSUEcM0ZbAY7Wu/DzRt7yBnuqiFDl4gGjjgXjxWm0 desk\n";

    fn host() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let keys = home.path().join(".ssh/authorized_keys");
        let state = home.path().join("state/pairing");
        (home, state, keys)
    }

    #[test]
    fn a_phone_takes_the_place_of_the_one_time_key() {
        let (_home, state, keys) = host();
        fs::create_dir(keys.parent().unwrap()).unwrap();
        fs::write(&keys, OWN).unwrap();
        let pairing = Pairing::open(state, keys.clone()).unwrap();
        let open = fs::read_to_string(&keys).unwrap();
        assert!(
            open.starts_with(OWN) && open.contains("\nrestrict,command=\""),
            "{open}"
        );
        assert_eq!(pairing.paired(), None);

        accept(&pairing.ticket, PHONE.as_bytes()).unwrap();
        assert_eq!(
            fs::read_to_string(&keys).unwrap(),
            format!("{OWN}{PHONE}\n")
        );
        assert_eq!(pairing.paired().as_deref(), Some("Pixel 9"));
        // Somebody who photographed the code is too late.
        assert!(accept(&pairing.ticket, PHONE.as_bytes()).is_err());
        drop(pairing);
        assert_eq!(
            fs::read_to_string(&keys).unwrap(),
            format!("{OWN}{PHONE}\n")
        );
    }

    #[test]
    fn closing_takes_the_key_back_and_a_killed_pairing_lets_nobody_in() {
        let (_home, state, keys) = host();
        let pairing = Pairing::open(state.clone(), keys.clone()).unwrap();
        let ticket = pairing.ticket.clone();
        let left = fs::read_to_string(&keys).unwrap();
        let known = fs::read(&ticket).unwrap();
        drop(pairing);
        assert_eq!(fs::read_to_string(&keys).unwrap(), "");
        assert!(accept(&ticket, PHONE.as_bytes()).is_err());

        // What a killed one leaves behind: all but the lock it held.
        fs::write(&keys, &left).unwrap();
        fs::write(&ticket, known).unwrap();
        fs::write(lock_of(&ticket), "").unwrap();
        assert!(accept(&ticket, PHONE.as_bytes()).is_err());
        let next = Pairing::open(state, keys.clone()).unwrap();
        assert_eq!(fs::read_to_string(&keys).unwrap().lines().count(), 1);
        assert!(!ticket.exists());
        drop(next);
    }

    #[test]
    fn an_administrator_holds_the_line_until_the_pairing_closes() {
        let (_home, state, keys) = host();
        let pairing = Pairing::open(state, keys.clone()).unwrap();
        let ticket = pairing.ticket.clone();
        // As if this account could not have written it.
        fs::write(&keys, OWN).unwrap();
        let public = "07".repeat(32);
        let holder = {
            let (keys, ticket) = (keys.clone(), ticket.clone());
            std::thread::spawn(move || hold_in(&keys, &ticket, &public))
        };
        let given_up = Instant::now() + HOLD_STARTS;
        while read_ticket(&ticket).unwrap().held.is_none() {
            assert!(Instant::now() < given_up);
            std::thread::sleep(LOOK);
        }
        let open = fs::read_to_string(&keys).unwrap();
        assert!(open.contains("--pair-accept"), "{open}");
        accept(&ticket, PHONE.as_bytes()).unwrap();
        fs::remove_file(&ticket).unwrap();
        fs::remove_file(lock_of(&ticket)).unwrap();
        holder.join().unwrap().unwrap();
        let expected = format!("{OWN}{PHONE}\n");
        assert_eq!(fs::read_to_string(&keys).unwrap(), expected);
        assert!(hold_in(&keys, &ticket, "07").is_err());
    }

    #[test]
    fn a_ticket_cannot_name_another_file() {
        let (home, state, keys) = host();
        let pairing = Pairing::open(state, keys).unwrap();
        let other = home.path().join("other");
        fs::write(&other, OWN).unwrap();
        let mut known = read_ticket(&pairing.ticket).unwrap();
        known.authorized_keys = other.clone();
        write_ticket(&pairing.ticket, &known).unwrap();
        assert!(accept(&pairing.ticket, PHONE.as_bytes()).is_err());
        assert_eq!(fs::read_to_string(&other).unwrap(), OWN);
    }

    #[cfg(unix)]
    #[test]
    fn a_new_file_is_private_and_a_linked_one_stays_linked() {
        use std::os::unix::fs::PermissionsExt;
        let (home, state, keys) = host();
        drop(Pairing::open(state.clone(), keys.clone()).unwrap());
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(keys.parent().unwrap()), mode(&keys)), (0o700, 0o600));

        let real = home.path().join("dotfiles-keys");
        fs::write(&real, OWN).unwrap();
        fs::remove_file(&keys).unwrap();
        std::os::unix::fs::symlink(&real, &keys).unwrap();
        let pairing = Pairing::open(state, keys.clone()).unwrap();
        accept(&pairing.ticket, PHONE.as_bytes()).unwrap();
        assert!(fs::symlink_metadata(&keys).unwrap().is_symlink());
        assert_eq!(
            fs::read_to_string(&real).unwrap(),
            format!("{OWN}{PHONE}\n")
        );
    }
}
