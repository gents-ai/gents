use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use nuclei::sync::{mpsc, watch};
use nuclei::task::spawn_blocking;
use nuclei::time::Instant;

use crate::plugin_approval::{self as approval, Request};

pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

pub struct PromptSubscriptions {
    windows: BTreeMap<String, BTreeSet<String>>,
    active: watch::Sender<bool>,
    renewal: Arc<Mutex<()>>,
}

#[derive(Clone)]
pub struct PromptActivity {
    active: watch::Receiver<bool>,
    renewal: Arc<Mutex<()>>,
}

impl PromptActivity {
    pub fn is_active(&self) -> bool {
        *self.active.borrow()
    }

    fn renew_listener(&self, home: &Path) -> Result<bool> {
        let _renewal = self.renewal.lock().expect("approval renewal lock poisoned");
        if !self.is_active() {
            return Ok(false);
        }
        approval::mark_listening(home)?;
        Ok(true)
    }
}

impl Default for PromptSubscriptions {
    fn default() -> Self {
        Self {
            windows: BTreeMap::new(),
            active: watch::channel(false).0,
            renewal: Arc::default(),
        }
    }
}

impl PromptSubscriptions {
    pub fn changes(&self) -> PromptActivity {
        PromptActivity {
            active: self.active.subscribe(),
            renewal: Arc::clone(&self.renewal),
        }
    }

    pub fn token_count(&self) -> usize {
        self.windows.values().map(BTreeSet::len).sum()
    }

    pub fn contains_token(&self, window: &str, token: &str) -> bool {
        self.windows
            .get(window)
            .is_some_and(|tokens| tokens.contains(token))
    }

    pub fn contains_window(&self, window: &str) -> bool {
        self.windows.contains_key(window)
    }

    pub fn subscribe(&mut self, window: &str, token: String) {
        self.windows
            .entry(window.to_owned())
            .or_default()
            .insert(token);
        self.update();
    }

    pub fn unsubscribe(&mut self, window: &str, token: &str) {
        if let Some(tokens) = self.windows.get_mut(window) {
            tokens.remove(token);
            if tokens.is_empty() {
                self.windows.remove(window);
            }
        }
        self.update();
    }

    pub fn remove_window(&mut self, window: &str) {
        self.windows.remove(window);
        self.update();
    }

    /// A nuclei watch borrow is a snapshot. Serialize publication with the
    /// mark write so no in-flight renewal can outlive the last unsubscribe.
    fn update(&self) {
        let _renewal = self.renewal.lock().expect("approval renewal lock poisoned");
        let active = !self.windows.is_empty();
        self.active.send_if_modified(|current| {
            let changed = *current != active;
            *current = active;
            changed
        });
    }
}

/// Dropping the subscriptions ends them all, so a renewal already on its way to
/// the blocking pool finds nobody listening.
impl Drop for PromptSubscriptions {
    fn drop(&mut self) {
        self.windows.clear();
        self.update();
    }
}

/// Whether the waiting requests are others than last time, and every one of them.
type Read = (bool, Vec<Request>);

#[derive(Default)]
struct PendingQueue {
    seen: BTreeSet<String>,
    expires_at: Option<Instant>,
}

impl PendingQueue {
    fn refresh(&mut self, home: &Path) -> Result<Read> {
        let requests = approval::pending_requests(home)?;
        let now_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
        self.expires_at = requests
            .iter()
            .filter_map(|request| {
                let expires = u128::from(request.expires_at_ms);
                let remaining = expires.saturating_sub(now_ms).saturating_add(1);
                Instant::now().checked_add(Duration::from_millis(
                    remaining.min(u128::from(u64::MAX)) as u64,
                ))
            })
            .min();
        let current = requests.iter().map(|request| request.id.clone()).collect();
        let changed = current != self.seen;
        self.seen = current;
        Ok((changed, requests))
    }
}

fn changes_queue(event: &Event, queue: &Path) -> bool {
    if event.need_rescan() {
        return true;
    }
    if matches!(event.kind, EventKind::Access(_)) {
        return false;
    }
    // Kqueue may report only one transient entry for a coalesced directory write.
    event.paths.iter().any(|path| {
        path == queue
            || Some(path.as_path()) == queue.parent()
            || (path.parent() == Some(queue)
                && path.file_name().is_some_and(|name| name != ".listening"))
    })
}

