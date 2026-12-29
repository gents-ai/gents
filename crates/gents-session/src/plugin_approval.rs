mod question;
mod queue;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod testing;
pub mod watch;
pub mod workspace;
pub use question::{CommandApproval, FilesystemApproval, Request};
#[cfg(any(test, feature = "test-fixtures"))]
pub use queue::Queue;
#[cfg(not(any(test, feature = "test-fixtures")))]
use queue::Queue;

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use gents_documents::plugin_allowed as allowed;
#[cfg(test)]
use gents_protocol::operations::pack::BindAccess;

// Consent gates plugin calls inside the existing OS-user trust boundary; it does not isolate same-user shell commands.
/// How long a plugin call waits for a person's consent answer before the question expires; a human response window, not an agent budget.
pub const WAIT: Duration = Duration::from_secs(10 * 60);

const LISTENER_FRESH: Duration = Duration::from_secs(15);

const LISTENER_GRACE: Duration = if cfg!(test) {
    Duration::from_millis(150)
} else {
    Duration::from_secs(5)
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Consent {
    Ask,
    Deny,
}

pub fn consent(interactive: bool) -> Consent {
    if interactive {
        Consent::Ask
    } else {
        Consent::Deny
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub enum Answer {
    #[serde(rename = "once")]
    Once,
    #[serde(rename = "file")]
    AlwaysPath,
    #[serde(rename = "always")]
    AlwaysFolder,
    #[serde(rename = "invocation")]
    AlwaysInvocation,
    #[serde(rename = "deny")]
    Deny,
}

impl Answer {
    fn remembered(self) -> bool {
        matches!(self, Self::AlwaysPath | Self::AlwaysFolder)
    }
}

#[derive(Serialize, Deserialize)]
pub struct Decision {
    pub allow: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<workspace::Binding>,
}

pub fn prepare_listener(home: &Path) -> Result<PathBuf> {
    for queue in Queue::ALL {
        prepare_queue_listener(home, queue)?;
    }
    Ok(queue_dir(home))
}

fn prepare_queue_listener(home: &Path, format: Queue) -> Result<()> {
    let queue = format.directory(home);
    for dir in [
        queue.parent().context("approval queue has no parent")?,
        &queue,
    ] {
        match std::fs::create_dir(dir) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && dir.is_dir() => {}
            result => result.context("creating the approval queue")?,
        }
    }
    let mark = format.listener_file(home);
    if !mark.try_exists()? {
        let file = tempfile::NamedTempFile::new_in(&queue)?;
        file.as_file().set_modified(std::time::UNIX_EPOCH)?;
        match file.persist_noclobber(&mark) {
            Ok(_) => {}
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("preparing the approval listener mark"),
        }
    }
    Ok(())
}

pub fn mark_listening(home: &Path) -> Result<()> {
    prepare_listener(home)?;
    for queue in Queue::ALL {
        let path = queue.listener_file(home);
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .and_then(|file| file.set_modified(std::time::SystemTime::now()))
            .with_context(|| format!("marking {} as listening", path.display()))?;
    }
    Ok(())
}

fn listener_fresh(home: &Path, queue: Queue) -> bool {
    std::fs::metadata(queue.listener_file(home))
        .and_then(|meta| meta.modified())
        .is_ok_and(|modified| {
            std::time::SystemTime::now()
                .duration_since(modified)
                .map_or(true, |age| age < LISTENER_FRESH)
        })
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// Each queue format has a separate directory so an incompatible responder
/// cannot answer current questions or advertise a listener for their waiters.
pub fn queue_dir(home: &Path) -> PathBuf {
    Queue::Unscoped.directory(home)
}

pub fn queue_dirs(home: &Path) -> [PathBuf; 2] {
    Queue::ALL.map(|queue| queue.directory(home))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|c| c.is_ascii_alphanumeric())
}

fn lock(home: &Path) -> Result<gents_store::local::file_lock::FileLock> {
    std::fs::create_dir_all(home).context("creating the approval home")?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_file(home))
        .context("opening the approval lock")?;
    gents_store::local::file_lock::FileLock::exclusive(file).context("locking plugin approvals")
}

pub fn lock_file(home: &Path) -> PathBuf {
    home.join(gents_store::local::home::PLUGIN_APPROVALS_LOCK_FILE_NAME)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("approval file has no folder")?;
    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    std::io::Write::write_all(&mut temp, bytes)?;
    temp.persist(path)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

struct Cleanup<'a> {
    home: &'a Path,
    id: &'a str,
    queue: Queue,
    disarmed: bool,
}

impl<'a> Cleanup<'a> {
    fn remove_files(home: &Path, id: &str, queue: Queue) {
        let Ok(_lock) = lock(home) else {
            tracing::warn!("could not lock plugin approvals for cleanup");
            return;
        };
        let _ = std::fs::remove_file(queue.request_file(home, id));
        let _ = std::fs::remove_file(queue.decision_file(home, id));
    }

    async fn finish(mut self) {
        let home = self.home.to_path_buf();
        let id = self.id.to_owned();
        let queue = self.queue;
        let _ = nuclei::task::spawn_blocking(move || Self::remove_files(&home, &id, queue)).await;
        self.disarmed = true;
    }
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        // Cancellation must clear the pending file before Drop returns so a
        // concurrent decide() cannot grant a cancelled waiter.
        Self::remove_files(self.home, self.id, self.queue);
    }
}

