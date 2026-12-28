//! A pairing a phone can answer, on this machine or on another one.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use super::{Offer, Pairing, Relay};
use crate::config::RemoteConfig;
use crate::session::remote::RemoteTarget;

/// How a pairing ended.
#[derive(Clone)]
pub enum End {
    Paired { phone: String, user: String },
    RanOut,
    Failed(String),
    Cancelled,
}

/// How a phone is let in to this machine. Looks for what is left out.
#[derive(Clone, Default)]
pub(crate) struct Terms {
    /// Where the phone reaches it.
    pub(crate) hosts: Vec<String>,
    /// An address to name as well, which this machine may not be able to check.
    pub(crate) also: Option<String>,
    pub(crate) port: Option<u16>,
    pub(crate) authorized_keys: Option<PathBuf>,
}

/// A pairing a phone can answer now. Dropping it closes it.
pub struct Open {
    run: Run,
    pub(crate) link: Arc<str>,
    pub(crate) user: String,
    /// The account and the machine, as people write them.
    pub(crate) place: Arc<str>,
}

/// Where a pairing runs.
enum Run {
    Here(Pairing),
    There(Relay),
}

impl Open {
    /// Asks the machine and its SSH server, so it can take some seconds. Gives up before it changes
    /// anything once nobody `wants` it any more.
    pub(crate) fn here(terms: Terms, wanted: impl Fn() -> bool) -> Result<Self, String> {
        let offer = Offer::find(terms.hosts, terms.port, terms.also)?;
        let keys = match terms.authorized_keys {
            Some(path) => std::path::absolute(path).map_err(|error| error.to_string())?,
            None => crate::platform::ssh_server::keys_file().ok_or("HOME is not set")?,
        };
        let env = crate::platform::paths::PlatformEnv::from_process();
        let state = crate::platform::paths::private_state_dir(&env)
            .map_err(|error| format!("could not use the state directory: {error}"))?;
        if !wanted() {
            return Err("nobody waits for the code any more".into());
        }
        let pairing = Pairing::open(state.join("pairing"), keys.clone()).map_err(|error| {
            format!(
                "could not let a phone in through {}: {error}",
                keys.display()
            )
        })?;
        Ok(Self {
            link: offer.link(pairing.secret())?.into(),
            run: Run::Here(pairing),
            place: format!("{}@{}", offer.user, offer.addresses[0]).into(),
            user: offer.user,
        })
    }

    /// One that keeps to `directory`, whether or not an SSH server runs here.
    #[cfg(test)]
    pub(crate) fn in_directory(directory: &std::path::Path) -> Self {
        let keys = directory.join("authorized_keys");
        let pairing = Pairing::open(directory.join("pairing"), keys).unwrap();
        Self {
            link: format!("ROZI://PAIR/{}", "A7".repeat(50)).into(),
            run: Run::Here(pairing),
            place: "me@workbox".into(),
            user: "me".into(),
        }
    }

    /// Has the rozi on `target` do it. That takes as long as signing in there.
    pub(crate) fn there(target: &RemoteTarget, config: &RemoteConfig) -> Result<Self, String> {
        let relay = Relay::open(target, config)?;
        Ok(Self {
            link: relay.link.as_str().into(),
            place: relay.place.as_str().into(),
            user: relay.user.clone(),
            run: Run::There(relay),
        })
    }

    pub(crate) fn end(&self) -> Option<End> {
        let phone = match &self.run {
            Run::Here(pairing) => pairing.paired(),
            Run::There(relay) => match relay.end() {
                Some(Err(_)) if self.left().is_zero() => None,
                Some(Err(why)) => return Some(End::Failed(why)),
                paired => paired.and_then(Result::ok),
            },
        };
        if let Some(phone) = phone {
            let user = self.user.clone();
            return Some(End::Paired { phone, user });
        }
        self.left().is_zero().then_some(End::RanOut)
    }

    pub(crate) fn left(&self) -> Duration {
        match &self.run {
            Run::Here(pairing) => pairing.left(),
            Run::There(relay) => relay.left(),
        }
    }
}
