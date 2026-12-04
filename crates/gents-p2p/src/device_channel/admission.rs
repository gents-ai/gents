//! Whether a device acts on a letter, and whether it takes an answer
//! (`DeviceChannel.admit`, `DeviceChannel.fresh`, `DeviceChannel.remembered`,
//! `DeviceChannel.takesAnswer`), and the nonces it remembers.

use std::sync::Mutex;

use rapidhash::RapidHashMap;
use serde::{Deserialize, Serialize};

/// `DeviceChannel.Ask`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskKind {
    Standing,
    RefreshAddress,
    ApproveTerm,
    TakeOver,
}

/// `DeviceChannel.Verdict`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Accept,
    Unlisted,
    Forged,
    Misaddressed,
    Stale,
    Replayed,
    NotNamed,
}

/// `DeviceChannel.admit`.
pub fn admit(
    listed: bool,
    signed: bool,
    addressed: bool,
    fresh: bool,
    seen: bool,
    named: bool,
    ask: AskKind,
) -> Verdict {
    if !listed {
        Verdict::Unlisted
    } else if !signed {
        Verdict::Forged
    } else if !addressed {
        Verdict::Misaddressed
    } else if !fresh {
        Verdict::Stale
    } else if seen {
        Verdict::Replayed
    } else {
        match ask {
            AskKind::Standing | AskKind::RefreshAddress => Verdict::Accept,
            AskKind::ApproveTerm | AskKind::TakeOver if named => Verdict::Accept,
            AskKind::ApproveTerm | AskKind::TakeOver => Verdict::NotNamed,
        }
    }
}

/// `DeviceChannel.windowSecs`.
const WINDOW_SECS: u64 = 60;

/// `DeviceChannel.fresh`.
pub fn fresh(written: u64, now: u64) -> bool {
    written.saturating_add(WINDOW_SECS) >= now && now.saturating_add(WINDOW_SECS) >= written
}

/// `DeviceChannel.remembered`.
pub fn remembered(accepted: u64, now: u64) -> bool {
    now <= accepted.saturating_add(2 * WINDOW_SECS)
}

/// `DeviceChannel.takesAnswer`.
pub fn takes_answer(signed_by_asked: bool, addressed: bool, answers_nonce: bool) -> bool {
    signed_by_asked && addressed && answers_nonce
}

/// The nonces this device accepted, by sender, with when it accepted each,
/// for as long as `remembered` keeps them.
#[derive(Default)]
pub(super) struct Nonces(Mutex<RapidHashMap<(String, String), u64>>);

impl Nonces {
    /// Whether `sender` used `nonce` in a letter this device accepted and
    /// still remembers at `now`.
    pub(super) fn seen(&self, sender: &str, nonce: &str, now: u64) -> bool {
        let held = self.0.lock().expect("the nonce memory is never poisoned");
        held.get(&(sender.to_owned(), nonce.to_owned()))
            .is_some_and(|accepted| remembered(*accepted, now))
    }

    /// Remember that this device accepted `sender`'s `nonce` at `now`, and
    /// forget every nonce `remembered` no longer keeps. Says whether the
    /// nonce was new, so two letters that race with one nonce act once.
    pub(super) fn accept(&self, sender: &str, nonce: &str, now: u64) -> bool {
        let mut held = self.0.lock().expect("the nonce memory is never poisoned");
        held.retain(|_, accepted| remembered(*accepted, now));
        let key = (sender.to_owned(), nonce.to_owned());
        if held.contains_key(&key) {
            return false;
        }
        held.insert(key, now);
        true
    }
}

impl std::fmt::Debug for Nonces {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Nonces")
    }
}

/// A fresh nonce, in hexadecimal.
pub(super) fn nonce() -> String {
    hex::encode(uuid::Uuid::new_v4().as_bytes())
}

/// The time now, in Unix seconds.
pub(super) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}