/// `context` is the approval context of the request that asks.
pub async fn ask(
    context: Option<&workspace::Context>,
    home: &Path,
    request: &Request,
    wait: Duration,
) -> Result<bool> {
    anyhow::ensure!(valid_id(&request.id), "invalid plugin approval question id");
    let queue = Queue::for_request(request);
    let started = nuclei::time::Instant::now();
    let now = now_ms();
    let mut filed = request.clone();
    filed.expires_at_ms = filed
        .expires_at_ms
        .min(now.saturating_add(u64::try_from(wait.as_millis()).unwrap_or(u64::MAX)));
    anyhow::ensure!(
        filed.created_at_ms <= now && now < filed.expires_at_ms,
        "the plugin approval question has expired"
    );
    let remaining = Duration::from_millis(filed.expires_at_ms - now).min(wait);
    let deadline = started
        .checked_add(remaining)
        .context("approval wait is too long")?;
    {
        let _lock = lock(home)?;
        for format in Queue::ALL {
            anyhow::ensure!(
                !format.request_file(home, &request.id).try_exists()?
                    && !format.decision_file(home, &request.id).try_exists()?,
                "the plugin approval question id is already in use"
            );
        }
        if let Some(binding) = request.binding() {
            workspace::validate_binding(context, home, binding)
                .map_err(workspace::BindingError::into_anyhow)?;
        }
        write_atomic(
            &queue.request_file(home, &request.id),
            &serde_json::to_vec(&filed)?,
        )?;
    }
    let cleanup = Cleanup {
        home,
        id: &request.id,
        queue,
        disarmed: false,
    };
    let mut pause = Duration::from_millis(20);
    let result = loop {
        let check_home = home.to_path_buf();
        let check_context = context.cloned();
        let check_request = request.clone();
        let check_listener = started.elapsed() >= LISTENER_GRACE;
        let (decision, fresh) =
            match nuclei::task::spawn_blocking(move || -> Result<(Option<bool>, bool)> {
                if let Some(binding) = check_request.binding() {
                    workspace::validate_binding(check_context.as_ref(), &check_home, binding)
                        .map_err(workspace::BindingError::into_anyhow)?;
                }
                let decision = read_decision(check_context.as_ref(), &check_home, &check_request)?;
                let fresh = !check_listener || listener_fresh(&check_home, queue);
                Ok((decision, fresh))
            })
            .join()
            .await
            .map_err(|error| anyhow::anyhow!("plugin approval poll task failed: {error}"))
            {
                Ok(Ok(pair)) => pair,
                Ok(Err(error)) | Err(error) => break Err(error),
            };
        if let Some(allowed) = decision {
            break Ok(allowed);
        }
        if nuclei::time::Instant::now() >= deadline {
            break Err(anyhow::anyhow!("the operator did not answer in time"));
        }
        if !fresh {
            if queue == Queue::Workspace {
                break Err(anyhow::anyhow!("no matching client on this runtime's home is listening to answer; open access requests in an updated client and retry"));
            }
            let Some(file) = request.filesystem() else {
                break Err(anyhow::anyhow!(
                    "the unscoped approval has no filesystem target"
                ));
            };
            break Err(anyhow::anyhow!(
                "no chat or desktop on this server's home is listening to answer; allow it with `gents config pack plugin dirs add {}`",
                file.folder.display()
            ));
        }
        nuclei::time::sleep(pause).await;
        pause = (pause * 2).min(Duration::from_millis(250));
    };
    cleanup.finish().await;
    result
}

pub fn pending(home: &Path) -> Result<Vec<Request>> {
    mark_listening(home)?;
    pending_requests(home)
}

