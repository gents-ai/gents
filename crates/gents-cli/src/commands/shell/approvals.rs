use std::path::Path;
use std::time::Duration;

use gents_tools::plugin::approval;
use tokio::sync::{mpsc, watch};

/// How often the shell renews its approval listener mark, so a waiting plugin
/// call knows a client here will answer. The desktop's is five seconds.
const HEARTBEAT: Duration = Duration::from_secs(5);
/// A change read this soon after one read is already covered by it.
const COALESCE: Duration = Duration::from_millis(100);

/// What a watched approval queue reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ApprovalAsk {
    pub(super) id: String,
    pub(super) question: String,
}

/// Follows this home's plugin approval queue while a voice conversation runs:
/// it advertises that this shell answers, and reports the oldest waiting
/// question, or none once it is answered or expired.
///
/// Dropping it stops the watch and the renewal, so a closed conversation stops
/// claiming it will answer.
pub(super) struct Approvals {
    asked: watch::Receiver<Option<ApprovalAsk>>,
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Approvals {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        self.task.abort();
    }
}

impl Approvals {
    /// The waiting question, replaced whole as the queue changes.
    pub(super) fn asked(&self) -> watch::Receiver<Option<ApprovalAsk>> {
        self.asked.clone()
    }
}

/// Reads this home's queue as `approval::ask` files it and answers as it is
/// decided, off the runtime's worker threads.
mod queue {
    use std::path::Path;

    use gents_tools::plugin::approval;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct Waiting {
        pub(super) id: String,
        pub(super) question: String,
    }

    /// Advertises this shell as listening and reads the oldest waiting
    /// question. A read error is reported as none: the next change reads again.
    pub(super) fn read(home: &Path) -> Option<Waiting> {
        if let Err(error) = approval::mark_listening(home) {
            tracing::warn!("voice approvals: {error}");
            return None;
        }
        match approval::pending_requests(home) {
            Ok(requests) => requests.into_iter().next().map(|request| Waiting {
                question: request.prompt(),
                id: request.id,
            }),
            Err(error) => {
                tracing::warn!("voice approvals: {error}");
                None
            }
        }
    }

    /// Answers `id` once, or denies it.
    pub(super) fn decide(home: &Path, id: &str, allow: bool) -> anyhow::Result<()> {
        let answer = if allow {
            approval::Answer::Once
        } else {
            approval::Answer::Deny
        };
        approval::decide(home, id, answer)
    }
}

/// Watches `home`'s approval queue until the returned `Approvals` is dropped.
pub(super) fn follow(home: &Path) -> Approvals {
    let (asked, questions) = watch::channel(None);
    let (stop, mut stopped) = watch::channel(false);
    let home = home.to_path_buf();
    let task = tokio::spawn(async move {
        let (changed, mut changes) = mpsc::channel(1);
        let mut watcher = match Wakener::start(&home, changed.clone()) {
            Ok(watcher) => watcher,
            Err(error) => {
                tracing::warn!("voice approvals: {error}");
                return;
            }
        };
        let mut heartbeat = tokio::time::interval(HEARTBEAT);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let read = tokio::select! {
                _ = heartbeat.tick() => Some(queue::read(&home)),
                Some(()) = changes.recv() => {
                    tokio::time::sleep(COALESCE).await;
                    Some(queue::read(&home))
                }
                changed = stopped.changed() => { if changed.is_err() { return; } None }
            };
            let Some(waiting) = read else { return };
            if let Err(error) = watcher.reattach(&home) {
                tracing::warn!("voice approvals: {error}");
                return;
            }
            let next = waiting.map(|waiting| ApprovalAsk {
                id: waiting.id,
                question: waiting.question,
            });
            asked.send_if_modified(|current| {
                if *current == next {
                    return false;
                }
                *current = next;
                true
            });
        }
    });
    Approvals {
        asked: questions,
        stop,
        task,
    }
}