/// notify 8.2 purges device event history when an FSEvents stream stops;
/// macOS uses kqueue to keep approval watcher lifetimes independent.
/// Its nonrecursive directory watches can grow recursively after changes, so
/// watch roots must stay inside the approval tree to bound descriptor use.
/// Permission preferences use a separate watch restricted to a regular file.
struct QueueWatch {
    watcher: RecommendedWatcher,
    queues: [PathBuf; 2],
    preferences: PathBuf,
}

impl QueueWatch {
    fn start(home: &Path, changes: mpsc::Sender<()>) -> Result<Self> {
        approval::prepare_listener(home)?;
        let parent = home.canonicalize().context("resolving the approval home")?;
        let queues = approval::queue_dirs(&parent);
        let watched_queues = queues.clone();
        let preferences = approval::workspace::preferences_file(&parent);
        let watched_preferences = preferences.clone();
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            let changed = match event {
                Ok(event) => {
                    watched_queues
                        .iter()
                        .any(|queue| changes_queue(&event, queue))
                        || (!matches!(event.kind, EventKind::Access(_))
                            && event.paths.iter().any(|path| path == &watched_preferences))
                }
                Err(error) => {
                    tracing::warn!(%error, "plugin approval filesystem watch failed");
                    true
                }
            };
            if changed {
                let _ = changes.try_send(());
            }
        })?;
        // Keep watching the parent across queue removal or atomic replacement.
        watcher.watch(
            queues[0].parent().context("approval queue has no parent")?,
            RecursiveMode::NonRecursive,
        )?;
        for queue in &queues {
            watcher.watch(queue, RecursiveMode::Recursive)?;
        }
        let mut watch = Self {
            watcher,
            queues,
            preferences,
        };
        watch.watch_preferences()?;
        Ok(watch)
    }

    fn watch_preferences(&mut self) -> Result<()> {
        match std::fs::symlink_metadata(&self.preferences) {
            Ok(metadata) => {
                anyhow::ensure!(
                    metadata.file_type().is_file(),
                    "workspace permission preferences must be a regular file"
                );
                self.watcher
                    .watch(&self.preferences, RecursiveMode::NonRecursive)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("inspecting workspace permission preferences"),
        }
        Ok(())
    }

    fn reattach(&mut self, home: &Path) -> Result<()> {
        approval::prepare_listener(home)?;
        let root = self.queues[0]
            .parent()
            .context("approval queue has no parent")?;
        let _ = self.watcher.unwatch(root);
        self.watcher.watch(root, RecursiveMode::NonRecursive)?;
        for queue in &self.queues {
            let _ = self.watcher.unwatch(queue);
            self.watcher.watch(queue, RecursiveMode::Recursive)?;
        }
        let _ = self.watcher.unwatch(&self.preferences);
        self.watch_preferences()?;
        Ok(())
    }
}

async fn until_expiry(expiry: Option<Instant>) {
    match expiry {
        Some(expiry) => nuclei::time::sleep_until(expiry).await,
        None => std::future::pending().await,
    }
}

/// Follows `home`'s approval queue, telling `observed` each read of it and
/// whether the waiting requests changed. Filesystem work runs on the blocking
/// pool; `observed` runs on the caller's runtime.
pub async fn watch_queue(
    home: PathBuf,
    heartbeat_interval: Duration,
    subscriptions: PromptActivity,
    observed: impl FnMut(bool, Vec<Request>) + Send,
) {
    watch_queue_inner(home, heartbeat_interval, subscriptions, observed, || {}).await;
}

#[cfg(test)]
async fn watch_queue_with_ticks(
    home: PathBuf,
    heartbeat_interval: Duration,
    subscriptions: PromptActivity,
    observed: impl FnMut(bool, Vec<Request>) + Send,
    on_heartbeat: impl FnMut() + Send,
) {
    watch_queue_inner(
        home,
        heartbeat_interval,
        subscriptions,
        observed,
        on_heartbeat,
    )
    .await;
}

