//! A child cannot update its inherited session instance or pane number after a move.
//! Give each shared launch an opaque ID and publish its new address on the same host.
//! The address is a discovery hint. The ordinary caller and permission checks still run.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::pane::id::PaneId;
use crate::platform::persist;
use crate::session::protocol::{PaneRef, SessionInstanceId};

pub(super) fn stamp(
    env: &mut Vec<(String, String)>,
    instance: Option<&SessionInstanceId>,
    pane_id: PaneId,
    generation: u64,
) -> (String, Option<Route>) {
    env.retain(|(key, _)| !key.eq_ignore_ascii_case(crate::pane::LAUNCH_ID_ENV));
    let Some(instance) = instance else {
        return Default::default();
    };
    let id = random_id();
    // A shell must still start if the private runtime directory is full. Without a
    // published address it uses ordinary session routing and cannot be transferred.
    let Ok(route) = prepare(&id, instance, pane_id, generation).and_then(Prepared::commit) else {
        return Default::default();
    };
    env.push((crate::pane::LAUNCH_ID_ENV.to_string(), id.clone()));
    (id, Some(route))
}

fn random_id() -> String {
    // Use the same opaque 128-bit format as a session instance.
    SessionInstanceId::generate().as_str().to_owned()
}

pub(super) fn valid(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn path(id: &str) -> io::Result<PathBuf> {
    if !valid(id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid pane launch id",
        ));
    }
    Ok(crate::control::runtime_dir()?.join(format!("owner-{id}.json")))
}

fn read(file: &Path) -> io::Result<Option<PaneRef>> {
    let file = match persist::open_private_read(file) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    serde_json::from_reader(file.take(1024))
        .map(Some)
        .map_err(Into::into)
}

pub(crate) fn lookup(id: &str) -> io::Result<Option<PaneRef>> {
    read(&path(id)?)
}

pub(super) struct Prepared {
    temporary: Route,
    destination: PathBuf,
    pane: PaneRef,
}

pub(super) struct Route {
    path: PathBuf,
    /// A temporary file has just one writer. A published address can change hands.
    owner: Option<PaneRef>,
}

impl Route {
    /// The new owner alone is responsible for cleanup once a transfer commits.
    pub(super) fn release(&mut self) {
        self.path.clear();
    }
}

/// Write the complete address before taking over a PTY. Only a committed move can
/// change which server a subsequent CLI invocation sees.
pub(super) fn prepare(
    id: &str,
    instance: &SessionInstanceId,
    pane_id: PaneId,
    generation: u64,
) -> io::Result<Prepared> {
    let destination = path(id)?;
    let temporary = destination.with_extension(format!("{}.tmp", random_id()));
    let mut file = persist::create_private_file(&temporary, false)?;
    let prepared = Prepared {
        temporary: Route {
            path: temporary,
            owner: None,
        },
        destination,
        pane: PaneRef {
            session_instance: instance.clone(),
            pane_id,
            generation,
        },
    };
    file.write_all(&serde_json::to_vec(&prepared.pane)?)?;
    Ok(prepared)
}

impl Prepared {
    pub(super) fn commit(mut self) -> io::Result<Route> {
        std::fs::rename(&self.temporary.path, &self.destination)?;
        self.temporary.release();
        Ok(Route {
            path: self.destination,
            owner: Some(self.pane),
        })
    }
}

impl Drop for Route {
    fn drop(&mut self) {
        // A subsequent move may already have published a different owner.
        if self.path.as_os_str().is_empty() {
            return;
        }
        if let Some(owner) = &self.owner
            && !matches!(read(&self.path), Ok(Some(pane)) if &pane == owner)
        {
            return;
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_committed_move_changes_the_address_and_only_the_last_owner_retires_it() {
        let id = random_id();
        let first = SessionInstanceId::generate();
        let second = SessionInstanceId::generate();
        assert!(lookup("../foreign").is_err());
        let prepared = prepare(&id, &first, 7, 42).unwrap();
        assert_eq!(lookup(&id).unwrap(), None);
        let owner = prepared.commit().unwrap();
        drop(prepare(&id, &second, 3, 5).unwrap());
        assert_eq!(lookup(&id).unwrap().unwrap().session_instance, first);
        let successor = prepare(&id, &second, 3, 5).unwrap().commit().unwrap();
        drop(owner);
        assert_eq!(
            lookup(&id).unwrap(),
            Some(PaneRef {
                session_instance: second,
                pane_id: 3,
                generation: 5,
            })
        );
        drop(successor);
        assert_eq!(lookup(&id).unwrap(), None);
    }
}
