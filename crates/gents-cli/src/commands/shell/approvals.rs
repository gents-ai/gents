use std::path::Path;

use gents_protocol::operations::pack::BindAccess;
use gents_session::plugin_approval::watch::{watch_queue, PromptSubscriptions, HEARTBEAT_INTERVAL};
use gents_session::plugin_approval::{self as approval, Request};
use gents_shell::source::ApprovalChoice;
use nuclei::sync::watch;
use nuclei::task::{spawn_blocking, Task};

/// What a voice conversation asks aloud.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ApprovalAsk {
    pub(super) id: String,
    pub(super) question: String,
}

/// This home's approval queue as the shell follows it: while it is held the
/// queue names a listener, so a call that needs approval waits for an answer
/// instead of being denied. Dropping it stops both.
pub(super) struct Approvals {
    waiting: watch::Receiver<Vec<Request>>,
    listening: PromptSubscriptions,
    /// Cancelled when dropped.
    task: Task<()>,
}

impl Approvals {
    /// The receiver the source loop holds, marked seen as it is read.
    pub(super) fn watch(&self) -> watch::Receiver<Vec<Request>> {
        self.waiting.clone()
    }

    /// Every waiting approval, oldest first.
    pub(super) fn waiting(&self) -> Vec<Request> {
        self.waiting.borrow().clone()
    }

    /// Stops following: once this answers, nothing started here still reads or
    /// writes the home.
    pub(super) async fn stop(self) {
        let Self {
            listening, task, ..
        } = self;
        spawn_blocking(move || drop(listening)).await;
        task.await;
    }
}

/// Follows `home`'s approval queue until the returned `Approvals` is dropped.
pub(super) fn follow(home: &Path) -> Approvals {
    let (told, waiting) = watch::channel(Vec::new());
    let mut listening = PromptSubscriptions::default();
    let activity = listening.changes();
    listening.subscribe("shell", "shell".to_owned());
    let task = nuclei::spawn(watch_queue(
        home.to_path_buf(),
        HEARTBEAT_INTERVAL,
        activity,
        move |_, requests| {
            if *told.borrow() != requests {
                let _ = told.send(requests);
            }
        },
    ));
    Approvals {
        waiting,
        listening,
        task,
    }
}

/// Resolves when the followed queue changes, or never while none is followed.
pub(super) async fn changed(watch: &mut Option<watch::Receiver<Vec<Request>>>) {
    if let Some(receiver) = watch {
        if receiver.changed().await.is_ok() {
            return;
        }
    }
    std::future::pending().await
}

/// The oldest of `waiting` a conversation in `session` asks aloud.
pub(super) fn aloud(waiting: &[Request], session: Option<&str>) -> Option<ApprovalAsk> {
    let mine = waiting.iter().find(|request| is_mine(request, session))?;
    Some(ApprovalAsk {
        id: mine.id.clone(),
        question: mine.prompt(),
    })
}

/// Whether a queued question belongs to the session a conversation follows. An
/// unscoped question belongs to every session; a session-scoped question
/// belongs only to a conversation following that exact session.
fn is_mine(request: &Request, session: Option<&str>) -> bool {
    match request.session_id.as_deref() {
        None => true,
        asked => asked == session,
    }
}

/// Originating identity for an approval shown outside its own conversation tab
/// (unscoped or closed-session), so the prompt never reuses misleading "this
/// agent" / "in this session" wording in an unrelated active conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PromptOrigin {
    pub(super) agent: Option<String>,
    pub(super) session: Option<String>,
}

/// The widest answer the shell offers for `request` beside allowing it once,
/// and what it covers: the narrowest the queue's owner remembers for it. A
/// file change has none, as its answer binds to that one change.
pub(super) fn always(request: &Request) -> Option<(approval::Answer, String)> {
    always_for(request, None)
}

