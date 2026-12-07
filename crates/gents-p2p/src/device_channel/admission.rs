//! Whether a device acts on a letter, and whether it takes an answer
//! (`DeviceChannel.admit`, `DeviceChannel.fresh`, `DeviceChannel.remembered`,
//! `DeviceChannel.takesAnswer`), and the nonces it remembers.

use std::path::{Path, PathBuf};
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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredNonce {
    sender: String,
    nonce: String,
    accepted: u64,
}

/// The nonces this device accepted, by sender, with when it accepted each,
/// for as long as `remembered` keeps them. When backed by a file path, the
/// active replay window is persisted atomically so accepted nonces survive
/// process restarts (`DeviceChannel.tla` `PersistNonces`).
#[derive(Default)]
pub(super) struct Nonces {
    held: Mutex<RapidHashMap<(String, String), u64>>,
    path: Option<PathBuf>,
}

impl Nonces {
    /// Load any still-remembered accepted nonces from `path` (when present).
    pub(super) fn load(path: Option<PathBuf>, now: u64) -> Self {
        let mut held = RapidHashMap::default();
        if let Some(ref path) = path {
            if let Ok(bytes) = std::fs::read(path) {
                if let Ok(entries) = serde_json::from_slice::<Vec<StoredNonce>>(&bytes) {
                    for entry in entries {
                        if remembered(entry.accepted, now) {
                            held.insert((entry.sender, entry.nonce), entry.accepted);
                        }
                    }
                }
            }
        }
        Self {
            held: Mutex::new(held),
            path,
        }
    }

    /// Whether `sender` used `nonce` in a letter this device accepted and
    /// still remembers at `now`.
    pub(super) fn seen(&self, sender: &str, nonce: &str, now: u64) -> bool {
        let held = self
            .held
            .lock()
            .expect("the nonce memory is never poisoned");
        held.get(&(sender.to_owned(), nonce.to_owned()))
            .is_some_and(|accepted| remembered(*accepted, now))
    }

    /// Remember that this device accepted `sender`'s `nonce` at `now`, and
    /// forget every nonce `remembered` no longer keeps. Returns a snapshot to
    /// persist when the nonce was new, or `None` when it was already seen so
    /// two letters that race with one nonce act once.
    pub(super) fn accept(
        &self,
        sender: &str,
        nonce: &str,
        now: u64,
    ) -> Option<Option<(PathBuf, Vec<u8>)>> {
        let mut held = self
            .held
            .lock()
            .expect("the nonce memory is never poisoned");
        held.retain(|_, accepted| remembered(*accepted, now));
        let key = (sender.to_owned(), nonce.to_owned());
        if held.contains_key(&key) {
            return None;
        }
        held.insert(key, now);
        let snapshot = self.path.as_ref().and_then(|path| {
            let entries: Vec<StoredNonce> = held
                .iter()
                .map(|((sender, nonce), accepted)| StoredNonce {
                    sender: sender.clone(),
                    nonce: nonce.clone(),
                    accepted: *accepted,
                })
                .collect();
            serde_json::to_vec(&entries)
                .ok()
                .map(|bytes| (path.clone(), bytes))
        });
        Some(snapshot)
    }
}

pub(super) fn persist_nonces(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut staged = tempfile::Builder::new()
        .prefix(".gents-device-channel-nonces.")
        .suffix(".tmp")
        .tempfile_in(parent)?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    staged.persist(path).map_err(|error| error.error)?;
    Ok(())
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
