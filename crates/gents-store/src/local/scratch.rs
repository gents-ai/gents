//! Managed scratch: one leased directory per owner under
//! `<home>/scratch/<class>/<key>`, a private attempt directory per acquire and
//! the sealed outputs its steps leave (Lean `Scratch`, `tla/ScratchLease.tla`).
//!
//! Acquire, release, a pass's first step and the whole of its last step run
//! under the host-wide registry lock; only the liveness read and the question
//! whether a holder exited are outside it. Every function here blocks on that
//! lock and on the filesystem except [`ScratchRoot::sweep`] and
//! [`ScratchLease::release_async`], which move their locked steps off the
//! runtime thread.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use gents_fs_runner::beneath::{Access, BeneathError, Intent, RootDir};
use serde::{Deserialize, Serialize};

use super::file_lock::FileLock;
use super::home::{SCRATCH_DIR_NAME, SCRATCH_LOCK_FILE_NAME};

const REGISTRY_FILE_NAME: &str = "registry.json";
const ATTEMPTS_DIR_NAME: &str = "attempts";
const SEALED_DIR_NAME: &str = "sealed";
const MAX_KEY_BYTES: usize = 128;

#[derive(Debug, thiserror::Error)]
pub enum ScratchError {
    #[error(
        "scratch key {key:?} must be one name of at most {MAX_KEY_BYTES} lowercase letters, digits, '.', '_' and '-', starting with a letter or digit"
    )]
    InvalidKey { key: String },
    #[error("locking the scratch registry {}", path.display())]
    Lock {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("decoding the scratch registry {}", path.display())]
    Decode {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("encoding the scratch registry")]
    Encode(#[source] serde_json::Error),
    #[error(
        "the scratch registry {} records {key:?} with a generation or a sweep request it never issued",
        path.display()
    )]
    Unissued { path: PathBuf, key: String },
    #[error("the scratch registry has issued its last generation")]
    GenerationExhausted,
    #[error("the scratch registry has raised its last sweep request")]
    RequestExhausted,
    #[error("making {} durable", path.display())]
    Sync {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Beneath(#[from] BeneathError),
    #[error("a locked step of the scratch sweep stopped: {0}")]
    Join(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScratchClass {
    Source,
    Preview,
}

impl ScratchClass {
    fn dir_name(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Preview => "preview",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScratchPart {
    Src,
    Target,
    Tmp,
    Out,
    Vendor,
}

impl ScratchPart {
    pub const ALL: [Self; 5] = [Self::Src, Self::Target, Self::Tmp, Self::Out, Self::Vendor];

    fn dir_name(self) -> &'static str {
        match self {
            Self::Src => "src",
            Self::Target => "target",
            Self::Tmp => "tmp",
            Self::Out => "out",
            Self::Vendor => "vendor",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerLiveness {
    Live,
    Dead,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    Keep,
    ClearTmp,
    Remove,
}

pub fn disposition(liveness: OwnerLiveness, held: bool, same_generation: bool) -> Disposition {
    if !same_generation || held {
        return Disposition::Keep;
    }
    match liveness {
        OwnerLiveness::Live => Disposition::ClearTmp,
        OwnerLiveness::Dead => Disposition::Remove,
        OwnerLiveness::Unknown => Disposition::Keep,
    }
}

pub fn stays_due(liveness: OwnerLiveness, held: bool, same_generation: bool) -> bool {
    !same_generation || (!held && liveness == OwnerLiveness::Unknown)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LeaseRecord {
    generation: u64,
    holder: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SweepRequest {
    raised: u64,
    settled: u64,
}

impl SweepRequest {
    fn due(self) -> bool {
        self.settled < self.raised
    }

    fn raise(self) -> Result<Self, ScratchError> {
        let raised = self
            .raised
            .checked_add(1)
            .ok_or(ScratchError::RequestExhausted)?;
        Ok(Self { raised, ..self })
    }

    fn settle(self, seen: u64, stays_due: bool) -> Self {
        if stays_due {
            self
        } else {
            Self {
                settled: self.settled.max(seen),
                ..self
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyRecord {
    generation: u64,
    leases: Vec<LeaseRecord>,
    request: SweepRequest,
}

impl KeyRecord {
    fn request_sweep(&mut self) -> Result<(), ScratchError> {
        self.request = self.request.raise()?;
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    last_generation: u64,
    keys: BTreeMap<ScratchClass, BTreeMap<String, KeyRecord>>,
}

impl Registry {
    fn record(&mut self, class: ScratchClass, key: &str) -> Option<&mut KeyRecord> {
        self.keys.get_mut(&class)?.get_mut(key)
    }

    fn forget(&mut self, class: ScratchClass, key: &str) {
        if let Some(keys) = self.keys.get_mut(&class) {
            keys.remove(key);
            if keys.is_empty() {
                self.keys.remove(&class);
            }
        }
    }

    fn records(&self) -> impl Iterator<Item = (ScratchClass, &str, &KeyRecord)> {
        self.keys.iter().flat_map(|(class, keys)| {
            keys.iter()
                .map(|(key, record)| (*class, key.as_str(), record))
        })
    }

    fn issue(
        &mut self,
        class: ScratchClass,
        key: &str,
        holder: &str,
    ) -> Result<LeaseRecord, ScratchError> {
        let generation = self
            .last_generation
            .checked_add(1)
            .ok_or(ScratchError::GenerationExhausted)?;
        self.last_generation = generation;
        let record = self
            .keys
            .entry(class)
            .or_default()
            .entry(key.to_owned())
            .or_default();
        record.generation = generation;
        let lease = LeaseRecord {
            generation,
            holder: holder.to_owned(),
        };
        record.leases.push(lease.clone());
        Ok(lease)
    }

    /// Drops `lease` from its key and requests the sweep; false when it is no
    /// longer recorded.
    fn withdraw(
        &mut self,
        class: ScratchClass,
        key: &str,
        lease: &LeaseRecord,
    ) -> Result<bool, ScratchError> {
        let Some(record) = self.record(class, key) else {
            return Ok(false);
        };
        let held = record.leases.len();
        record.leases.retain(|recorded| recorded != lease);
        if record.leases.len() == held {
            return Ok(false);
        }
        record.request_sweep()?;
        Ok(true)
    }

    /// Withdraws the lease of an acquire that failed. `left` is whether the
    /// key has a directory; a key with neither a directory nor another lease
    /// keeps no record.
    fn abandon(
        &mut self,
        class: ScratchClass,
        key: &str,
        lease: &LeaseRecord,
        left: bool,
    ) -> Result<(), ScratchError> {
        self.withdraw(class, key, lease)?;
        let unheld = self
            .record(class, key)
            .is_some_and(|record| record.leases.is_empty());
        if unheld && !left {
            self.forget(class, key);
        }
        Ok(())
    }

    /// Refuses a registry whose keys are not ones an acquire admits or whose
    /// counters are ones it never issued, before either names a path.
    fn admitted(self, path: &Path) -> Result<Self, ScratchError> {
        for (_, key, record) in self.records() {
            admit_key(key)?;
            let issued = record.generation <= self.last_generation
                && record
                    .leases
                    .iter()
                    .all(|lease| lease.generation <= record.generation)
                && record.request.settled <= record.request.raised;
            if !issued {
                return Err(ScratchError::Unissued {
                    path: path.to_owned(),
                    key: key.to_owned(),
                });
            }
        }
        Ok(self)
    }
}

/// What a pass read of one key under the registry lock: whether a lease was
/// recorded, the key's generation and the requests raised, in one read.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SweepObservation {
    class: ScratchClass,
    key: String,
    generation: u64,
    held: bool,
    seen: u64,
}

/// The registry as read under the host-wide lock, which is held until this is
/// dropped.
struct Locked<'a> {
    root: &'a ScratchRoot,
    stored: Registry,
    registry: Registry,
    _lock: FileLock,
}

impl Locked<'_> {
    fn commit(&mut self) -> Result<(), ScratchError> {
        if self.registry != self.stored {
            self.root.store(&self.registry)?;
            self.stored = self.registry.clone();
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SweepPass {
    pub class: ScratchClass,
    pub key: String,
    pub disposition: Disposition,
    pub stays_due: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub passes: Vec<SweepPass>,
}

#[derive(Debug, Clone)]
pub struct ScratchRoot {
    home: RootDir,
    root: RootDir,
}

impl ScratchRoot {
    /// `home` is the operator's choice and is resolved whole. Nothing beneath
    /// it is reached through a link: the scratch directory, the lock and
    /// every key are opened by handle from the held home.
    pub fn open(home: &Path) -> Result<Self, ScratchError> {
        let home = RootDir::create(home)?.without_links();
        let root = home.create_dir_all(SCRATCH_DIR_NAME)?;
        Ok(Self { home, root })
    }

    /// A new generation of `key` and its private attempt directory, leased to
    /// `holder`: the name whose exit [`Self::release_exited`] is later asked
    /// about when the lease outlives the process that took it. The lease is
    /// recorded before its directories exist; an acquire that cannot create
    /// them withdraws it, requests the sweep of the directory it left and
    /// keeps no record of a key it left no directory of.
    pub fn acquire(
        &self,
        class: ScratchClass,
        key: &str,
        holder: &str,
    ) -> Result<ScratchLease, ScratchError> {
        admit_key(key)?;
        let (lease, parts, sealed) = {
            let mut held = self.lock()?;
            let lease = held.registry.issue(class, key, holder)?;
            held.commit()?;
            match self.create_attempt(class, key, lease.generation) {
                Ok((parts, sealed)) => (lease, parts, sealed),
                Err(error) => {
                    let left = self.root.is_dir(key_path(class, key));
                    let withdrawn = held
                        .registry
                        .abandon(class, key, &lease, left)
                        .and_then(|()| held.commit());
                    if let Err(withdrawing) = withdrawn {
                        tracing::warn!(
                            error = %withdrawing,
                            key,
                            generation = lease.generation,
                            "withdrawing a failed scratch acquire failed; its lease stays recorded until its holder is observed gone"
                        );
                    }
                    return Err(error);
                }
            }
        };
        Ok(ScratchLease {
            root: self.clone(),
            class,
            key: key.to_owned(),
            lease,
            parts,
            sealed,
            released: false,
        })
    }

    fn create_attempt(
        &self,
        class: ScratchClass,
        key: &str,
        generation: u64,
    ) -> Result<(Vec<RootDir>, RootDir), ScratchError> {
        let class_dir = self.root.create_dir_all(class.dir_name())?;
        let owner = class_dir.create_dir_all(key)?;
        let attempts = owner.create_dir_all(ATTEMPTS_DIR_NAME)?;
        let attempt = attempts.create_dir_all(generation.to_string())?;
        let parts = ScratchPart::ALL
            .iter()
            .map(|part| attempt.create_dir_all(part.dir_name()))
            .collect::<Result<Vec<_>, _>>()?;
        let sealed = owner.create_dir_all(SEALED_DIR_NAME)?;
        for dir in [&attempt, &attempts, &owner, &class_dir, &self.root] {
            sync_dir(dir)?;
        }
        Ok((parts, sealed))
    }

    /// Requests the sweep of one key: its owner was deleted.
    pub fn request(&self, class: ScratchClass, key: &str) -> Result<(), ScratchError> {
        self.locked(|registry| match registry.record(class, key) {
            Some(record) => record.request_sweep(),
            None => Ok(()),
        })
    }

    /// Requests the sweep of every key: the runtime booted.
    pub fn request_all(&self) -> Result<(), ScratchError> {
        self.locked(|registry| {
            registry
                .keys
                .values_mut()
                .flat_map(BTreeMap::values_mut)
                .try_for_each(KeyRecord::request_sweep)
        })
    }

    /// Releases each lease whose holder `exited` observes gone, leaving its
    /// attempt directory to the sweep it requests. `exited` is asked outside
    /// the registry lock, and its answer is applied to a lease only if that
    /// generation is still recorded for that holder.
    pub fn release_exited(&self, exited: impl Fn(&str) -> bool) -> Result<usize, ScratchError> {
        let recorded: Vec<_> = self.locked(|registry| {
            Ok(registry
                .records()
                .flat_map(|(class, key, record)| {
                    record
                        .leases
                        .iter()
                        .map(move |lease| (class, key.to_owned(), lease.clone()))
                })
                .collect())
        })?;
        let gone: Vec<_> = recorded
            .into_iter()
            .filter(|(_, _, lease)| exited(&lease.holder))
            .collect();
        if gone.is_empty() {
            return Ok(0);
        }
        self.locked(|registry| {
            let mut released = 0;
            for (class, key, lease) in &gone {
                if registry.withdraw(*class, key, lease)? {
                    released += 1;
                }
            }
            Ok(released)
        })
    }

    /// A pass's first step: every requested key's lease records, generation
    /// and raised requests, each read together. Nothing is taken.
    fn observe(&self) -> Result<Vec<SweepObservation>, ScratchError> {
        self.locked(|registry| {
            Ok(registry
                .records()
                .filter(|(_, _, record)| record.request.due())
                .map(|(class, key, record)| SweepObservation {
                    class,
                    key: key.to_owned(),
                    generation: record.generation,
                    held: !record.leases.is_empty(),
                    seen: record.request.raised,
                })
                .collect())
        })
    }

    /// A pass's last step: compares the generation the pass read with the
    /// registry's, clears or removes before the lock is let go, and settles
    /// the requests the pass read. A key whose record is gone has no
    /// generation to equal. A step that fails part way settles nothing.
    fn settle(
        &self,
        observation: SweepObservation,
        liveness: OwnerLiveness,
    ) -> Result<SweepPass, ScratchError> {
        let SweepObservation {
            class,
            key,
            generation,
            held,
            seen,
        } = observation;
        self.locked(|registry| {
            let record = registry.record(class, &key);
            let same_generation = record
                .as_ref()
                .is_some_and(|record| record.generation == generation);
            let held = held || record.is_some_and(|record| !record.leases.is_empty());
            let disposition = disposition(liveness, held, same_generation);
            let stays_due = stays_due(liveness, held, same_generation);
            self.apply(class, &key, disposition)?;
            if disposition == Disposition::Remove {
                registry.forget(class, &key);
            } else if let Some(record) = registry.record(class, &key) {
                record.request = record.request.settle(seen, stays_due);
            }
            Ok(SweepPass {
                class,
                key,
                disposition,
                stays_due,
            })
        })
    }

    /// One pass over every requested key, in the three steps of the model. A
    /// pass dropped before a key's last step leaves that key requested.
    pub async fn sweep<L>(&self, liveness: L) -> Result<SweepReport, ScratchError>
    where
        L: AsyncFn(ScratchClass, &str) -> OwnerLiveness,
    {
        let root = self.clone();
        let observations = off_runtime(move || root.observe()).await?;
        let mut report = SweepReport::default();
        let mut failed = None;
        for observation in observations {
            let read = liveness(observation.class, &observation.key).await;
            let root = self.clone();
            match off_runtime(move || root.settle(observation, read)).await {
                Ok(pass) => report.passes.push(pass),
                Err(error) => failed = failed.or(Some(error)),
            }
        }
        failed.map_or(Ok(report), Err)
    }

    /// `Send`-friendly variant of [`Self::sweep`] taking owned keys so callers
    /// inside spawned runtime tasks avoid higher-ranked `AsyncFn` lifetime
    /// bounds.
    pub async fn sweep_owned<L, Fut>(&self, liveness: L) -> Result<SweepReport, ScratchError>
    where
        L: Fn(ScratchClass, String) -> Fut,
        Fut: std::future::Future<Output = OwnerLiveness>,
    {
        let root = self.clone();
        let observations = off_runtime(move || root.observe()).await?;
        let mut report = SweepReport::default();
        let mut failed = None;
        for observation in observations {
            let read = liveness(observation.class, observation.key.clone()).await;
            let root = self.clone();
            match off_runtime(move || root.settle(observation, read)).await {
                Ok(pass) => report.passes.push(pass),
                Err(error) => failed = failed.or(Some(error)),
            }
        }
        failed.map_or(Ok(report), Err)
    }

    /// Removing is durable when this returns: the registry forgets the key
    /// only after its directory's entry is gone from the class directory.
    fn apply(
        &self,
        class: ScratchClass,
        key: &str,
        disposition: Disposition,
    ) -> Result<(), ScratchError> {
        let beneath = |relative: PathBuf| match self.root.subdir(relative) {
            Ok(dir) => Ok(Some(dir)),
            Err(error) if error.is_not_found() => Ok(None),
            Err(error) => Err(ScratchError::from(error)),
        };
        match disposition {
            Disposition::Keep => Ok(()),
            Disposition::ClearTmp => match beneath(key_path(class, key).join(ATTEMPTS_DIR_NAME))? {
                Some(attempts) => Ok(attempts.clear()?),
                None => Ok(()),
            },
            Disposition::Remove => match beneath(PathBuf::from(class.dir_name()))? {
                Some(class_dir) => {
                    class_dir.remove_if_present(key)?;
                    sync_dir(&class_dir)
                }
                None => Ok(()),
            },
        }
    }

    fn release(
        &self,
        class: ScratchClass,
        key: &str,
        lease: &LeaseRecord,
    ) -> Result<(), ScratchError> {
        self.locked(|registry| {
            if !registry.withdraw(class, key, lease)? {
                return Ok(());
            }
            let attempt = key_path(class, key)
                .join(ATTEMPTS_DIR_NAME)
                .join(lease.generation.to_string());
            Ok(self.root.remove_if_present(attempt)?)
        })
    }

    /// External premise: on macOS, creating a name through a directory handle
    /// while another create of that name is in flight is answered "no such
    /// file", and the name exists once it is (macOS 27.2: each of 3640 creates
    /// that lost then opened the file). The lock is therefore opened as it is,
    /// created when it is missing, and opened as it is when that create lost.
    fn lock_file(&self) -> Result<File, ScratchError> {
        let lock = self
            .home
            .locate_relative(Path::new(SCRATCH_LOCK_FILE_NAME), Intent::Create)?;
        let unless_missing = |opened: Result<File, BeneathError>, next: Access| match opened {
            Err(missing) if missing.is_not_found() => lock.open(next),
            opened => opened,
        };
        let existing = lock.open(Access::ReadWrite);
        let created = unless_missing(existing, Access::Replace);
        Ok(unless_missing(created, Access::ReadWrite)?)
    }

    fn lock(&self) -> Result<Locked<'_>, ScratchError> {
        let file = self.lock_file()?;
        let lock = FileLock::exclusive(file).map_err(|source| ScratchError::Lock {
            path: self.home.path().join(SCRATCH_LOCK_FILE_NAME),
            source,
        })?;
        let registry = self.load()?;
        Ok(Locked {
            root: self,
            stored: registry.clone(),
            registry,
            _lock: lock,
        })
    }

    /// `T` is dropped under the lock when the registry cannot be stored, so
    /// it holds nothing that takes the lock when dropped.
    fn locked<T>(
        &self,
        update: impl FnOnce(&mut Registry) -> Result<T, ScratchError>,
    ) -> Result<T, ScratchError> {
        let mut held = self.lock()?;
        let result = update(&mut held.registry);
        held.commit()?;
        result
    }

    fn load(&self) -> Result<Registry, ScratchError> {
        let path = || self.root.path().join(REGISTRY_FILE_NAME);
        match self.root.read(REGISTRY_FILE_NAME) {
            Ok(bytes) => serde_json::from_slice::<Registry>(&bytes)
                .map_err(|source| ScratchError::Decode {
                    path: path(),
                    source,
                })?
                .admitted(&path()),
            Err(error) if error.is_not_found() => Ok(Registry::default()),
            Err(error) => Err(error.into()),
        }
    }

    fn store(&self, registry: &Registry) -> Result<(), ScratchError> {
        let bytes = serde_json::to_vec(registry).map_err(ScratchError::Encode)?;
        let target = self
            .root
            .locate_relative(Path::new(REGISTRY_FILE_NAME), Intent::Create)?;
        target.replace_with(|file| {
            file.write_all(&bytes)
                .and_then(|()| file.sync_all())
                .map_err(|source| ScratchError::Sync {
                    path: target.path(),
                    source,
                })
        })?;
        sync_dir(&self.root)
    }
}

/// One acquire's hold on its key: the attempt directory is this generation's
/// alone until the lease is released, and nothing a pass does touches the
/// key's directory while the lease is recorded. Dropping the lease releases
/// it; a process that ends without dropping it leaves the record for
/// [`ScratchRoot::release_exited`].
#[derive(Debug)]
pub struct ScratchLease {
    root: ScratchRoot,
    class: ScratchClass,
    key: String,
    lease: LeaseRecord,
    parts: Vec<RootDir>,
    sealed: RootDir,
    released: bool,
}

impl ScratchLease {
    pub fn generation(&self) -> u64 {
        self.lease.generation
    }

    pub fn dir(&self, part: ScratchPart) -> &RootDir {
        &self.parts[part as usize]
    }

    /// The key's sealed outputs, outside every attempt directory: kept when
    /// the attempt is dropped and until the owner's directory is removed.
    pub fn sealed(&self) -> &RootDir {
        &self.sealed
    }

    /// Drops the attempt directory and the lease and requests the sweep.
    pub fn release(mut self) -> Result<(), ScratchError> {
        self.released = true;
        self.root.release(self.class, &self.key, &self.lease)
    }

    /// [`Self::release`] off the runtime thread. A release that never starts
    /// there still happens when the lease is dropped.
    pub async fn release_async(self) -> Result<(), ScratchError> {
        off_runtime(move || self.release()).await
    }
}

impl Drop for ScratchLease {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        if let Err(error) = self.root.release(self.class, &self.key, &self.lease) {
            tracing::warn!(
                %error,
                key = %self.key,
                generation = self.lease.generation,
                "releasing a scratch lease failed; it stays recorded until its holder is observed gone"
            );
        }
    }
}

fn admit_key(key: &str) -> Result<(), ScratchError> {
    let named = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let admitted = key.len() <= MAX_KEY_BYTES
        && key.bytes().next().is_some_and(named)
        && key
            .bytes()
            .all(|byte| named(byte) || matches!(byte, b'.' | b'_' | b'-'));
    if admitted {
        Ok(())
    } else {
        Err(ScratchError::InvalidKey {
            key: key.to_owned(),
        })
    }
}

fn key_path(class: ScratchClass, key: &str) -> PathBuf {
    Path::new(class.dir_name()).join(key)
}

fn sync_dir(dir: &RootDir) -> Result<(), ScratchError> {
    let held = dir.existing("")?.open_dir()?;
    held.try_clone()
        .and_then(|held| File::from(held).sync_all())
        .map_err(|source| ScratchError::Sync {
            path: dir.path().to_owned(),
            source,
        })
}

async fn off_runtime<T>(
    step: impl FnOnce() -> Result<T, ScratchError> + Send + 'static,
) -> Result<T, ScratchError>
where
    T: Send + 'static,
{
    nuclei::task::spawn_blocking(step)
        .join()
        .await
        .map_err(|error| ScratchError::Join(error.to_string()))?
}

#[cfg(test)]
mod tests;
