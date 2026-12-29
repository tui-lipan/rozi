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
mod devices;
pub(crate) use devices::{Device, devices};
mod link;
mod offer;
mod open;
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
use offer::Offer;
pub(crate) use open::{End, Open, Terms};
use relay::Relay;
pub(crate) use relay::Said;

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
    let executable = crate::platform::paths::rozi_of_this_release()?;
    let shell = LoginShell::current();
    let line = authorized_keys::one_time_line(id, shell, &executable, ticket, keys, public)?;
    edit(directory, keys, |lines| {
        remove_closed(lines, directory);
        authorized_keys::push(lines, &line);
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
    let told = turn(directory, keys).and_then(|_turn| {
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
    authorized_keys::is_id(id).then_some((ticket.parent()?, id))
}

const CLOSED: &str = "This code is no longer valid. Run `rozi pair` again.";

/// Runs on the host as the throwaway key's only command: puts the public key it reads in that
/// key's place in `keys`. The first phone to answer is the only one.
///
/// This may run with more rights than whoever can write the ticket. So the command of the key names
/// the file, not the ticket.
pub(crate) fn accept(ticket: &Path, keys: &Path, from: impl Read) -> Result<(), String> {
    let (directory, id) = place_of(ticket).ok_or(CLOSED)?;
    let mut line = String::new();
    from.take(LONGEST_KEY)
        .read_to_string(&mut line)
        .map_err(|error| format!("could not read the phone's key: {error}"))?;
    let key = authorized_keys::PhoneKey::parse(&line)
        .ok_or("what the phone sent is not a public key this host can take")?;
    let _turn = turn(directory, keys).map_err(|error| error.to_string())?;
    let mut known = read_ticket(ticket).map_err(|_| CLOSED)?;
    if !is_open(ticket) || known.paired.is_some() || known.until < unix(SystemTime::now()) {
        return Err(CLOSED.into());
    }
    let mut ours = false;
    rewrite(keys, |lines| {
        ours = authorized_keys::has(lines, id);
        if ours {
            authorized_keys::remove(lines, id);
            key.add(lines, id);
        }
    })
    .map_err(|error| format!("could not write {}: {error}", keys.display()))?;
    if !ours {
        return Err(CLOSED.into());
    }
    known.paired = Some(key.name().to_string());
    write_ticket(ticket, &known).map_err(|error| error.to_string())
}

/// Drops what pairings left behind that ended without tidying up.
fn remove_closed(lines: &mut Vec<Vec<u8>>, directory: &Path) {
    for id in authorized_keys::pairings_of(lines, directory) {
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

/// Several pairings and phones change the same file, one after another. The lock is that of the
/// file where accounts share it, else that of this account.
fn turn(directory: &Path, keys: &Path) -> io::Result<File> {
    let lock = match ssh_server::shared_lock(keys)? {
        Some(lock) => lock,
        None => persist::open_private_lock(&directory.join("edit"))?,
    };
    lock.lock()?;
    Ok(lock)
}

fn edit(directory: &Path, path: &Path, change: impl FnOnce(&mut Vec<Vec<u8>>)) -> io::Result<()> {
    let _turn = turn(directory, path)?;
    rewrite(path, change)
}

fn rewrite(path: &Path, change: impl FnOnce(&mut Vec<Vec<u8>>)) -> io::Result<()> {
    let before = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let mut lines = authorized_keys::lines_of(&before);
    change(&mut lines);
    let after = lines.concat();
    if after == before {
        return Ok(());
    }
    patiently(|| ssh_server::replace_keys_file(path, &after))
}

fn read_ticket(path: &Path) -> io::Result<Ticket> {
    serde_json::from_slice(&fs::read(path)?).map_err(Into::into)
}

fn write_ticket(path: &Path, ticket: &Ticket) -> io::Result<()> {
    let bytes = serde_json::to_vec(ticket)?;
    patiently(|| persist::replace_file_itself(path, &bytes))
}

/// Windows does not replace a file while somebody reads it, which takes a moment.
fn patiently(replace: impl Fn() -> io::Result<()>) -> io::Result<()> {
    const SHARING_VIOLATION: i32 = 32;
    let mut tries = 0;
    loop {
        match replace() {
            Err(error)
                if cfg!(windows)
                    && (error.kind() == io::ErrorKind::PermissionDenied
                        || error.raw_os_error() == Some(SHARING_VIOLATION))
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

        accept(&pairing.ticket, &keys, PHONE.as_bytes()).unwrap();
        let paired = fs::read_to_string(&keys).unwrap();
        assert!(paired.starts_with(OWN));
        let devices = devices::read(&keys).unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].name, "Pixel 9");
        assert_eq!(pairing.paired().as_deref(), Some("Pixel 9"));
        // Somebody who photographed the code is too late.
        assert!(accept(&pairing.ticket, &keys, PHONE.as_bytes()).is_err());
        let directory = pairing.directory.clone();
        drop(pairing);
        assert_eq!(fs::read_to_string(&keys).unwrap(), paired);
        devices::revoke(&directory, &keys, &devices[0].id).unwrap();
        assert_eq!(fs::read_to_string(&keys).unwrap(), OWN);
        assert!(devices::revoke(&directory, &keys, &devices[0].id).is_err());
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
        assert!(accept(&ticket, &keys, PHONE.as_bytes()).is_err());

        // What a killed one leaves behind: all but the lock it held.
        fs::write(&keys, &left).unwrap();
        fs::write(&ticket, known).unwrap();
        fs::write(lock_of(&ticket), "").unwrap();
        assert!(accept(&ticket, &keys, PHONE.as_bytes()).is_err());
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
        accept(&ticket, &keys, PHONE.as_bytes()).unwrap();
        fs::remove_file(&ticket).unwrap();
        fs::remove_file(lock_of(&ticket)).unwrap();
        holder.join().unwrap().unwrap();
        let expected = fs::read_to_string(&keys).unwrap();
        assert!(expected.starts_with(OWN));
        assert_eq!(devices::read(&keys).unwrap()[0].name, "Pixel 9");
        let public = "07".repeat(32);
        assert_eq!(hold_in(&keys, &ticket, &public).unwrap_err(), CLOSED);
        assert_eq!(fs::read_to_string(&keys).unwrap(), expected);
    }

    #[test]
    fn an_administrator_takes_the_line_back_when_nobody_came() {
        let (home, state, keys) = host();
        let pairing = Pairing::open(state, home.path().join("not-ours")).unwrap();
        let ticket = pairing.ticket.clone();
        fs::create_dir_all(keys.parent().unwrap()).unwrap();
        fs::write(&keys, OWN).unwrap();
        let holder = {
            let keys = keys.clone();
            std::thread::spawn(move || hold_in(&keys, &ticket, &"07".repeat(32)))
        };
        let given_up = Instant::now() + HOLD_STARTS;
        while read_ticket(&pairing.ticket).unwrap().held.is_none() {
            assert!(Instant::now() < given_up);
            std::thread::sleep(LOOK);
        }
        assert!(fs::read_to_string(&keys).unwrap().contains("--pair-accept"));
        drop(pairing);
        holder.join().unwrap().unwrap();
        assert_eq!(fs::read_to_string(&keys).unwrap(), OWN);
    }

    #[test]
    fn a_file_without_the_one_time_key_is_left_alone() {
        let (home, state, keys) = host();
        let pairing = Pairing::open(state, keys).unwrap();
        let other = home.path().join("other");
        fs::write(&other, OWN).unwrap();
        assert!(accept(&pairing.ticket, &other, PHONE.as_bytes()).is_err());
        assert_eq!(fs::read_to_string(&other).unwrap(), OWN);
    }

    #[test]
    fn an_open_pairing_of_another_account_stays() {
        let (home, state, keys) = host();
        let theirs = Pairing::open(home.path().join("theirs"), keys.clone()).unwrap();
        let ours = Pairing::open(state, keys.clone()).unwrap();
        assert_eq!(fs::read_to_string(&keys).unwrap().lines().count(), 2);
        accept(&theirs.ticket, &keys, PHONE.as_bytes()).unwrap();
        drop(ours);
        assert_eq!(
            fs::read_to_string(&keys).unwrap(),
            PHONE.replace(" Pixel 9", &format!(" rozi-device-{} Pixel 9\n", theirs.id))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_ticket_that_became_a_link_is_replaced_and_not_followed() {
        let (home, state, keys) = host();
        let pairing = Pairing::open(state, keys.clone()).unwrap();
        let target = home.path().join("target");
        fs::rename(&pairing.ticket, &target).unwrap();
        let known = fs::read(&target).unwrap();
        std::os::unix::fs::symlink(&target, &pairing.ticket).unwrap();
        accept(&pairing.ticket, &keys, PHONE.as_bytes()).unwrap();
        assert_eq!(fs::read(&target).unwrap(), known);
        assert!(pairing.paired().is_some());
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
        fs::remove_file(&keys).unwrap();
        std::os::unix::fs::symlink(&real, &keys).unwrap();
        // The link may come before the file.
        drop(Pairing::open(state.clone(), keys.clone()).unwrap());
        assert_eq!(mode(&real), 0o600);
        fs::write(&real, OWN).unwrap();
        let pairing = Pairing::open(state, keys.clone()).unwrap();
        accept(&pairing.ticket, &keys, PHONE.as_bytes()).unwrap();
        assert!(fs::symlink_metadata(&keys).unwrap().is_symlink());
        assert_eq!(
            fs::read_to_string(&real).unwrap(),
            format!("{OWN}{PHONE}\n")
                .replace(" Pixel 9", &format!(" rozi-device-{} Pixel 9", pairing.id))
        );
    }
}