async fn watch_queue_inner(
    home: PathBuf,
    heartbeat_interval: Duration,
    mut subscriptions: PromptActivity,
    mut observed: impl FnMut(bool, Vec<Request>) + Send,
    mut on_heartbeat: impl FnMut() + Send,
) {
    let (send, mut receive) = mpsc::channel(1);
    let mut heartbeat = nuclei::time::interval(heartbeat_interval);
    heartbeat.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Skip);
    let mut watcher = None;
    let mut pending = PendingQueue::default();
    loop {
        nuclei::select! {
            changed = subscriptions.active.changed() => {
                if changed.is_err() {
                    return;
                }
                if !*subscriptions.active.borrow_and_update() {
                    watcher = None;
                    pending.expires_at = None;
                } else {
                    heartbeat = nuclei::time::interval(heartbeat_interval);
                    heartbeat.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Skip);
                }
            }
            _ = heartbeat.tick() => {
                if subscriptions.is_active() {
                    let (home, changes) = (home.clone(), send.clone());
                    let (activity, watch) = (subscriptions.clone(), watcher.take());
                    watcher = spawn_blocking(move || renew(&home, &changes, &activity, watch)).await;
                }
                on_heartbeat();
            }
            _ = receive.recv() => {
                let Some(watch) = watcher.take() else {
                    continue;
                };
                let (home, activity) = (home.clone(), subscriptions.clone());
                let mut queue = std::mem::take(&mut pending);
                let (queue, read) = spawn_blocking(move || {
                    let read = reread(&home, &activity, watch, &mut queue);
                    (queue, read)
                })
                .await;
                pending = queue;
                if let Some((watch, seen)) = read {
                    watcher = Some(watch);
                    if let Some((changed, requests)) = seen {
                        observed(changed, requests);
                    }
                }
            }
            _ = until_expiry(pending.expires_at) => {
                if !subscriptions.is_active() {
                    pending.expires_at = None;
                    continue;
                }
                let home = home.clone();
                let mut queue = std::mem::take(&mut pending);
                let (queue, seen) = spawn_blocking(move || {
                    let seen = queue.refresh(&home);
                    (queue, seen)
                })
                .await;
                pending = queue;
                match seen {
                    Ok((changed, requests)) => observed(changed, requests),
                    Err(error) => {
                        pending.expires_at = None;
                        tracing::warn!(%error, "expiring plugin approval requests");
                    }
                }
            }
        }
    }
}

/// One heartbeat: starts the watch when there is none, then marks the queue as
/// listened to. The watch it answers is the one to keep.
fn renew(
    home: &Path,
    changes: &mpsc::Sender<()>,
    activity: &PromptActivity,
    watch: Option<QueueWatch>,
) -> Option<QueueWatch> {
    if !activity.is_active() || !home.is_dir() {
        return None;
    }
    let watch = match watch {
        Some(watch) => watch,
        None => {
            let watch = match QueueWatch::start(home, changes.clone()) {
                Ok(watch) => watch,
                Err(error) => {
                    tracing::warn!(%error, "starting plugin approval filesystem watch");
                    return None;
                }
            };
            if let Err(error) = approval::pending_requests(home) {
                tracing::warn!(%error, "validating the plugin approval queue");
                return None;
            }
            let _ = changes.try_send(());
            watch
        }
    };
    match activity.renew_listener(home) {
        Ok(_) => Some(watch),
        Err(error) => {
            tracing::warn!(%error, "refreshing the plugin approval listener");
            None
        }
    }
}

/// Reads the queue after a change. No watch is kept once nobody subscribes or
/// it fails, so the next subscribed heartbeat starts one and reads again.
fn reread(
    home: &Path,
    activity: &PromptActivity,
    mut watch: QueueWatch,
    pending: &mut PendingQueue,
) -> Option<(QueueWatch, Option<Read>)> {
    if !activity.is_active() || !home.is_dir() {
        return None;
    }
    if let Err(error) = watch.reattach(home) {
        tracing::warn!(%error, "restoring plugin approval filesystem watch");
        return None;
    }
    let seen = match pending.refresh(home) {
        Ok(seen) => seen,
        Err(error) => {
            tracing::warn!(%error, "reading changed plugin approvals");
            return None;
        }
    };
    match activity.renew_listener(home) {
        Ok(told) => Some((watch, told.then_some(seen))),
        Err(error) => {
            tracing::warn!(%error, "refreshing the plugin approval listener");
            None
        }
    }
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
