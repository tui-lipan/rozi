//! A pairing that runs on another host, so that a phone gets in there without anyone signing in by
//! hand. That host's rozi makes the code and takes the phone's key. This one starts it over SSH and
//! hears how it goes, one JSON line at a time.

use std::io::{BufRead, BufReader};
use std::net::Shutdown;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::config::RemoteConfig;
use crate::platform::ipc::IpcConnection;
use crate::session::remote::{RemoteTarget, host_name, spawn_rozi_channel};

/// Long enough to sign in there and to look for its addresses.
const STARTS: Duration = Duration::from_secs(40);

/// What the far rozi prints.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Said {
    Open {
        link: String,
        user: String,
        place: String,
        seconds: u64,
    },
    Paired(String),
}

pub(crate) struct Relay {
    pub(crate) link: String,
    pub(crate) user: String,
    pub(crate) place: String,
    until: Instant,
    /// The phone's name, or why nothing comes of it.
    end: Arc<Mutex<Option<Result<String, String>>>>,
    /// The far rozi ends its pairing when this closes. Only the lock lets threads share it.
    connection: Mutex<IpcConnection>,
}

impl Relay {
    pub(crate) fn open(target: &RemoteTarget, config: &RemoteConfig) -> Result<Self, String> {
        let label = target.display_label();
        // How this machine finds it, which the far one may not know about itself.
        let name = host_name(target, config);
        let mut arguments = vec!["--pair-serve"];
        arguments.extend(name.as_deref());
        let (connection, stderr) = spawn_rozi_channel(target, config, &arguments)
            .map_err(|error| format!("could not reach {label}: {error}"))?;
        let lines = connection.try_clone().map_err(|error| error.to_string())?;
        let end = Arc::new(Mutex::new(None));
        let (first, opened) = channel();
        let told = end.clone();
        std::thread::spawn(move || {
            let mut first = Some(first);
            for line in BufReader::new(lines).lines().map_while(Result::ok) {
                // A login shell may print a greeting before.
                let Ok(said) = serde_json::from_str(&line) else {
                    continue;
                };
                match (said, first.take()) {
                    (Said::Paired(phone), _) => return tell(&told, Ok(phone)),
                    (open, Some(first)) => {
                        let _ = first.send(open);
                    }
                    _ => {}
                }
            }
            let why = stderr.join().unwrap_or_default();
            tell(&told, Err(refusal(&label, &why)));
        });
        let end_of = |end: &Mutex<Option<Result<String, String>>>| {
            let end = end.lock().unwrap_or_else(PoisonError::into_inner);
            end.clone().and_then(Result::err)
        };
        match wait(&opened, &end, STARTS) {
            Some(Said::Open {
                link,
                user,
                place,
                seconds,
            }) => Ok(Self {
                link,
                user,
                place,
                until: Instant::now() + Duration::from_secs(seconds),
                end,
                connection: Mutex::new(connection),
            }),
            _ => {
                let _ = connection.shutdown(Shutdown::Both);
                Err(end_of(&end)
                    .unwrap_or_else(|| format!("{} did not answer", target.display_label())))
            }
        }
    }

    pub(crate) fn end(&self) -> Option<Result<String, String>> {
        self.end
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn left(&self) -> Duration {
        self.until.saturating_duration_since(Instant::now())
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        let connection = self.connection.get_mut();
        let _ = connection
            .unwrap_or_else(PoisonError::into_inner)
            .shutdown(Shutdown::Both);
    }
}

type End = Mutex<Option<Result<String, String>>>;

fn tell(end: &End, how: Result<String, String>) {
    *end.lock().unwrap_or_else(PoisonError::into_inner) = Some(how);
}

/// The first thing it says, unless it ends without.
fn wait(opened: &Receiver<Said>, end: &End, limit: Duration) -> Option<Said> {
    let given_up = Instant::now() + limit;
    loop {
        if let Ok(said) = opened.recv_timeout(Duration::from_millis(100)) {
            return Some(said);
        }
        let ended = end.lock().unwrap_or_else(PoisonError::into_inner).is_some();
        if ended || Instant::now() > given_up {
            return opened.try_recv().ok();
        }
    }
}

/// Why the far rozi ended, in one line.
fn refusal(label: &str, said: &str) -> String {
    if said.contains("unknown flag `--pair-serve`") {
        return format!("the rozi on {label} is too old to pair a phone; update it first");
    }
    let last = said.lines().rev().find(|line| !line.trim().is_empty());
    match last.map(|line| line.trim().trim_start_matches("rozi: ")) {
        Some(why) => format!("{label}: {why}"),
        None => format!("{label} closed the connection"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_is_one_line_that_names_the_host() {
        for (said, expected) in [
            (
                "unknown flag `--pair-serve`\nRun `rozi --help` for usage.\n",
                "the rozi on box is too old to pair a phone; update it first",
            ),
            (
                "Welcome!\nrozi: no SSH server answers on port 22.\n\n",
                "box: no SSH server answers on port 22.",
            ),
            ("", "box closed the connection"),
        ] {
            assert_eq!(refusal("box", said), expected);
        }
    }
}