pub fn pending_requests(home: &Path) -> Result<Vec<Request>> {
    let now = now_ms();
    let mut requests = Vec::new();
    let mut ids = rapidhash::RapidHashSet::default();
    for queue in Queue::ALL {
        let entries = match std::fs::read_dir(queue.directory(home)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).context("listing plugin approval requests"),
        };
        for entry in entries {
            let path = entry.context("listing plugin approval requests")?.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
                continue;
            };
            if value.get("id").and_then(serde_json::Value::as_str)
                != path.file_stem().and_then(|stem| stem.to_str())
            {
                continue;
            }
            let request: Request = serde_json::from_value(value).context("the plugin approval question format is unsupported or invalid; use matching runtime and client versions")?;
            anyhow::ensure!(queue.matches(&request), "the approval question is in the wrong queue; use matching runtime and client versions");
            anyhow::ensure!(
                ids.insert(request.id.clone()),
                "the approval queue contains duplicate question identities"
            );
            if let Some(binding) = request.binding() {
                match workspace::validate_binding(None, home, binding) {
                    Err(
                        workspace::BindingError::SelectionChanged(_)
                        | workspace::BindingError::PathChanged(_),
                    ) => continue,
                    Err(error) => return Err(error.into_anyhow()),
                    Ok(_) => {}
                }
            }
            if valid_id(&request.id)
                && request.created_at_ms <= now
                && now < request.expires_at_ms
                && !queue.decision_file(home, &request.id).try_exists()?
            {
                requests.push(request);
            }
        }
    }
    requests.sort_by_key(|request| request.created_at_ms);
    Ok(requests)
}

fn read_question(home: &Path, id: &str) -> Result<(Queue, Request)> {
    let mut found = None;
    for queue in Queue::ALL {
        let bytes = match std::fs::read(queue.request_file(home, id)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).context("reading the approval question"),
        };
        let request: Request =
            serde_json::from_slice(&bytes).context("the question is unreadable")?;
        anyhow::ensure!(
            queue.matches(&request),
            "the approval question is in the wrong queue"
        );
        anyhow::ensure!(
            found.is_none(),
            "the approval queue contains duplicate question identities"
        );
        found = Some((queue, request));
    }
    found.with_context(|| format!("question {id} is not waiting for an answer"))
}

fn read_decision(
    context: Option<&workspace::Context>,
    home: &Path,
    request: &Request,
) -> Result<Option<bool>> {
    let queue = Queue::for_request(request);
    let bytes = match std::fs::read(queue.decision_file(home, &request.id)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("reading the operator's answer"),
    };
    let decision: Decision =
        serde_json::from_slice(&bytes).context("the operator's answer is unreadable")?;
    let allowed = match (request.binding(), decision.binding.as_ref()) {
        (Some(expected), Some(received)) => {
            workspace::consume_decision(context, home, expected, received, decision.allow)?
        }
        (None, None) => decision.allow,
        _ => anyhow::bail!("the operator's answer does not match the approval scope"),
    };
    Ok(Some(allowed))
}

pub fn decide(home: &Path, id: &str, answer: Answer) -> Result<()> {
    decide_with_clock(home, id, answer, now_ms)
}

fn decide_with_clock(
    home: &Path,
    id: &str,
    answer: Answer,
    clock: impl FnOnce() -> u64,
) -> Result<()> {
    anyhow::ensure!(valid_id(id), "{id:?} is not a question id");
    let _lock = lock(home)?;
    let (queue, request) = read_question(home, id)?;
    let now = clock();
    anyhow::ensure!(
        request.id == id,
        "the plugin approval question identity changed"
    );
    anyhow::ensure!(
        request.created_at_ms <= now && now < request.expires_at_ms,
        "the plugin approval question has expired"
    );
    anyhow::ensure!(
        !queue.decision_file(home, id).try_exists()?,
        "the plugin approval question was already answered"
    );
    if let Some(binding) = request.binding() {
        workspace::validate_binding(None, home, binding)
            .map_err(workspace::BindingError::into_anyhow)?;
    }
    anyhow::ensure!(
        request.allows_answer(answer),
        "This answer is not available for this action. Reopen the access request."
    );
    if answer == Answer::AlwaysInvocation {
        workspace::remember_command(
            home,
            request
                .binding()
                .context("This approval has no bound command.")?,
        )?;
    } else if answer.remembered() {
        let file = request
            .filesystem()
            .context("this approval cannot remember filesystem access")?;
        let path = if answer == Answer::AlwaysPath && !file.is_dir {
            file.path
        } else {
            file.folder
        };
        if let Some(binding) = request.binding() {
            workspace::grant_at_least(home, binding, path, file.access)?;
        } else {
            allowed::grant_at_least(home, path, file.access)?;
        }
    }
    write_atomic(
        &queue.decision_file(home, id),
        &serde_json::to_vec(&Decision {
            allow: answer != Answer::Deny,
            binding: request.binding().cloned(),
        })?,
    )
}

#[cfg(test)]
#[path = "plugin_approval_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "plugin_approval_contract_tests.rs"]
mod contract_tests;