/// Same as [`always`], naming the originating agent/session explicitly when
/// `origin` is supplied for an approval shown outside its own session tab.
pub(super) fn always_for(
    request: &Request,
    origin: Option<&PromptOrigin>,
) -> Option<(approval::Answer, String)> {
    let answers = request.answers();
    let offered = [
        approval::Answer::AlwaysInvocation,
        approval::Answer::AlwaysPath,
        approval::Answer::AlwaysFolder,
    ];
    let answer = offered.into_iter().find(|each| answers.contains(each))?;
    let workspace = request.binding().map(|binding| &binding.scope.workspace);
    let agent_label = origin
        .and_then(|o| o.agent.as_deref())
        .unwrap_or("this agent");
    let within = workspace.map(|key| {
        let session = match (&key.session_id, origin) {
            (Some(id), Some(o)) => {
                let label = o.session.as_deref().unwrap_or(id.as_str());
                format!(", in session {label}")
            }
            (Some(_), None) => ", in this session".to_owned(),
            (None, _) => String::new(),
        };
        (key.path.as_path(), session)
    });
    let covers = if let Some((folder, session)) =
        within.as_ref().filter(|_| request.command().is_some())
    {
        let folder = folder.display();
        format!("always: {agent_label} may run this exact command for {folder}{session}")
    } else {
        let file = request.filesystem()?;
        let verb = match file.access {
            BindAccess::Read => "read",
            BindAccess::ReadWrite => "read and write",
        };
        let target = match answer {
            approval::Answer::AlwaysFolder => format!("everything in {}", file.folder.display()),
            _ => file.path.display().to_string(),
        };
        match within {
            Some((folder, session)) => {
                let folder = folder.display();
                format!(
                    "always: plugins {agent_label} runs for {folder} may {verb} {target}{session}"
                )
            }
            None => format!("always: every plugin on this computer may {verb} {target}"),
        }
    };
    Some((answer, covers))
}

/// Answers the waiting approval `id` as the person picked on its panel.
pub(super) async fn answer(home: &Path, id: String, choice: ApprovalChoice) -> anyhow::Result<()> {
    let home = home.to_path_buf();
    spawn_blocking(move || {
        let request = waiting(&home, &id)?;
        let answer = match choice {
            ApprovalChoice::Allow => approval::Answer::Once,
            ApprovalChoice::Deny => approval::Answer::Deny,
            ApprovalChoice::Always => match always(&request) {
                Some((answer, _)) => answer,
                None => anyhow::bail!("this approval can only be allowed once or denied"),
            },
        };
        approval::decide(&home, &id, answer)
    })
    .await
}

/// Answers the waiting approval `id`, once or denied, refusing one scoped to
/// another session than the conversation's, so words said in one tab never
/// answer another's question.
pub(super) async fn decide(
    home: &Path,
    id: String,
    allow: bool,
    session: Option<String>,
) -> anyhow::Result<()> {
    let home = home.to_path_buf();
    spawn_blocking(move || {
        let request = waiting(&home, &id)?;
        anyhow::ensure!(
            is_mine(&request, session.as_deref()),
            "approval {id:?} belongs to another session"
        );
        let answer = match allow {
            true => approval::Answer::Once,
            false => approval::Answer::Deny,
        };
        approval::decide(&home, &id, answer)
    })
    .await
}

