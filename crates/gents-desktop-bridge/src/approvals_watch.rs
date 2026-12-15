use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use gents_session::plugin_approval as approval;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use nuclei::sync::{mpsc, watch};
use nuclei::time::Instant;

pub(crate) const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

pub(crate) struct PromptSubscriptions {
    windows: BTreeMap<String, BTreeSet<String>>,
    active: watch::Sender<bool>,
    renewal: Arc<Mutex<()>>,
}

pub(crate) struct PromptActivity {
    active: watch::Receiver<bool>,
    renewal: Arc<Mutex<()>>,
}

impl PromptActivity {
    pub(crate) fn is_active(&self) -> bool {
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
    pub(crate) fn changes(&self) -> PromptActivity {
        PromptActivity {
            active: self.active.subscribe(),
            renewal: Arc::clone(&self.renewal),
        }
    }

    pub(crate) fn token_count(&self) -> usize {
        self.windows.values().map(BTreeSet::len).sum()
    }

    pub(crate) fn contains_token(&self, window: &str, token: &str) -> bool {
        self.windows
            .get(window)
            .is_some_and(|tokens| tokens.contains(token))
    }

    pub(crate) fn contains_window(&self, window: &str) -> bool {
        self.windows.contains_key(window)
    }

    pub(crate) fn subscribe(&mut self, window: &str, token: String) {
        self.windows
            .entry(window.to_owned())
            .or_default()
            .insert(token);
        self.update();
    }

    pub(crate) fn unsubscribe(&mut self, window: &str, token: &str) {
        if let Some(tokens) = self.windows.get_mut(window) {
            tokens.remove(token);
            if tokens.is_empty() {
                self.windows.remove(window);
            }
        }
        self.update();
    }

    pub(crate) fn remove_window(&mut self, window: &str) {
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

#[derive(Default)]
struct PendingQueue {
    seen: BTreeSet<String>,
    expires_at: Option<Instant>,
}

impl PendingQueue {
    fn refresh(&mut self, home: &Path) -> Result<bool> {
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
        let current = requests.into_iter().map(|request| request.id).collect();
        let changed = current != self.seen;
        self.seen = current;
        Ok(changed)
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

pub(crate) async fn watch_queue(
    home: PathBuf,
    heartbeat_interval: Duration,
    subscriptions: PromptActivity,
    observed: impl FnMut(bool) + Send,
) {
    watch_queue_inner(home, heartbeat_interval, subscriptions, observed, || {}).await;
}

#[cfg(test)]
pub(crate) async fn watch_queue_with_ticks(
    home: PathBuf,
    heartbeat_interval: Duration,
    subscriptions: PromptActivity,
    observed: impl FnMut(bool) + Send,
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
    mut observed: impl FnMut(bool) + Send,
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
                    if watcher.is_none() {
                        match QueueWatch::start(&home, send.clone()) {
                            Ok(watch) => {
                                if let Err(error) = approval::pending_requests(&home) {
                                    tracing::warn!(%error, "validating the plugin approval queue");
                                } else {
                                    watcher = Some(watch);
                                    let _ = send.try_send(());
                                }
                            }
                            Err(error) => {
                                tracing::warn!(%error, "starting plugin approval filesystem watch");
                            }
                        }
                    }
                    if watcher.is_some() {
                        if let Err(error) = subscriptions.renew_listener(&home) {
                            tracing::warn!(%error, "refreshing the plugin approval listener");
                            watcher = None;
                        }
                    }
                }
                on_heartbeat();
            }
            _ = receive.recv() => {
                if !subscriptions.is_active() {
                    continue;
                }
                let Some(watch) = watcher.as_mut() else {
                    continue;
                };
                if let Err(error) = watch.reattach(&home) {
                    tracing::warn!(%error, "restoring plugin approval filesystem watch");
                    watcher = None;
                    continue;
                }
                match pending.refresh(&home) {
                    Ok(changed) => {
                        match subscriptions.renew_listener(&home) {
                            Ok(true) => observed(changed),
                            Ok(false) => {}
                            Err(error) => {
                                tracing::warn!(%error, "refreshing the plugin approval listener");
                                watcher = None;
                            }
                        }
                    }
                    Err(error) => {
                        watcher = None;
                        tracing::warn!(%error, "reading changed plugin approvals");
                    }
                }
            }
            _ = until_expiry(pending.expires_at) => {
                if !subscriptions.is_active() {
                    pending.expires_at = None;
                    continue;
                }
                match pending.refresh(&home) {
                    Ok(changed) => observed(changed),
                    Err(error) => {
                        pending.expires_at = None;
                        tracing::warn!(%error, "expiring plugin approval requests");
                    }
                }
            }
        }
    }
}

#[cfg(feature = "tauri-host")]
pub(crate) fn spawn_plugin_approvals_watch<R>(
    app: tauri::AppHandle<R>,
    home: PathBuf,
    subscriptions: PromptActivity,
) -> edge::Task<()>
where
    R: tauri::Runtime,
{
    use tauri::Emitter;
    crate::runtime_setup::desktop_edge().spawn(watch_queue(
        home,
        HEARTBEAT_INTERVAL,
        subscriptions,
        move |changed| {
            if changed {
                let _ = app.emit(crate::contract::PLUGIN_APPROVALS_CHANGED_EVENT, ());
            }
        },
    ))
}

#[cfg(test)]
#[path = "approvals_watch_tests.rs"]
mod tests;
