use std::path::Path;
use std::time::Duration;

use gents_session::plugin_approval as approval;
use nuclei::sync::{mpsc, watch};
use nuclei::task::{spawn_blocking, Task};

/// How often the shell renews its approval listener mark, so a waiting plugin
/// call knows a client here will answer. The desktop's is five seconds.
const HEARTBEAT: Duration = Duration::from_secs(5);
/// A change read this soon after one read is already covered by it.
const COALESCE: Duration = Duration::from_millis(100);
/// The file an approval reader renews to advertise it answers, beside the
/// questions in each queue folder.
const LISTENER_MARK: &str = ".listening";

/// What a watched approval queue reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ApprovalAsk {
    pub(super) id: String,
    pub(super) question: String,
}

/// Follows this home's plugin approval queue while a voice conversation runs:
/// it advertises that this shell answers, and reports the oldest waiting
/// question for `session`, or none once it is answered or expired.
///
/// Every call into the queue is blocking filesystem work, so each runs on the
/// blocking pool and never on a runtime worker.
///
/// Dropping it cancels the watch and the renewal, so a closed conversation
/// stops claiming it will answer.
pub(super) struct Approvals {
    asked: watch::Receiver<Option<ApprovalAsk>>,
    session: watch::Sender<Option<String>>,
    /// Cancelled when dropped.
    _task: Task<()>,
}

impl Approvals {
    /// The receiver this conversation holds for its whole life. The source
    /// loop marks it seen as it reads, so a question is passed on once and the
    /// loop then waits for the next one instead of spinning on the last.
    pub(super) fn watch(&self) -> watch::Receiver<Option<ApprovalAsk>> {
        self.asked.clone()
    }

    /// Scopes (or re-scopes) the watcher to `session` once the tab's session is
    /// known, waking the watcher immediately so pending questions for that
    /// session are reported without waiting for the next heartbeat.
    pub(super) fn set_session(&self, session: Option<String>) {
        self.session.send_if_modified(|current| {
            if *current != session {
                *current = session.clone();
                true
            } else {
                false
            }
        });
    }
}

/// Reads this home's queue as `approval::ask` files it and answers as it is
/// decided, off the runtime's worker threads.
mod queue {
    use std::path::Path;

    use gents_session::plugin_approval as approval;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct Waiting {
        pub(super) id: String,
        pub(super) question: String,
    }

    /// Reads the oldest waiting question for `session`, marking this shell as
    /// listening only when `mark` is set: the mark itself is a write inside the
    /// watched folder, so a read that rewrote it would wake the watcher it was
    /// answering, forever. A read error is reported as none: the next change or
    /// heartbeat reads again.
    pub(super) fn read(home: &Path, session: Option<&str>, mark: bool) -> Option<Waiting> {
        if mark {
            if let Err(error) = approval::mark_listening(home) {
                tracing::warn!("voice approvals: {error}");
                return None;
            }
        }
        match approval::pending_requests(home) {
            Ok(requests) => requests
                .into_iter()
                .find(|request| is_mine(request, session))
                .map(|request| Waiting {
                    question: request.prompt(),
                    id: request.id,
                }),
            Err(error) => {
                tracing::warn!("voice approvals: {error}");
                None
            }
        }
    }

    /// Whether a queued question belongs to the session this conversation
    /// follows. An unscoped question belongs to every session; a session-scoped
    /// question belongs only to a conversation following that exact session.
    pub(super) fn is_mine(request: &approval::Request, session: Option<&str>) -> bool {
        match (request.session_id.as_deref(), session) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(asked), Some(mine)) => asked == mine,
        }
    }

    /// Answers `id` once, or denies it, refusing any question scoped to another
    /// session so a voice conversation never answers a foreign tab's prompt.
    pub(super) fn decide(
        home: &Path,
        id: &str,
        allow: bool,
        session: Option<&str>,
    ) -> anyhow::Result<()> {
        let requests = approval::pending_requests(home)?;
        let Some(request) = requests.iter().find(|request| request.id == id) else {
            anyhow::bail!("approval {id:?} is no longer waiting");
        };
        if !is_mine(request, session) {
            anyhow::bail!("approval {id:?} belongs to another session");
        }
        let answer = if allow {
            approval::Answer::Once
        } else {
            approval::Answer::Deny
        };
        approval::decide(home, id, answer)
    }
}