fn waiting(home: &Path, id: &str) -> anyhow::Result<Request> {
    let requests = approval::pending_requests(home)?;
    let request = requests.into_iter().find(|request| request.id == id);
    request.ok_or_else(|| {
        anyhow::anyhow!("this approval no longer waits: it was answered elsewhere or timed out")
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    fn asked(home: &Path, session: Option<&str>) -> Option<String> {
        let waiting = approval::pending_requests(home).unwrap();
        aloud(&waiting, session).map(|ask| ask.id)
    }

    /// A question asked from another tab is neither asked aloud nor answered
    /// by this conversation, which only reads its own session's and unscoped
    /// questions. A new tab with no session yet never reads a foreign
    /// session's question.
    #[nuclei::test]
    async fn another_sessions_question_is_never_read_and_an_unscoped_one_is() {
        let home = tempfile::tempdir().unwrap();
        write_question_for(home.path(), "other1", Some("tab-b"), 1_000);
        assert_eq!(asked(home.path(), Some("tab-a")), None);
        assert_eq!(asked(home.path(), None), None);
        assert_eq!(asked(home.path(), Some("tab-b")).as_deref(), Some("other1"));
        write_question_for(home.path(), "mine1", None, 0);
        assert_eq!(
            asked(home.path(), Some("tab-b")).as_deref(),
            Some("other1"),
            "the oldest waiting question for the session is the one read"
        );
        assert_eq!(
            asked(home.path(), None).as_deref(),
            Some("mine1"),
            "an unscoped question is still read when no session is bound yet"
        );
        for session in [Some("tab-a".to_owned()), None] {
            let refused = decide(home.path(), "other1".to_owned(), true, session).await;
            assert!(
                refused.is_err(),
                "another session's question is not decided"
            );
        }
        assert_eq!(
            asked(home.path(), Some("tab-b")).as_deref(),
            Some("other1"),
            "the foreign question stays waiting after a refused decision"
        );
    }

    /// A question that arrives after one is waiting settles the old one before
    /// the new is asked, so the new one is never answered by words said to the
    /// old, and the conversation moves on rather than wedge on the first.
    #[nuclei::test]
    async fn a_replacing_question_settles_the_one_before_it_is_asked() {
        let home = tempfile::tempdir().unwrap();
        write_question_for(home.path(), "first1", Some("session-1"), 0);
        let approvals = follow(home.path());
        let mut watching = approvals.watch();
        let first = |now: &Vec<Request>| now.iter().any(|request| request.id == "first1");
        drop(shown(&mut watching, first).await);
        let (events, _) = nuclei::sync::mpsc::channel(4);
        let mut following = crate::commands::shell::voice::Following::new(
            "request".to_owned(),
            events,
            &rapidhash::RapidHashMap::default(),
        );
        let mut heard = |waiting: Vec<Request>| {
            let ask = aloud(&waiting, Some("session-1"));
            crate::commands::shell::voice::approval_changed(&mut following, ask.as_ref())
        };
        assert_eq!(heard(approvals.waiting()).len(), 1, "the first is asked");
        let session = Some("session-1".to_owned());
        decide(home.path(), "first1".to_owned(), false, session)
            .await
            .unwrap();
        write_question_for(home.path(), "second", Some("session-1"), 0);
        let second = |now: &Vec<Request>| {
            now.first().is_some_and(|request| request.id == "second") && now.len() == 1
        };
        drop(shown(&mut watching, second).await);
        let told: Vec<String> = heard(approvals.waiting())
            .iter()
            .map(|event| match event {
                gents_voice::TurnEvent::Settled { id } => format!("settled {id}"),
                gents_voice::TurnEvent::Approval { id, .. } => format!("asked {id}"),
                _ => "other".to_owned(),
            })
            .collect();
        assert_eq!(told, ["settled first1", "asked second"]);
    }

    pub(in super::super) async fn shown(
        watching: &mut watch::Receiver<Vec<Request>>,
        when: impl FnMut(&Vec<Request>) -> bool,
    ) -> Vec<Request> {
        let ceiling = gents_store::test_support::STALL_CEILING;
        let shown = nuclei::time::timeout(ceiling, watching.wait_for(when)).await;
        shown
            .expect("the queue stalled")
            .expect("the watch stays open")
            .clone()
    }

    #[nuclei::test]
    async fn a_no_denies_and_a_yes_allows_once() {
        for (id, allow) in [("deny1", false), ("allow1", true)] {
            let home = tempfile::tempdir().unwrap();
            write_question_for(home.path(), id, Some("session-1"), 0);
            let session = Some("session-1".to_owned());
            decide(home.path(), id.to_owned(), allow, session.clone())
                .await
                .unwrap();
            let decision = approval::queue_dir(home.path()).join(format!("{id}.decision"));
            let value: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&decision).unwrap()).unwrap();
            assert_eq!(value["allow"], allow, "{id}: {value}");
            assert_eq!(asked(home.path(), Some("session-1")), None);
            let again = decide(home.path(), id.to_owned(), true, session).await;
            assert!(again.is_err(), "an answered question is not answered again");
        }
    }

    #[test]
    fn always_says_what_it_covers() {
        let home = tempfile::tempdir().unwrap();
        write_question_for(home.path(), "ask1", Some("session-1"), 0);
        let request = approval::pending_requests(home.path()).unwrap().remove(0);
        let docs = home.path().canonicalize().unwrap().join("docs");
        let (answer, covers) = always(&request).unwrap();
        assert_eq!(answer, approval::Answer::AlwaysPath);
        assert_eq!(
            covers,
            format!(
                "always: every plugin on this computer may read and write {}",
                docs.join("notes.txt").display()
            )
        );
    }

    pub(in super::super) fn write_question_for(
        home: &Path,
        id: &str,
        session: Option<&str>,
        age_ms: u64,
    ) {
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
}
