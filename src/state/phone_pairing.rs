use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::pairing::Open;

/// The open *Pair a phone* dialog. Closing it closes the pairing.
pub struct PhonePairing {
    /// What the thread behind it reports under, so that nothing of an earlier code counts.
    pub(crate) attempt: Arc<Attempt>,
    /// The host to let the phone in to, when it is not this machine.
    pub(crate) host: Option<String>,
    pub(crate) stage: PairingStage,
}

pub(crate) enum PairingStage {
    /// Looking for a way in.
    Opening,
    /// Waits for a phone.
    Open {
        open: Arc<Open>,
        left: Duration,
    },
    /// A phone is in. Its code stays, so that the dialog keeps its size.
    Paired {
        link: Arc<str>,
        phone: PairedPhone,
    },
    /// Nobody answered in time.
    RanOut,
    Failed(String),
}

pub(crate) struct PairedPhone {
    pub(crate) name: String,
    /// The account it can sign in to.
    pub(crate) user: String,
    /// The effect phase it answered at.
    pub(crate) at: u64,
}

/// One code. The dialog holds it for as long as it wants an answer.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Attempt(u64);

impl PhonePairing {
    pub(crate) fn new(host: Option<String>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self {
            attempt: Arc::new(Attempt(NEXT.fetch_add(1, Ordering::Relaxed))),
            host,
            stage: PairingStage::Opening,
        }
    }

    pub(crate) fn id(&self) -> u64 {
        self.attempt.0
    }
}