/// Watches `home`'s approval queue for `session` until the returned
/// `Approvals` is dropped.
pub(super) fn follow(home: &Path, session: Option<String>) -> Approvals {
    let (asked, questions) = watch::channel(None);
    let (session_tx, mut session_rx) = watch::channel(session);
    let home = home.to_path_buf();
    let task = nuclei::spawn(async move {
        let (changed, mut changes) = mpsc::channel(1);
        let watched = home.clone();
        let started = spawn_blocking(move || Wakener::start(&watched, changed)).await;
        let mut watcher = match started {
            Ok(watcher) => watcher,
            Err(error) => {
                tracing::warn!("voice approvals: {error}");
                return;
            }
        };
        let mut heartbeat = nuclei::time::interval(HEARTBEAT);
        heartbeat.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Skip);
        loop {
            // Only the heartbeat renews the listener mark; a read after a change
            // or session re-scope leaves the folder alone, so the read never
            // wakes its own watch.
            let mark = nuclei::select! {
                _ = heartbeat.tick() => true,
                Ok(()) = session_rx.changed() => false,
                Some(()) = changes.recv() => {
                    nuclei::time::sleep(COALESCE).await;
                    false
                }
            };
            let reading = home.clone();
            let mine = session_rx.borrow_and_update().clone();
            let waiting =
                spawn_blocking(move || queue::read(&reading, mine.as_deref(), mark)).await;
            let reattaching = home.clone();
            let reattached = spawn_blocking(move || {
                watcher.reattach(&reattaching)?;
                Ok::<_, anyhow::Error>(watcher)
            })
            .await;
            watcher = match reattached {
                Ok(watcher) => watcher,
                Err(error) => {
                    tracing::warn!("voice approvals: {error}");
                    return;
                }
            };
            let mut next = Some(waiting.map(|waiting| ApprovalAsk {
                id: waiting.id,
                question: waiting.question,
            }));
            asked.send_if_modified(|current| match next.take() {
                Some(next) if *current != next => {
                    *current = next;
                    true
                }
                _ => false,
            });
        }
    });
    Approvals {
        asked: questions,
        session: session_tx,
        _task: task,
    }
}

/// Answers the waiting approval `id`, once or denied, checking that it belongs
/// to `session`. The queue read and the write happen off the runtime's worker
/// threads, as the chat caller does.
pub(super) async fn decide(
    home: &Path,
    id: String,
    allow: bool,
    session: Option<String>,
) -> anyhow::Result<()> {
    let home = home.to_path_buf();
    spawn_blocking(move || queue::decide(&home, &id, allow, session.as_deref())).await
}