/// Answers the waiting approval `id`, once or denied. The queue read and the
/// write happen off the runtime's worker threads, as the chat caller does.
pub(super) async fn decide(home: &Path, id: String, allow: bool) -> anyhow::Result<()> {
    let home = home.to_path_buf();
    tokio::task::spawn_blocking(move || queue::decide(&home, &id, allow)).await?
}

/// A filesystem watch over the approval queue, renewed as the queue is
/// replaced or as its listener mark moves.
struct Wakener {
    watcher: notify::RecommendedWatcher,
    queues: Vec<std::path::PathBuf>,
}

impl Wakener {
    fn start(home: &Path, changed: mpsc::Sender<()>) -> anyhow::Result<Self> {
        use notify::Watcher as _;
        approval::prepare_listener(home)?;
        let queues = approval::queue_dirs(home).to_vec();
        let watched = queues.clone();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                let worth_reading = match event {
                    Ok(event) => {
                        !matches!(event.kind, notify::EventKind::Access(_))
                            && event.paths.iter().any(|path| {
                                watched.iter().any(|queue| {
                                    path == queue || path.parent() == Some(queue.as_path())
                                })
                            })
                    }
                    Err(_) => true,
                };
                if worth_reading {
                    let _ = changed.try_send(());
                }
            })?;
        for queue in &queues {
            // The queue folders are prepared by `prepare_listener`; a home that
            // vanished reports nothing to watch and the heartbeat reads anew.
            let _ = watcher.watch(queue, notify::RecursiveMode::Recursive);
        }
        Ok(Self { watcher, queues })
    }

    fn reattach(&mut self, home: &Path) -> anyhow::Result<()> {
        use notify::Watcher as _;
        let queues = approval::queue_dirs(home).to_vec();
        if queues == self.queues {
            return Ok(());
        }
        for queue in &self.queues {
            let _ = self.watcher.unwatch(queue);
        }
        for queue in &queues {
            let _ = self.watcher.watch(queue, notify::RecursiveMode::Recursive);
        }
        self.queues = queues;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queued_question_is_read_off_the_queue() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(queue::read(home.path()), None);
        write_question(home.path(), "abc123");
        let waiting = queue::read(home.path()).expect("a question is waiting");
        assert_eq!(waiting.id, "abc123");
        assert!(
            waiting.question.contains("notes.txt"),
            "{}",
            waiting.question
        );
        assert!(approval::queue_dir(home.path()).join(".listening").exists());
    }

    #[test]
    fn a_no_denies_and_a_yes_allows_once() {
        for (id, allow, expected) in [("deny1", false, false), ("allow1", true, true)] {
            let home = tempfile::tempdir().unwrap();
            write_question(home.path(), id);
            queue::decide(home.path(), id, allow).unwrap();
            let decision = approval::queue_dir(home.path()).join(format!("{id}.decision"));
            let value: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&decision).unwrap()).unwrap();
            assert_eq!(value["allow"], expected, "{id}: {value}");
            assert_eq!(queue::read(home.path()), None);
        }
    }

    #[test]
    fn an_answer_is_refused_once_the_question_is_answered() {
        let home = tempfile::tempdir().unwrap();
        write_question(home.path(), "ghi789");
        queue::decide(home.path(), "ghi789", true).unwrap();
        assert!(queue::decide(home.path(), "ghi789", true).is_err());
    }

    fn write_question(home: &Path, id: &str) {
        let folder = home.join("docs");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("notes.txt"), "notes").unwrap();
        let target = folder.canonicalize().unwrap().join("notes.txt");
        let request = approval::Request::new(
            "team/notes",
            &gents_pack::plugin::allowed::Resolved {
                target,
                is_dir: false,
            },
            gents_pack::pack::BindAccess::ReadWrite,
            Some("session-1".into()),
        );
        let mut value = serde_json::to_value(&request).unwrap();
        value["id"] = id.into();
        let queue = approval::queue_dir(home);
        std::fs::create_dir_all(&queue).unwrap();
        std::fs::write(
            queue.join(format!("{id}.json")),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }
}
