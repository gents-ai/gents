//! Whether a device acts on a letter, and whether it takes an answer
//! (`DeviceChannel.admit`, `DeviceChannel.fresh`, `DeviceChannel.remembered`,
//! `DeviceChannel.takesAnswer`), and the nonces it remembers.

use std::path::{Path, PathBuf};

use crate::NONCES_FILE_NAME;
use nuclei::sync::Mutex;
use rapidhash::RapidHashMap;
use serde::{Deserialize, Serialize};

/// `DeviceChannel.Ask`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskKind {
    Standing,
    RefreshAddress,
    ApproveTerm,
    ApproveHybridTerm,
    TakeOver,
    TakeOverHybrid,
    HybridRoute,
    VoterEnrollment,
    TransportEnrollment,
    TransportBinding,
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

/// `DeviceChannel.approvalNames`.
pub(crate) fn approval_names(
    sender: bool,
    recipient: bool,
    incumbent: bool,
    listed_successor: bool,
) -> bool {
    sender || recipient || (incumbent && listed_successor)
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
            AskKind::Standing
            | AskKind::RefreshAddress
            | AskKind::VoterEnrollment
            | AskKind::HybridRoute => Verdict::Accept,
            AskKind::ApproveTerm
            | AskKind::ApproveHybridTerm
            | AskKind::TakeOver
            | AskKind::TakeOverHybrid
            | AskKind::TransportEnrollment
            | AskKind::TransportBinding
                if named =>
            {
                Verdict::Accept
            }
            AskKind::ApproveTerm
            | AskKind::ApproveHybridTerm
            | AskKind::TakeOver
            | AskKind::TakeOverHybrid
            | AskKind::TransportEnrollment
            | AskKind::TransportBinding => Verdict::NotNamed,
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

enum NonceState {
    Unloaded,
    Loaded(RapidHashMap<(String, String), u64>),
    Corrupt(String),
}

/// The nonces this device accepted, by sender, with when it accepted each,
/// for as long as `remembered` keeps them. When backed by a file path, the
/// active replay window is loaded off the runtime thread and persisted
/// atomically under the same lock before a letter acts so accepted nonces
/// survive process restarts (`DeviceChannel.tla` `PersistNonces`) and
/// unreadable or unwritable nonce storage fails closed.
pub(super) struct Nonces {
    state: Mutex<NonceState>,
    path: Option<PathBuf>,
}

impl Nonces {
    pub(super) fn new(path: Option<PathBuf>) -> Self {
        let initial = if path.is_some() {
            NonceState::Unloaded
        } else {
            NonceState::Loaded(RapidHashMap::default())
        };
        Self {
            state: Mutex::new(initial),
            path,
        }
    }

    async fn ensure_loaded<'a>(
        &self,
        guard: &'a mut NonceState,
        now: u64,
    ) -> Result<&'a mut RapidHashMap<(String, String), u64>, String> {
        if matches!(guard, NonceState::Unloaded) {
            if let Some(path) = self.path.clone() {
                let loaded =
                    nuclei::task::spawn_blocking(move || load_nonces_from_disk(&path, now))
                        .join()
                        .await
                        .map_err(|error| format!("nonce loader task failed: {error}"))
                        .and_then(|res| res);
                match loaded {
                    Ok(map) => *guard = NonceState::Loaded(map),
                    Err(reason) => {
                        tracing::warn!(%reason, "device-channel nonce store is unreadable; failing closed");
                        *guard = NonceState::Corrupt(reason);
                    }
                }
            } else {
                *guard = NonceState::Loaded(RapidHashMap::default());
            }
        }
        match guard {
            NonceState::Loaded(map) => Ok(map),
            NonceState::Corrupt(reason) => Err(reason.clone()),
            NonceState::Unloaded => unreachable!("unloaded state was resolved above"),
        }
    }

    /// Whether `sender` used `nonce` in a letter this device accepted and
    /// still remembers at `now`. Returns `false` if the backing store is
    /// corrupt so unauthenticated letters are still dropped cleanly before
    /// `accept_and_persist` refuses to act.
    pub(super) async fn seen(&self, sender: &str, nonce: &str, now: u64) -> bool {
        let mut guard = self.state.lock().await;
        let Ok(held) = self.ensure_loaded(&mut guard, now).await else {
            return false;
        };
        held.get(&(sender.to_owned(), nonce.to_owned()))
            .is_some_and(|accepted| remembered(*accepted, now))
    }

    /// Remember that this device accepted `sender`'s `nonce` at `now`,
    /// forgetting every nonce `remembered` no longer keeps, and durably
    /// persist the updated window before returning `Ok(true)`. Returns
    /// `Ok(false)` when already seen (replay), or `Err(reason)` when the
    /// backing nonce store is corrupt or cannot be persisted.
    pub(super) async fn accept_and_persist(
        &self,
        sender: &str,
        nonce: &str,
        now: u64,
    ) -> Result<bool, String> {
        let mut guard = self.state.lock().await;
        let held = self.ensure_loaded(&mut guard, now).await?;
        held.retain(|_, accepted| remembered(*accepted, now));
        let key = (sender.to_owned(), nonce.to_owned());
        if held.contains_key(&key) {
            return Ok(false);
        }
        held.insert(key.clone(), now);
        if let Some(path) = self.path.clone() {
            let entries: Vec<StoredNonce> = held
                .iter()
                .map(|((sender, nonce), accepted)| StoredNonce {
                    sender: sender.clone(),
                    nonce: nonce.clone(),
                    accepted: *accepted,
                })
                .collect();
            let bytes = match serde_json::to_vec(&entries) {
                Ok(bytes) => bytes,
                Err(error) => {
                    held.remove(&key);
                    return Err(format!("could not encode device-channel nonces: {error}"));
                }
            };
            if let Err(error) =
                nuclei::task::spawn_blocking(move || persist_nonces(&path, &bytes)).await
            {
                held.remove(&key);
                return Err(format!("could not persist device-channel nonces: {error}"));
            }
        }
        Ok(true)
    }
}

fn load_nonces_from_disk(
    path: &Path,
    now: u64,
) -> Result<RapidHashMap<(String, String), u64>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RapidHashMap::default());
        }
        Err(error) => {
            return Err(format!(
                "could not read device-channel nonce file {}: {error}",
                path.display()
            ));
        }
    };
    let entries: Vec<StoredNonce> = serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "device-channel nonce file {} is damaged: {error}",
            path.display()
        )
    })?;
    let mut held = RapidHashMap::default();
    for entry in entries {
        if remembered(entry.accepted, now) {
            held.insert((entry.sender, entry.nonce), entry.accepted);
        }
    }
    Ok(held)
}

fn persist_nonces(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut staged = tempfile::Builder::new()
        .prefix(&format!("{NONCES_FILE_NAME}."))
        .suffix(".tmp")
        .tempfile_in(parent)?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    staged.persist(path).map_err(|error| error.error)?;
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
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