/// A filesystem watch over the approval queue, renewed as the queue is
/// replaced. Every method here blocks, so a caller runs it on the blocking pool.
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
                                // The listener mark lives beside the questions and is
                                // renewed on every read; watching it would make each
                                // read trigger the next, in a loop with no end.
                                path.file_name().and_then(std::ffi::OsStr::to_str)
                                    != Some(LISTENER_MARK)
                                    && watched
                                        .iter()
                                        .any(|queue| path.parent() == Some(queue.as_path()))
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
        assert_eq!(queue::read(home.path(), Some("session-1"), true), None);
        write_question(home.path(), "abc123");
        let waiting =
            queue::read(home.path(), Some("session-1"), true).expect("a question is waiting");
        assert_eq!(waiting.id, "abc123");
        assert!(
            waiting.question.contains("notes.txt"),
            "{}",
            waiting.question
        );
        assert!(approval::queue_dir(home.path()).join(".listening").exists());
    }

    /// A question asked from another tab is neither asked aloud nor answered
    /// by this conversation, which only reads its own session's (or unscoped
    /// questions). A new tab with no session yet never reads a foreign session's
    /// question.
    #[test]
    fn another_sessions_question_is_never_read_and_an_unscoped_one_is() {
        let home = tempfile::tempdir().unwrap();
        write_question_for(home.path(), "other1", Some("tab-b"), 1_000);
        assert_eq!(
            queue::read(home.path(), Some("tab-a"), false),
            None,
            "a question from another session is not this conversation's"
        );
        assert_eq!(
            queue::read(home.path(), None, false),
            None,
            "a new tab without a session yet must not read another session's question"
        );
        assert_eq!(
            queue::read(home.path(), Some("tab-b"), false).map(|waiting| waiting.id),
            Some("other1".to_owned())
        );
        write_question_for(home.path(), "mine1", None, 0);
        assert_eq!(
            queue::read(home.path(), Some("tab-b"), false).map(|waiting| waiting.id),
            Some("other1".to_owned()),
            "the oldest waiting question for the session is the one read"
        );
        assert_eq!(
            queue::read(home.path(), None, false).map(|waiting| waiting.id),
            Some("mine1".to_owned()),
            "an unscoped question is still read when no session is bound yet"
        );
        assert!(
            queue::decide(home.path(), "other1", true, Some("tab-a")).is_err(),
            "deciding another session's question must be refused"
        );
        assert!(
            queue::decide(home.path(), "other1", true, None).is_err(),
            "an unscoped tab must not decide another session's question"
        );
        assert_eq!(
            queue::read(home.path(), Some("tab-b"), false).map(|waiting| waiting.id),
            Some("other1".to_owned()),
            "the foreign question stays waiting after a refused decision"
        );
    }

    /// A new tab starts with `session = None` and binds its session once the
    /// first voice turn is sent; re-scoping the watcher must start reporting
    /// that session's questions while continuing to ignore other sessions.
    #[nuclei::test]
    async fn watcher_rescopes_once_the_tabs_session_is_known() {
        let home = tempfile::tempdir().unwrap();
        write_question_for(home.path(), "foreign1", Some("other-session"), 1_000);
        write_question_for(home.path(), "mine1", Some("new-tab-session"), 0);
        let approvals = follow(home.path(), None);
        let mut watching = approvals.watch();
        // With session = None, neither session-scoped question is reported.
        assert_eq!(*watching.borrow(), None);
        // Once the voice turn binds the tab's session, only its question appears.
        approvals.set_session(Some("new-tab-session".to_owned()));
        let reported = nuclei::time::timeout(
            std::time::Duration::from_secs(10),
            watching.wait_for(|now| now.as_ref().is_some_and(|ask| ask.id == "mine1")),
        )
        .await
        .expect("re-scoped session question is reported")
        .expect("the watch stays open");
        assert_eq!(reported.as_ref().map(|ask| ask.id.as_str()), Some("mine1"));
    }

    /// Reading is what the watcher reacts to, so a read after a change must not
    /// touch the folder: otherwise each read wakes the next, forever.
    #[test]
    fn a_read_after_a_change_leaves_the_listener_mark_alone() {
        let home = tempfile::tempdir().unwrap();
        let mark = approval::queue_dir(home.path()).join(".listening");
        write_question(home.path(), "abc123");
        queue::read(home.path(), Some("session-1"), true).expect("a question");
        // Pinned to the epoch, so any renewal of the mark shows at once.
        std::fs::File::options()
            .write(true)
            .open(&mark)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        queue::read(home.path(), Some("session-1"), false);
        assert_eq!(
            std::fs::metadata(&mark).unwrap().modified().unwrap(),
            std::time::UNIX_EPOCH,
            "a change-driven read renewed the mark it was answering"
        );
        queue::read(home.path(), Some("session-1"), true);
        assert!(
            std::fs::metadata(&mark).unwrap().modified().unwrap() > std::time::UNIX_EPOCH,
            "the heartbeat's read renews the mark"
        );
    }

    /// A question that arrives after one is waiting settles the old one before
    /// the new is asked, so the new one is never answered by words said to the
    /// old, and the conversation moves on rather than wedge on the first.
    #[nuclei::test]
    async fn a_replacing_question_settles_the_one_before_it_is_asked() {
        let home = tempfile::tempdir().unwrap();
        write_question(home.path(), "first1");
        let approvals = follow(home.path(), Some("session-1".to_owned()));
        let mut watching = approvals.watch();
        let waited = nuclei::time::timeout(
            std::time::Duration::from_secs(10),
            watching.wait_for(|now| now.is_some()),
        )
        .await
        .expect("a question is reported")
        .expect("the watch stays open");
        assert_eq!(waited.as_ref().map(|ask| ask.id.as_str()), Some("first1"));
        drop(waited);
        let (events, _) = nuclei::sync::mpsc::channel(4);
        let mut following = crate::commands::shell::voice::Following::new(
            "request".to_owned(),
            events,
            &rapidhash::RapidHashMap::default(),
        );
        let first = crate::commands::shell::voice::approval_changed(
            &mut following,
            watching.borrow().as_ref(),
        );
        assert_eq!(first.len(), 1, "the first question is asked");
        queue::decide(home.path(), "first1", false, Some("session-1")).unwrap();
        write_question(home.path(), "second");
        let reported = nuclei::time::timeout(
            std::time::Duration::from_secs(10),
            watching.wait_for(|now| now.as_ref().is_some_and(|ask| ask.id == "second")),
        )
        .await
        .expect("the next question is reported")
        .expect("the watch stays open");
        drop(reported);
        let next = crate::commands::shell::voice::approval_changed(
            &mut following,
            watching.borrow().as_ref(),
        );
        let told: Vec<String> = next
            .iter()
            .map(|event| match event {
                gents_voice::TurnEvent::Settled { id } => format!("settled {id}"),
                gents_voice::TurnEvent::Approval { id, .. } => format!("asked {id}"),
                _ => "other".to_owned(),
            })
            .collect();
        assert_eq!(
            told,
            ["settled first1", "asked second"],
            "the old is settled before the new is asked"
        );
    }

    #[test]
    fn a_no_denies_and_a_yes_allows_once() {
        for (id, allow, expected) in [("deny1", false, false), ("allow1", true, true)] {
            let home = tempfile::tempdir().unwrap();
            write_question(home.path(), id);
            queue::decide(home.path(), id, allow, Some("session-1")).unwrap();
            let decision = approval::queue_dir(home.path()).join(format!("{id}.decision"));
            let value: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&decision).unwrap()).unwrap();
            assert_eq!(value["allow"], expected, "{id}: {value}");
            assert_eq!(queue::read(home.path(), Some("session-1"), false), None);
        }
    }

    #[test]
    fn an_answer_is_refused_once_the_question_is_answered() {
        let home = tempfile::tempdir().unwrap();
        write_question(home.path(), "ghi789");
        queue::decide(home.path(), "ghi789", true, Some("session-1")).unwrap();
        assert!(queue::decide(home.path(), "ghi789", true, Some("session-1")).is_err());
    }

    fn write_question_for(home: &Path, id: &str, session: Option<&str>, age_ms: u64) {
        let folder = home.join("docs");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("notes.txt"), "notes").unwrap();
        let target = folder.canonicalize().unwrap().join("notes.txt");
        let request = approval::Request::new(
            "team/notes",
            &gents_documents::plugin_allowed::Resolved {
                target,
                is_dir: false,
            },
            gents_protocol::operations::pack::BindAccess::ReadWrite,
            session.map(str::to_owned),
        );
        let mut value = serde_json::to_value(&request).unwrap();
        value["id"] = id.into();
        if age_ms > 0 {
            let created = value["created_at_ms"].as_u64().unwrap();
            value["created_at_ms"] = created.saturating_sub(age_ms).into();
        }
        let queue = approval::queue_dir(home);
        std::fs::create_dir_all(&queue).unwrap();
        std::fs::write(
            queue.join(format!("{id}.json")),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }

    fn write_question(home: &Path, id: &str) {
        let folder = home.join("docs");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("notes.txt"), "notes").unwrap();
        let target = folder.canonicalize().unwrap().join("notes.txt");
        let request = approval::Request::new(
            "team/notes",
            &gents_documents::plugin_allowed::Resolved {
                target,
                is_dir: false,
            },
            gents_protocol::operations::pack::BindAccess::ReadWrite,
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
