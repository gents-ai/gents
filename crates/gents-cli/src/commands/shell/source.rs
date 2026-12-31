use std::collections::BTreeSet;
use std::future::Future;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use edge::Edge as Handle;
use gents_observe::client_file_review::tool_file_changes_on;
use gents_observe::client_inference::{load_inference_setup_state, AgentView};
use gents_observe::client_projection::canonical_output::CanonicalLiveText;
use gents_observe::client_projection::observe::{
    change_subscription, requeue, reread, retry, settle_collection_reload, settle_node_reload,
    snapshot_retry_delay, CollectionSettlement, ObservedStore, ObservedStores, Requeue, Reread,
    Retry, Settlement, StoreReadFence,
};
use gents_observe::client_projection::query::{
    load_active_node_snapshot_keeping_sessions, load_active_node_snapshot_on, load_partial_read_on,
    load_session_compaction_entries_on, load_session_live_text_on,
    load_session_transcript_window_on, PartialRead, TranscriptWindow,
};
use gents_observe::client_projection::store::ClientStore;
use gents_protocol::node_readiness::{
    AgentReadinessState, AgentReadinessUnavailableReason, NodeReadinessSnapshot,
};
use gents_protocol::operations::question::{QuestionListInput, QuestionListScope, QuestionView};
use gents_protocol::operations::request::{
    DeliveryChoice, MessageSendInput, RequestInterruptInput, RequestReceipt,
};
use gents_protocol::operations::session::{SessionArchiveInput, SessionRef};
use gents_protocol::request_input::{RequestAttachment, RequestInput};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;
use gents_protocol::session::{AgentSession, SessionScope};
use gents_session::plugin_approval::Request;
use gents_session::request::lifecycle::{removed_by_author, PendingQueueSnapshot};
use gents_session::session::attachments::read_attachment;
use gents_session::views::requests::RequestRows;
use gents_session::views::transcript::Scope;
use gents_shell::app::transcript::ChatLine;
use gents_shell::sample::{MenuId, Opens, RunState, Running, Tone};
use gents_shell::source::{
    Agent, ApprovalChoice, BackgroundCall, Change, Connection, Doc, Ending, FormRef, FormValues,
    Image, Input, Intent, Job, MenuAct, NodeAct, NodeRef, PackAct, Prefs, Prompt, QueueChange,
    Queued, Readiness, SavedAccount, Session, SharingAct, Skill, Update,
};
use gents_store::config_client::agent_session::load_agent_session_owner;
use gents_store::config_client::{
    ConfigAccess, ConfigClientError, GraphqlSubscription, SubscriptionEnd,
};
use gents_store::runtime_status::{takes_files, FilesRefused};
use nuclei::sync::mpsc;
use nuclei::sync::CancellationToken;
use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use serde_json::Value;

use super::approvals::{self, Approvals};
use super::sections::{self, new_id};
use super::tree::git_changes;
use super::voice::{self, Following, ShellAgent, Speaking, Turns, VoiceCall};
use super::work::{self, Work};
use super::{
    bang, forms, git, image, items, menus, nodes, packs, prefs, queue, setup, sharing, usage,
};
use crate::commands::accounts::account_rows;
use crate::commands::config::crud::{query_collection_sorted, SKILL_SPEC};
use crate::commands::question;
use gents_session::session::caused::{load_caused_sessions_as, CausedSession};

/// What the shell opens with. `work` is why the shell has no runtime when it is `Err`.
pub(super) struct Opening {
    /// The node this run is on.
    pub(super) node: NodeRef,
    /// This computer's node, from its setup: the Nodes menu's first row.
    pub(super) local: NodeRef,
    pub(super) agent: Option<String>,
    pub(super) prompt: Option<String>,
    /// `gents --continue`'s session, which `agent` then names the agent of.
    pub(super) session: Option<String>,
    /// The Engineer DID when this shell was opened with `gents --yolo`; turns
    /// sent to it carry `unrestricted_run: true` for this run only.
    pub(super) unrestricted_agent: Option<String>,
    pub(super) work: Result<Work, String>,
    pub(super) home: PathBuf,
    /// Where the Working Tree and the branch are read: the folder the agent works in, else the
    /// home's tool root, else the start folder.
    pub(super) tree: Option<PathBuf>,
    /// The start folder when it lies inside the tool root, which messages then name.
    pub(super) launch: Option<String>,
    /// The `!` commands running, which the shell ends as it closes, across node switches.
    pub(super) groups: bang::Groups,
}

/// Feeds the shell from this home's runtime over its signed GraphQL endpoint. A given
/// `agent` or `prompt` follows the agents.
///
/// Each intent is answered before the next change is read. The shell drops a tab's updates
/// until `Started` binds its session, and `Opened` replaces a tab's lines, so both must reach
/// it before any change read while their reads were out.
///
/// Answers the node a switch names once everything this run started has ended; `None` once
/// the shell closes and `Groups::end_all`, which its caller runs beside it, has ended the `!`
/// commands.
pub(super) async fn run(
    opening: Opening,
    intents: &mut mpsc::UnboundedReceiver<Intent>,
    updates: Sender<Input>,
    runtime: Handle,
) -> Option<NodeRef> {
    let Opening {
        node,
        local,
        agent,
        prompt,
        session,
        unrestricted_agent,
        work,
        home,
        tree,
        launch,
        groups,
    } = opening;
    let (watching, mut watched) = mpsc::unbounded_channel();
    let principal = node.did.clone();
    let mut source = Source::new(updates, work, home, runtime.clone(), watching, principal);
    let (voice_calls, mut voice_called) = mpsc::unbounded_channel();
    source.voice_calls = voice_calls;
    source.node = node;
    source.local = local;
    source.tree = tree;
    source.launch = launch;
    source.groups = groups;
    source.unrestricted_agent = unrestricted_agent;
    let work = match source.work.clone() {
        Ok(work) => work,
        Err(off) => return source.lost_until_switch(no_runtime(&off), intents).await,
    };
    let AgentsRead { changes, read } = read_agents(work.clone(), &source.principal, true).await;
    let read = match read {
        Ok(read) => read,
        Err(error) => return source.lost_until_switch(no_runtime(&error), intents).await,
    };
    source.readiness_watched(changes);
    // `Begin` or `Continue` must reach the shell before a send the user makes once the agents
    // are known. Both go through one queue, so it is told before the sweep awaits anything.
    source.continued.clone_from(&session);
    source.begin = match session {
        Some(session) => Some(Update::Continue { session, agent }),
        None if agent.is_some() || prompt.is_some() => Some(Update::Begin { agent, prompt }),
        None => None,
    };
    // A tab that opens on another agent than the default says why, unless one was asked for.
    let elsewhere = read.unready.clone().filter(|_| source.begin.is_none());
    source.take_agents(read);
    if let Some(why) = elsewhere.filter(|_| !source.shown_agents.is_empty()) {
        source.tell(Update::Notice(why));
    }
    // Read beside startup, never ahead of it: git may hang for its timeout. Once only, so a
    // checkout during the session shows at the next start.
    if let Some(tree) = source.tree.clone() {
        let updates = source.updates.clone();
        source.spawn(async move {
            if let Some(branch) = git::branch(&tree).await {
                let _ = updates.send(Input::Runtime(Update::Branch(branch)));
            }
        });
    }
    // The node replays nothing, so the feed is open before the first read.
    let mut failed = None;
    let subscribed = nuclei::time::Instant::now();
    for collection in CHAT {
        let document = change_subscription(collection, Some(&source.principal));
        let changes = watch(&work, &document, true).await;
        if let Some(error) = source.chat_watched(collection, changes, subscribed) {
            failed.get_or_insert(error);
        }
    }
    if let Some(error) = failed {
        source.tell(Update::Notice(chat_not_live(&error)));
    }
    let (settled, error) = read_node(&work.access(), &source.principal, &source.store).await;
    source.node_settled(settled, error);
    source.listed = items::sessions(&source.store.snapshot(), &source.principal, today());
    source.tell(Update::Sessions(source.listed.clone()));
    let asked = read_asked(work.clone(), source.principal.clone(), true).await;
    source.asked(asked);
    source.reread_work();
    // The queue is this home's own files, so only this computer's node reads its answers, and
    // following it creates its folders, which must not bring back a home that is gone.
    let home = source.home.clone();
    if source.node.local && nuclei::task::spawn_blocking(move || home.is_dir()).await {
        source.approvals = Some(approvals::follow(&source.home));
    }
    // Held for the run's life: only `changed` marks a change seen, so one that arrives while an
    // intent is handled is told on the next pass.
    let mut approval_watch = source.approvals.as_ref().map(|approvals| approvals.watch());
    let mut lost = None;
    let next = loop {
        nuclei::select! {
            intent = intents.recv() => match intent {
                Some(intent) => if let Some(node) = source.take(intent).await {
                    break Some(node);
                },
                None => break None,
            },
            Some(call) = voice_called.recv() => source.voice_call(call).await,
            _ = approvals::changed(&mut approval_watch) => source.tell_prompts(),
            Some(event) = watched.recv() => match event {
                Watched::Ended(Feed::Chat(_), error) => {
                    lost = Some(closed(error));
                    break None;
                }
                event => source.watched(event),
            },
        }
        source.follow_approvals();
    };
    // The feeds end once nothing reads them, and a waiting sign-in once cancelled; the rest
    // end with their reads.
    drop(watched);
    source.stop_voice();
    if let Some(approvals) = source.approvals.take() {
        approvals.stop().await;
    }
    if let Some(waiting) = source.signing_in.take() {
        waiting.cancel();
    }
    if let Some(why) = lost {
        return source.lost_until_switch(why, intents).await;
    }
    source.leave_shells(next.is_some());
    source.tasks.close();
    let _ = source.tasks.drain(std::time::Duration::MAX).await;
    next
}

/// The node's agents, and its enabled ones with their readiness, as the shell lists them.
struct Runnable {
    views: Vec<AgentView>,
    agents: Vec<Agent>,
    /// Why the node's default agent cannot run, while it cannot.
    unready: Option<String>,
}

async fn runnable(access: &ConfigAccess, node: &str) -> Result<Runnable, String> {
    let setup = load_inference_setup_state(access, node).await;
    let setup = setup.map_err(|error| format!("{error:#}"))?;
    let views = setup.agents;
    let readiness = crate::commands::start::node_readiness(access, node).await;
    let readiness = readiness.map_err(|error| format!("{error:#}"))?;
    let unready = unready(&views, readiness.as_ref());
    // A node whose request router failed runs no agent until it restarts, whatever its
    // entries say.
    let readiness = readiness.filter(|snapshot| !snapshot.router_failed);
    let entries = readiness
        .map(|snapshot| snapshot.agents)
        .unwrap_or_default();
    let agents = items::agents(&views, &entries, &setup.inference_backends);
    Ok(Runnable {
        views,
        agents,
        unready,
    })
}

/// Why the node's default agent cannot run, in one line, from the reason its runtime
/// published; nothing once it can. The Setup layer and the Accounts menu connect a model.
pub(super) fn unready(
    views: &[AgentView],
    readiness: Option<&NodeReadinessSnapshot>,
) -> Option<String> {
    use AgentReadinessUnavailableReason::BackendTemporarilyUnavailable as Unreachable;
    if readiness.is_some_and(|snapshot| snapshot.router_failed) {
        return Some(crate::commands::start::ROUTER_FAILED_LINE.to_string());
    }
    let default = match readiness {
        Some(snapshot) => views
            .iter()
            .find(|view| view.agent_did == snapshot.default_agent_did),
        None => views.iter().find(|view| view.is_default),
    };
    let published = readiness.zip(default).and_then(|(snapshot, default)| {
        let entries = snapshot.agents.iter();
        entries
            .into_iter()
            .find(|entry| entry.agent_did == default.agent_did)
    });
    if published.is_some_and(|entry| entry.state == AgentReadinessState::Ready) {
        return None;
    }
    let name = default.map_or_else(|| "The default agent".to_string(), items::agent_name);
    Some(match published.and_then(|entry| entry.reason) {
        Some(Unreachable) => format!(
            "{name}'s model cannot be reached, so it cannot answer. Start it, or add a provider."
        ),
        Some(reason) if crate::commands::start::wants_a_model(reason) => format!(
            "No model is connected yet, so {name} cannot answer. Add a provider to connect one."
        ),
        Some(reason) => format!("{name} cannot answer yet: {}.", reason.public_message()),
        None => format!("{name} cannot answer yet."),
    })
}

/// One read of the agents that can run, done off the chat loop.
struct AgentsRead {
    /// The readiness subscription it opened first, when the source was not live.
    changes: Option<Result<Changes, String>>,
    read: Result<Runnable, String>,
}

/// A runtime publishes which agents can run a little after their configuration changes, so
/// its readiness is watched as the chat's documents are: each event is a hint to read again.
async fn read_agents(work: Work, node: &str, subscribe: bool) -> AgentsRead {
    let document = change_subscription("NodeReadiness", Some(node));
    let changes = watch(&work, &document, subscribe).await;
    let read = runnable(&work.access(), node).await;
    AgentsRead { changes, read }
}

/// A source made without an Opening stays on this computer, whose node it learns from none.
fn this_computer() -> NodeRef {
    NodeRef {
        did: String::new(),
        name: String::new(),
        local: true,
    }
}

/// The status bar clips on the right, so the next step leads and the detail ends.
fn no_runtime(why: &str) -> String {
    format!("no runtime: check `gents status`, then reopen the shell ({why})")
}

fn today() -> chrono::NaiveDate {
    Local::now().date_naive()
}

/// The tool calls that are plugin jobs or background calls. Each event is only a hint to
/// reread: the node drops events when a subscriber falls behind, and a delete reads like an
/// update.
pub(super) const WATCHED: &str = r#"subscription { AgentToolCall(filter: { _or: [{ has_job_pin: { _eq: true } }, { await_mode: { _eq: "background" } }] }) { _docID } }"#;

/// Any change to a core question. Each event is only a hint to reread.
pub(super) const QUESTIONS_WATCHED: &str = r#"subscription { Question { _docID } }"#;

/// The most open core questions put to the reader that the prompts show, newest first.
const QUESTIONS_READ: u64 = 200;

/// How long a chat read rests before the next one the changes since it asked for: as long as it
/// took, within these, so a session that changes all the time is not read back to back.
const CHAT_REST: Duration = Duration::from_millis(250);
const CHAT_REST_MAX: Duration = Duration::from_secs(2);

/// A chat feed renews its bearer without a read, but every this many renewals it is renewed with
/// one, every five minutes at the default lifetime: the node drops events when a subscriber
/// falls behind, and only a read finds what a dropped one named.
const RENEWALS_PER_READ: u32 = 10;
/// How long a replaced feed is still heard: what the node sent it before the replacement opened
/// may still be on its way.
const REPLACED_FEED_HEARD: Duration = Duration::from_secs(1);

/// The node's documents the open sessions show, each watched as the desktop watches them: an
/// event is only a hint to reread.
pub(super) const CHAT: [&str; 6] = [
    "AgentRequest",
    "AgentSession",
    "AgentMessage",
    "AgentToolCall",
    "AgentOutputSegment",
    "InferenceCall",
];

/// What a change to `collection` on `node` makes stale: a request's or a session's `change`
/// the scopes it names, which hold the list, the running turns and the subagents, or the whole
/// node when it names none or the feed was renewed; messages and tool calls the transcripts, and
/// inference calls the context meter and served targets, each of the sessions the `change`
/// names. A running turn's live text is read when its session or the sessions changed.
fn stale(node: &str, collection: &str, change: Option<&Value>) -> Stale {
    let of_sessions = |stale: Stale| match named_sessions(collection, change) {
        Some(named) => Stale {
            touched: named.into_iter().map(str::to_owned).collect(),
            ..stale
        },
        None => Stale {
            all_touched: true,
            ..stale
        },
    };
    match collection {
        "AgentRequest" | "AgentSession" => {
            match change.map(|change| reread(node, collection, change)) {
                Some(Ok(Reread::Partial(scopes))) => Stale {
                    scopes,
                    ..Default::default()
                },
                _ => Stale {
                    node: true,
                    ..Default::default()
                },
            }
        }
        "AgentMessage" => of_sessions(Stale {
            transcripts: true,
            ..Default::default()
        }),
        "AgentToolCall" => of_sessions(Stale {
            transcripts: true,
            activities: true,
            ..Default::default()
        }),
        "InferenceCall" => of_sessions(Stale {
            transcripts: true,
            context: true,
            ..Default::default()
        }),
        "AgentOutputSegment" => of_sessions(Stale::default()),
        _ => Stale::default(),
    }
}

/// The sessions of the documents `change` to `collection` names, `None` when one cannot be told.
fn named_sessions<'a>(collection: &str, change: Option<&'a Value>) -> Option<Vec<&'a str>> {
    let rows = change?.get("data")?.get(collection)?.as_array()?;
    let sessions = rows.iter().map(|row| row["session_id"].as_str());
    sessions
        .map(|session| session.filter(|id| !id.is_empty()))
        .collect()
}

#[derive(Clone, Default)]
struct Stale {
    /// The whole node, whose read takes every scope with it.
    node: bool,
    scopes: PartialRead,
    transcripts: bool,
    activities: bool,
    context: bool,
    /// The sessions whose messages, tool calls, segments or model calls changed.
    touched: RapidHashSet<String>,
    /// A change named no session, or a feed was renewed: every session counts as touched.
    all_touched: bool,
}

impl Stale {
    fn and(mut self, other: Stale) -> Stale {
        self.node |= other.node;
        self.scopes.extend(other.scopes);
        self.transcripts |= other.transcripts;
        self.activities |= other.activities;
        self.context |= other.context;
        self.touched.extend(other.touched);
        self.all_touched |= other.all_touched;
        self
    }

    fn touches(&self, session: &str) -> bool {
        self.all_touched || self.touched.contains(session)
    }

    /// Whether `session`, or a subagent of it in `children`, is among what changed.
    fn names(&self, session: &str, children: &[SessionScope]) -> bool {
        let child_touched = || children.iter().any(|child| self.touches(&child.session_id));
        self.touches(session) || self.activities && child_touched()
    }

    /// Whether anything read for the open session `asked` may have changed.
    fn concerns(&self, asked: &Asking) -> bool {
        self.sessions() || self.names(&asked.session, &asked.children)
    }

    /// Whether the sessions, the running turns and the subagents are read.
    fn sessions(&self) -> bool {
        self.node || !self.scopes.is_empty()
    }

    fn activities(&self) -> bool {
        self.activities || self.sessions()
    }
}

type Changes = GraphqlSubscription;

/// What a subscription watches: the work views' tool calls, the core questions, the node's
/// readiness, or one of the chat's collections.
#[derive(Clone, Copy)]
enum Feed {
    Work,
    Questions,
    Readiness,
    Chat(&'static str),
}

enum Watched {
    /// With the change the feed delivered.
    Changed(Feed, Value),
    /// With the error, when the stream broke rather than closed.
    Ended(Feed, Option<String>),
    /// The subscription's bearer is due for renewal: subscribe again and reread.
    Renew(Feed),
    /// A chat feed was renewed without a read.
    Renewed,
    Read(Box<Read>),
    Asked(Box<Asked>),
    /// The sent replies' requests as read again.
    Replied(Vec<AgentRequestRow>),
    Chatted(Box<ChatRead>),
    /// The requests the shell sent whose end was not read yet, as read again.
    Unended(Result<Vec<AgentRequestRow>, String>),
    /// The back-off after a failed read of the node is over: read it again.
    NodeDue,
    /// The rest after a chat read is over: read what changed since.
    ChatDue,
    Tree(Result<Vec<Change>, String>),
    /// A sign-in's answer, with the token `CancelSignIn` cancels for it.
    SignedIn(CancellationToken, Result<SavedAccount, String>),
    /// A pack change succeeded, so Packs is read again with the search shown by then.
    PackChanged,
    /// A setup, menu or form action ended that may change which agents can run.
    Configured,
    /// The numbered hands-free conversation ended, stopped or on its own.
    VoiceEnded(u64),
    Agents(Box<AgentsRead>),
}

/// One reread of the work views, done off the chat loop.
struct Read {
    /// The subscription it opened first, when the source was not live.
    changes: Option<Result<Changes, String>>,
    jobs: Result<Vec<Job>, String>,
    background: Result<Vec<BackgroundCall>, String>,
    at: DateTime<Local>,
}

/// One reread of the open core questions put to the reader, done off the chat loop.
struct Asked {
    question_changes: Option<Result<Changes, String>>,
    questions: Result<Vec<QuestionView>, String>,
}

/// The node replays nothing, so a change between a read and the subscription opened after it
/// would be lost: each read subscribes first when asked.
async fn watch(work: &Work, document: &str, subscribe: bool) -> Option<Result<Changes, String>> {
    let changes = match subscribe {
        true => work.access().subscribe(document).await,
        false => return None,
    };
    Some(changes.map_err(|error| format!("{error:#}")))
}

/// The jobs of `sessions` only, and every background call.
async fn read_work(work: Work, subscribe: bool, sessions: Vec<String>) -> Read {
    let changes = watch(&work, WATCHED, subscribe).await;
    let at = Local::now();
    let access = work.access();
    let jobs = work::jobs(&access, &sessions)
        .await
        .map(|views| views.iter().map(work::job).collect())
        .map_err(|error| error.to_string());
    let background = work::background(&access)
        .await
        .map(|rows| rows.iter().map(work::background_call).collect())
        .map_err(|error| format!("{error:#}"));
    Read {
        changes,
        jobs,
        background,
        at,
    }
}

/// A view's last good rows, when they were read, and whether the latest read failed.
struct Shown<T> {
    rows: Vec<T>,
    read: Option<DateTime<Local>>,
    failed: bool,
}

impl<T> Shown<T> {
    fn new() -> Self {
        Shown {
            rows: Vec::new(),
            read: None,
            failed: false,
        }
    }

    /// A failed read keeps the last good rows, and returns its error.
    fn take(&mut self, read: Result<Vec<T>, String>, at: DateTime<Local>) -> Option<String> {
        match read {
            Ok(rows) => {
                (self.rows, self.read, self.failed) = (rows, Some(at), false);
                None
            }
            Err(error) => {
                self.failed = true;
                Some(error)
            }
        }
    }
}

/// Ends when the source does, which drops the subscription and its connection.
async fn forward(mut changes: Changes, feed: Feed, watching: mpsc::UnboundedSender<Watched>) {
    loop {
        nuclei::select! {
            received = changes.recv() => if !heard(&changes, received, feed, &watching) {
                return;
            },
            () = watching.closed() => return,
        }
    }
}

/// Tells what a feed's stream gave; false once it is over.
fn heard(
    changes: &Changes,
    received: std::result::Result<Option<Value>, ConfigClientError>,
    feed: Feed,
    watching: &mpsc::UnboundedSender<Watched>,
) -> bool {
    let told = match received {
        Ok(Some(change)) => {
            let _ = watching.send(Watched::Changed(feed, change));
            return true;
        }
        Ok(None) if changes.end() == Some(SubscriptionEnd::RenewalDue) => Watched::Renew(feed),
        Ok(None) => Watched::Ended(feed, None),
        Err(error) => Watched::Ended(feed, Some(format!("{error:#}"))),
    };
    let _ = watching.send(told);
    false
}

/// [`forward`] for a chat feed. At its renewal the replacement opens while the old stream still
/// delivers, as the desktop's observer renews its set, so nothing goes unheard and nothing is
/// read again: a renewal that read would read the whole node, every session, twice a minute.
/// A replacement that fails leaves the old stream, which the node ends at its bearer's expiry
/// and which is then renewed with a read. The renewal is due a period after `opened`, when the
/// stream was asked for, not after the read that opened it landed.
async fn forward_chat(
    work: Work,
    runtime: Handle,
    node: String,
    collection: &'static str,
    mut changes: Changes,
    mut opened: nuclei::time::Instant,
    watching: mpsc::UnboundedSender<Watched>,
) {
    let feed = Feed::Chat(collection);
    let document = change_subscription(collection, Some(&node));
    let mut renewals = 0;
    while let Some(period) = changes.take_renewal() {
        renewals += 1;
        let due = opened + period;
        let replacement = async {
            nuclei::time::sleep_until(due).await;
            match renewals < RENEWALS_PER_READ {
                true => {
                    opened = nuclei::time::Instant::now();
                    Some(work.access().subscribe(&document).await)
                }
                false => None,
            }
        };
        let mut replacement = std::pin::pin!(replacement);
        let replacement = loop {
            nuclei::select! {
                received = changes.recv() => if !heard(&changes, received, feed, &watching) {
                    return;
                },
                replacement = &mut replacement => break replacement,
                () = watching.closed() => return,
            }
        };
        match replacement {
            Some(Ok(next)) => {
                let _ = watching.send(Watched::Renewed);
                let mut replaced = std::mem::replace(&mut changes, next);
                let watching = watching.clone();
                runtime.spawn(async move {
                    let heard = async {
                        while let Ok(Some(change)) = replaced.recv().await {
                            let _ = watching.send(Watched::Changed(feed, change));
                        }
                    };
                    let _ = nuclei::time::timeout(REPLACED_FEED_HEARD, heard).await;
                });
            }
            Some(Err(_)) => break,
            None => {
                let _ = watching.send(Watched::Renew(feed));
                return;
            }
        }
    }
    forward(changes, feed, watching).await;
}

fn not_live(error: &str) -> String {
    format!("jobs are not live: show the Workflows view to read them again ({error})")
}

fn prompts_not_live(error: Option<&str>) -> String {
    match error {
        Some(error) => format!("questions are not live ({error})"),
        None => "questions are not live".to_string(),
    }
}

async fn read_requests(
    access: &ConfigAccess,
    docs: &[String],
) -> anyhow::Result<Vec<AgentRequestRow>> {
    use gents_protocol::document_query::{
        fields::agent_request as fields, Filter, Query, Selection,
    };
    let selection = Selection::doc_id()
        .field(fields::REQUEST_ID)
        .field(fields::LIFECYCLE_STATE)
        .field(fields::FAILURE_REASON);
    let query = Query::select(selection)
        .filter(Filter::any_of(
            fields::DOC_ID,
            docs.iter().map(String::as_str),
        ))
        .render();
    let response = access.read(&query).await?;
    Ok(serde_json::from_value(
        response["data"]["AgentRequest"].clone(),
    )?)
}

/// Subscribes to `Question` changes before listing open questions put to the reader.
async fn read_asked(work: Work, node: String, subscribe: bool) -> Asked {
    let question_changes = watch(&work, QUESTIONS_WATCHED, subscribe).await;
    let access = work.access();
    let input = QuestionListInput {
        node_did: node,
        scope: QuestionListScope::Open,
        session_id: None,
        limit: QUESTIONS_READ,
    };
    let questions = gents_session::operations::question::list(&access, &input)
        .await
        .map_err(|error| format!("{:#}", question::failure(error)));
    Asked {
        question_changes,
        questions,
    }
}

/// Each native file edit's recorded changes, by its tool call: `None` once read and found
/// unrecorded. A recorded edit never changes, so each is read once.
type Edits = RapidHashMap<String, Option<Vec<Change>>>;

/// One reread of the open sessions, done off the chat loop.
struct ChatRead {
    /// The chat subscriptions it opened first, those that were not live.
    changes: Vec<(&'static str, Option<Result<Changes, String>>)>,
    /// When it asked for them.
    subscribed: nuclei::time::Instant,
    /// How the whole node's read settled, with its error, when the node was stale.
    node: Option<(Settlement, Option<String>)>,
    /// The stale scopes' read and how it settled, when the node was not stale.
    scopes: Option<(PartialRead, CollectionSettlement)>,
    sessions: Vec<SessionRead>,
}

/// What a reread asks of one open session.
struct Asking {
    session: String,
    requester: Option<String>,
    /// Its tab's opening the read is for: a read that lands after the tab opened again is
    /// older than what the opening told.
    opened: u64,
    /// The sequence its next message takes, when its transcript is not read again.
    next: u32,
    /// Whether its tab was last told queued messages; none before it was told a queue.
    told: Option<bool>,
    /// Working child scopes whose latest tool calls this read refreshes.
    children: Vec<SessionScope>,
    /// The changes its model calls had when asked, and at its context's last read.
    calls: u64,
    context_read: Option<u64>,
}

struct SessionRead {
    session: String,
    opened: u64,
    transcript: Option<Result<items::Transcript, String>>,
    /// The edits the transcript read found, to remember.
    edits: Vec<(String, Option<Vec<Change>>)>,
    live: Result<Vec<ChatLine>, String>,
    children: Option<Result<Vec<CausedSession>, String>>,
    activities: RapidHashMap<String, Option<String>>,
    /// The latest accounting, read with the transcript; none when there is none to tell.
    context: Option<gents_shell::source::Context>,
    /// The `Asking::calls` this read read the context at, when it did and did not fail.
    context_read: Option<u64>,
    queue: Option<Result<queue::Read, String>>,
}

async fn read_chat(
    work: Work,
    node: String,
    stale: Stale,
    subscribe: Vec<&'static str>,
    store: Arc<ObservedStore>,
    asking: Vec<Asking>,
    edits: Edits,
) -> ChatRead {
    let mut changes = Vec::with_capacity(subscribe.len());
    let subscribed = nuclei::time::Instant::now();
    for collection in subscribe {
        let document = change_subscription(collection, Some(&node));
        changes.push((collection, watch(&work, &document, true).await));
    }
    let access = work.access();
    let mut node_read = match stale.node {
        true => Some(read_node(&access, &node, &store).await),
        false => None,
    };
    let scopes = match stale.node || stale.scopes.is_empty() {
        true => None,
        false => {
            let captured = store.capture_read();
            let read = load_partial_read_on(&access, &node, &stale.scopes).await;
            let rows = read.as_ref().map(|read| read.sessions.clone());
            let rows = rows.unwrap_or_default();
            let scopes = stale.scopes.clone();
            match settle_collection_reload(&store, &captured, scopes, read) {
                // A scope with a trigger-caused request derives only with the node's rows. Its
                // session rows are all the change moved in the list, so the others are kept.
                CollectionSettlement::Deferred => {
                    let scopes = &stale.scopes.scopes;
                    let read = reread_node(&access, &node, &store, &captured, scopes, rows);
                    node_read = Some(read.await);
                    None
                }
                settled => Some(settled),
            }
        }
    };
    let observed = store.snapshot();
    let mut sessions = Vec::with_capacity(asking.len());
    for asked in asking {
        sessions.push(read_session(&access, &node, &observed, asked, &stale, &edits).await);
    }
    ChatRead {
        changes,
        subscribed,
        node: node_read,
        scopes: scopes.map(|settled| (stale.scopes, settled)),
        sessions,
    }
}

/// The rows of the requests the shell sent and has not read the end of, each from the session it
/// was sent in.
pub(super) async fn unended_requests(
    access: &ConfigAccess,
    node: &str,
    requests: RapidHashMap<String, String>,
) -> Result<Vec<AgentRequestRow>, String> {
    let ids = requests.keys().cloned().collect();
    let rows = RequestRows::new(Scope::Node(node.to_owned())).request_ids(ids);
    let read = access.read_view(&rows).await;
    let mut rows = read.map_err(|error| format!("{error:#}"))?;
    rows.retain(|row| requests.get(&row.request_id) == row.session_id.as_ref());
    Ok(rows)
}

/// The images `request` of `session` names, read from the session that holds them: none when the
/// request is not readable.
async fn sent_images(
    access: &ConfigAccess,
    node: &str,
    session: String,
    request: &str,
) -> Result<Vec<Image>, String> {
    let rows = RequestRows::new(Scope::Node(node.to_owned()))
        .session_id(session)
        .request_ids(vec![request.to_owned()])
        .limit(1);
    let rows = access.read_view(&rows).await;
    let row = rows.map_err(|error| format!("{error:#}"))?.pop();
    let Some((session, input)) = row.and_then(|row| row.session_doc_id.zip(row.input)) else {
        return Ok(Vec::new());
    };
    let mut images = Vec::with_capacity(input.attachments.len());
    for reference in input.attachments {
        let data = read_attachment(access, &session, &reference.key(), &reference.name).await;
        let file = reference.open(data.map_err(|error| error.to_string())?);
        images.push(Image {
            name: file.name,
            media_type: file.media_type,
            data: file.data,
        });
    }
    Ok(images)
}

/// How the runtime ended a request it never claimed, which therefore published nothing under
/// its own identity: none while it may still run, or once it was claimed (Lean
/// `endedUnclaimed`). A folded request reads `Replaced`: the head's turn publishes its text as
/// the head's own row. One its author took out of the queue reads `Removed`.
pub(super) fn ended_unclaimed(row: &AgentRequestRow) -> Option<Ending> {
    if row.claimed_at.is_some() {
        return None;
    }
    match row.lifecycle_state? {
        RequestLifecycleState::Interrupted if removed_by_author(row) => Some(Ending::Removed),
        RequestLifecycleState::Interrupted => Some(Ending::Interrupted),
        RequestLifecycleState::Failed => Some(Ending::Failed),
        RequestLifecycleState::Dead => Some(Ending::Expired),
        RequestLifecycleState::Superseded => Some(Ending::Replaced),
        _ => None,
    }
}

/// [`read_node`] keeping the store's session rows but those of `scopes`, which `rows` replace,
/// published through the fence captured before `rows` were read.
async fn reread_node(
    access: &ConfigAccess,
    node: &str,
    store: &ObservedStore,
    captured: &StoreReadFence,
    scopes: &BTreeSet<SessionScope>,
    rows: Vec<AgentSession>,
) -> (Settlement, Option<String>) {
    let kept = store.snapshot();
    let read = load_active_node_snapshot_keeping_sessions(access, node, &kept, scopes, rows).await;
    let error = read.as_ref().err().map(|error| format!("{error:#}"));
    (settle_node_reload(store, captured, read), error)
}

/// The node's read, published through the fence captured before it, with its error.
async fn read_node(
    access: &ConfigAccess,
    node: &str,
    store: &ObservedStore,
) -> (Settlement, Option<String>) {
    let captured = store.capture_read();
    let read = load_active_node_snapshot_on(access, node).await;
    let error = read.as_ref().err().map(|error| format!("{error:#}"));
    (settle_node_reload(store, &captured, read), error)
}

/// `stale` says what to read beside the live text of a running turn: the transcript, and the
/// subagents with the sessions.
async fn read_session(
    access: &ConfigAccess,
    node: &str,
    observed: &ClientStore,
    asked: Asking,
    stale: &Stale,
    edits: &Edits,
) -> SessionRead {
    let Asking {
        session,
        requester,
        opened,
        mut next,
        told,
        children: known_children,
        calls,
        context_read,
    } = asked;
    let requester = requester.as_deref();
    let (transcript, edits) = match stale.transcripts && stale.touches(&session) {
        true => match read_transcript(access, node, &session, requester, edits).await {
            Ok((transcript, edits)) => {
                next = transcript.next;
                (Some(Ok(transcript)), edits)
            }
            Err(error) => (Some(Err(error)), Vec::new()),
        },
        false => (None, Vec::new()),
    };
    // Only a session's own model calls move its figure, so what the last read found, a
    // figure or none, stands until one changes.
    let due = stale.context && context_read != Some(calls);
    let mut context_read = None;
    let context = match due {
        true => {
            let latest = gents_observe::client_inference::load_latest_session_request_context(
                access, node, requester, &session,
            );
            match latest.await {
                Ok(latest) => {
                    context_read = Some(calls);
                    latest.map(|latest| gents_shell::source::Context {
                        used: latest.accounting.estimated_input_tokens,
                        window: latest.accounting.context_window,
                        threshold: latest.accounting.compaction_threshold_tokens,
                    })
                }
                // A failed read would repeat on every reread, so it is logged and not noticed.
                Err(error) => {
                    let error = format!("{error:#}");
                    tracing::warn!(session, %error, "reading the session's context accounting failed");
                    None
                }
            }
        }
        false => None,
    };
    let running = observed.derive_turn_for_node(&session, node);
    let live_request = observed.turn_request_id_for_session_for_node(&session, node);
    let live = match running.is_some_and(|state| !state.is_terminal()) {
        true => load_session_live_text_on(access, observed, &session, node).await,
        false => Ok(None),
    };
    let live = live.map_err(|error| format!("{error:#}")).map(|live| {
        let shown = live.as_ref().map(
            |CanonicalLiveText {
                 reasoning, content, ..
             }| { items::live(next, reasoning, content, live_request.as_deref()) },
        );
        shown.unwrap_or_default()
    });
    let children = match stale.sessions() {
        true => {
            let scope = SessionScope {
                node_did: node.to_string(),
                session_id: session.clone(),
                requester_did: requester.map(str::to_string),
            };
            let caused = load_caused_sessions_as(access, &[scope]).await;
            Some(caused.map_err(|error| format!("{error:#}")))
        }
        false => None,
    };
    let child_scopes = match &children {
        Some(Ok(caused)) => caused
            .iter()
            .filter(|child| {
                child.caused_by_scope.session_id == session
                    && !child
                        .latest
                        .lifecycle_state
                        .is_some_and(RequestLifecycleState::is_terminal)
            })
            .map(|child| child.scope.clone())
            .collect::<Vec<_>>(),
        _ if stale.activities() => known_children,
        _ => Vec::new(),
    };
    let mut activities = RapidHashMap::new();
    if stale.activities() {
        for scope in child_scopes {
            let page = load_session_transcript_window_on(
                access,
                &scope.session_id,
                Some(node),
                scope.requester_did.as_deref(),
                TranscriptWindow::Tip,
                None,
            )
            .await;
            let activity = match page {
                Ok(page) => items::activity(&page, &scope.session_id),
                Err(error) => {
                    tracing::debug!(
                        session = %scope.session_id,
                        %error,
                        "reading a child session's activity failed"
                    );
                    None
                }
            };
            activities.insert(scope.session_id, activity);
        }
    }
    let queue = queue::read(
        access,
        node,
        observed,
        &session,
        requester,
        told,
        stale.sessions(),
    );
    let queue = queue.await;
    SessionRead {
        session,
        opened,
        transcript,
        edits,
        live,
        children,
        activities,
        context,
        context_read,
        queue,
    }
}

/// The session's newest page, with each finished file edit's recorded changes read once.
async fn read_transcript(
    access: &ConfigAccess,
    node: &str,
    session: &str,
    requester: Option<&str>,
    known: &Edits,
) -> Result<(items::Transcript, Vec<(String, Option<Vec<Change>>)>), String> {
    let failed = |error: anyhow::Error| format!("{error:#}");
    let (node_did, window) = (Some(node), TranscriptWindow::Tip);
    let page =
        load_session_transcript_window_on(access, session, node_did, requester, window, None);
    let page = page.await.map_err(failed)?;
    let compactions = load_session_compaction_entries_on(access, session, node, requester);
    let compactions = compactions.await.map_err(failed)?;
    let mut read = Vec::new();
    for (tool, request) in items::finished_edits(&page, session) {
        if known.contains_key(&tool) {
            continue;
        }
        // A failed read is read again with the next change.
        if let Ok(recorded) = tool_file_changes_on(access, node, session, &request, &tool).await {
            let changes = recorded.map(|recorded| items::changes(&recorded, &request));
            read.push((tool, changes));
        }
    }
    let mut edits = known.clone();
    edits.extend(read.iter().cloned());
    let transcript = items::transcript(&page, &compactions, session, &edits);
    Ok((transcript, read))
}

/// A pack change asked for while another runs.
const BUSY: &str = "A pack change is still running";

/// The status bar clips on the right, so the next step leads and the detail ends.
pub(super) fn closed(error: Option<String>) -> String {
    let error = error.map_or(String::new(), |error| format!(" ({error})"));
    format!("runtime closed: check `gents status`, then reopen the shell{error}")
}

/// What an open session's tab was last told.
#[derive(Default)]
struct Chat {
    /// Each line by its item id.
    lines: RapidHashMap<String, ChatLine>,
    /// The sequence its next message takes, which a running turn's live text is shown under.
    next: u32,
    /// The running request the tab shows as its turn.
    turn: Option<String>,
    /// The session's requester, which scopes its transcript.
    requester: Option<String>,
    /// Counts the tab's openings: each replaces its lines.
    opened: u64,
    /// The queue its tab was last told, none before the first: the fence a change to it is made
    /// against.
    queue: Option<PendingQueueSnapshot>,
    /// What its tab was last told of the queue, none before the first.
    queued: Option<Vec<Queued>>,
    /// Counts the changes to its model calls that the node told of.
    calls: u64,
    /// The `calls` its context was last read at, none before a read succeeded.
    context_read: Option<u64>,
    /// The recap its tab was last told, none before the first.
    recap: Option<String>,
}

/// One message the source submitted successfully.
struct Sent {
    session: String,
    request: String,
    /// The message was queued behind another request in the session.
    queued: bool,
}

struct Source {
    updates: Sender<Input>,
    /// Sessions a tab has opened or sent to.
    open: RapidHashSet<String>,
    /// What each of `open` was last told.
    chats: RapidHashMap<String, Chat>,
    /// The requests the shell sent whose end is not read yet.
    /// The session of each request the shell sent whose end it has not read.
    unended: RapidHashMap<String, String>,
    /// This node's agents as setup lists them, which names subagents.
    agents: Vec<AgentView>,
    /// Every agent the shell was ever told, which a turn may go to: its runtime answers a
    /// turn it can no longer run with why.
    shown_agents: Vec<String>,
    /// The agents the shell was last told, in order: its picker lists exactly these, so it
    /// is told again whenever they change, not only when one is new.
    told_agents: Vec<Agent>,
    /// Why no agent can run, as the shell was last told, while none is listed.
    unready: Option<String>,
    /// What `gents` was opened with, told once after the first agents.
    begin: Option<Update>,
    /// `gents --continue`'s session, which its first opening unarchives.
    continued: Option<String>,
    /// The sessions this shell started.
    started: RapidHashSet<String>,
    launch: Option<String>,
    /// Whether the readiness subscription is open.
    readiness_live: bool,
    /// A read of the agents is out, and `agents_again` asks for one more when it lands.
    reading_agents: bool,
    agents_again: bool,
    /// The node's sessions and requests as last read, which the running turns are found in.
    store: Arc<ObservedStore>,
    /// The sessions list last told.
    listed: Vec<Session>,
    /// The chat collections whose subscription is open.
    chat_live: RapidHashSet<&'static str>,
    /// A chat feed failed to open since the last read began: what changed in its collection
    /// since was told to nobody.
    feed_failed: bool,
    /// A chat reread is out, and `chat_again` is what one more asked for meanwhile reads.
    chatting: bool,
    chat_again: Option<Stale>,
    /// When the last chat read began, and whether the one owed after it is resting.
    chat_began: nuclei::time::Instant,
    chat_resting: bool,
    /// The reads of the node that failed in a row, which the next one's back-off grows with.
    node_failures: u32,
    /// The back-off after a failed read of the node is pending (`ObserverResync.Slot.waiting`).
    node_waiting: bool,
    edits: Edits,
    /// Requests the user stopped: one still running until the runtime stops it is not shown
    /// as the tab's turn again.
    interrupted: RapidHashSet<String>,
    /// Each listed subagent's parent session.
    parents: RapidHashMap<String, String>,
    /// Each listed session's subagent rows, which its running rows lead with.
    children: RapidHashMap<String, Vec<Running>>,
    /// Each active child's latest running tool activity, in row wording.
    activities: RapidHashMap<String, String>,
    work: Result<Work, String>,
    /// This home, whose installed workflows a menu lists even when `work` is off.
    home: PathBuf,
    /// Where the Working Tree is read.
    tree: Option<PathBuf>,
    runtime: Handle,
    /// Everything the source starts, which the source's end waits for.
    tasks: edge::Scope,
    watching: mpsc::UnboundedSender<Watched>,
    /// Whether the tool-call subscription is open, so the views need no reread until it says.
    live: bool,
    /// A reread is out, and `again` asks for one more when it lands.
    reading: bool,
    again: bool,
    jobs: Shown<Job>,
    background: Shown<BackgroundCall>,
    /// This home's node.
    principal: String,
    /// The node this run is on, and this computer's.
    node: NodeRef,
    local: NodeRef,
    /// Whether the core question subscription is open, so the prompts need no reread until it says.
    questions_live: bool,
    /// A question read is out, and `ask_again` asks for one more when it lands.
    asking: bool,
    ask_again: bool,
    /// A working-tree read is out, and `tree_again` asks for one more meanwhile.
    reading_tree: bool,
    tree_again: bool,
    /// The prompts each open session was last told.
    told: RapidHashMap<String, Vec<Prompt>>,
    /// The open core questions put to the reader as last read.
    questions: Vec<QuestionView>,
    /// Open approvals and questions not claimed by any open session or its tracked subagents.
    told_global: Vec<Prompt>,
    /// Listed subagents with an open approval or question, which their parent's row names.
    waiting: RapidHashSet<String>,
    /// The replies this shell sent, by request document and their question's title, until each ends.
    replies: Vec<(String, String)>,
    /// The waiting sign-in's token, which `CancelSignIn` takes and cancels. Its answer clears it.
    signing_in: Option<CancellationToken>,
    /// The id each kind's new form last opened with.
    new_ids: RapidHashMap<Doc, String>,
    /// The registry search Packs shows: what was searched for, and the page shown.
    pack_query: String,
    pack_page: u32,
    /// Held through each pack change, so another is refused while it runs.
    pack_changes: Arc<nuclei::sync::Mutex<()>>,
    /// Each agent's last listed skills, whose ids a skill turn may send.
    skills: RapidHashMap<String, Vec<String>>,
    /// The Engineer DID when opened with `gents --yolo`.
    unrestricted_agent: Option<String>,
    speaking: Option<Speaking>,
    /// The tool approvals waiting in this home, while the node is this computer's.
    approvals: Option<Approvals>,
    /// Numbers each conversation started.
    voice_runs: u64,
    /// Numbers the followings attached to the running conversation.
    turns: Turns,
    voice_calls: mpsc::UnboundedSender<VoiceCall>,
    /// Each `!` command started, by its id, until it is stopped or the source ends.
    shells: RapidHashMap<u64, CancellationToken>,
    groups: bang::Groups,
}

impl Source {
    fn new(
        updates: Sender<Input>,
        work: Result<Work, String>,
        home: PathBuf,
        runtime: Handle,
        watching: mpsc::UnboundedSender<Watched>,
        principal: String,
    ) -> Source {
        Source {
            updates,
            open: RapidHashSet::new(),
            chats: RapidHashMap::new(),
            unended: RapidHashMap::new(),
            agents: Vec::new(),
            shown_agents: Vec::new(),
            told_agents: Vec::new(),
            unready: None,
            begin: None,
            continued: None,
            started: RapidHashSet::new(),
            launch: None,
            readiness_live: false,
            reading_agents: false,
            agents_again: false,
            store: ObservedStores::new().ensure(&principal),
            listed: Vec::new(),
            chat_live: RapidHashSet::new(),
            feed_failed: false,
            chatting: false,
            chat_again: None,
            chat_began: nuclei::time::Instant::now(),
            chat_resting: false,
            node_failures: 0,
            node_waiting: false,
            edits: RapidHashMap::new(),
            interrupted: RapidHashSet::new(),
            parents: RapidHashMap::new(),
            children: RapidHashMap::new(),
            activities: RapidHashMap::new(),
            work,
            home,
            tree: None,
            tasks: runtime.scope(),
            runtime,
            watching,
            live: false,
            reading: false,
            again: false,
            jobs: Shown::new(),
            background: Shown::new(),
            principal,
            node: this_computer(),
            local: this_computer(),
            questions_live: false,
            asking: false,
            ask_again: false,
            reading_tree: false,
            tree_again: false,
            told: RapidHashMap::new(),
            questions: Vec::new(),
            told_global: Vec::new(),
            waiting: RapidHashSet::new(),
            replies: Vec::new(),
            signing_in: None,
            new_ids: RapidHashMap::new(),
            pack_query: String::new(),
            pack_page: 1,
            pack_changes: Arc::default(),
            skills: RapidHashMap::new(),
            unrestricted_agent: None,
            speaking: None,
            approvals: None,
            voice_runs: 0,
            turns: Turns::default(),
            voice_calls: mpsc::unbounded_channel().0,
            shells: RapidHashMap::new(),
            groups: bang::Groups::default(),
        }
    }

    fn spawn<F>(&self, task: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        drop(self.tasks.edge().spawn(task));
    }

    /// The shell aborts the source when it ends, so an update it no longer reads is dropped.
    fn tell(&self, update: Update) {
        let _ = self.updates.send(Input::Runtime(update));
    }

    fn lost(&self, why: String) {
        self.tell(Update::Connection(Connection::Lost(why)));
    }

    fn readiness_watched(&mut self, changes: Option<Result<Changes, String>>) {
        // A subscription that failed is opened again by the next read.
        if let Some(Ok(changes)) = changes {
            self.readiness_live = true;
            let watching = self.watching.clone();
            self.spawn(forward(changes, Feed::Readiness, watching));
        }
    }

    /// With none that can run, the shell is told why, and again when the reason changes. With
    /// some, it is told them all whenever they are not the ones it was last told; the first are
    /// followed by what `gents` was opened with and `Ready`.
    fn take_agents(&mut self, read: Runnable) {
        let Runnable {
            views,
            agents,
            unready,
        } = read;
        self.agents = views;
        let ready: Vec<&Agent> = agents
            .iter()
            .filter(|agent| agent.ready == Readiness::Ready)
            .collect();
        let Some(default) = ready.first() else {
            let why = unready.unwrap_or_else(|| "No agent can run yet on this node.".to_string());
            if self.shown_agents.is_empty() && self.unready.as_ref() != Some(&why) {
                self.unready = Some(why.clone());
                self.tell(Update::Connection(Connection::NoAgent(why)));
            }
            return;
        };
        if agents == self.told_agents {
            return;
        }
        let first = self.shown_agents.is_empty();
        for agent in &ready {
            if !self.shown_agents.contains(&agent.id) {
                self.shown_agents.push(agent.id.clone());
            }
        }
        let woke = self.unready.take().map(|_| default.name.clone());
        self.told_agents = agents.clone();
        self.tell(Update::Agents(agents));
        if first {
            if let Some(begin) = self.begin.take() {
                self.tell(begin);
            }
            self.tell(Update::Connection(Connection::Ready));
        }
        if let Some(name) = woke {
            self.tell(Update::Notice(format!("{name} is ready. Type a message.")));
        }
    }

    /// One read at a time, off the chat loop, as `reread_work` reads.
    fn reread_agents(&mut self) {
        let Ok(work) = self.work.clone() else {
            return;
        };
        if self.reading_agents {
            self.agents_again = true;
            return;
        }
        self.reading_agents = true;
        let (node, subscribe) = (self.principal.clone(), !self.readiness_live);
        let done = self.watching.clone();
        self.spawn(async move {
            let read = read_agents(work, &node, subscribe).await;
            let _ = done.send(Watched::Agents(Box::new(read)));
        });
    }

    /// A read that failed keeps what the shell lists; the next change reads again.
    fn agents_read(&mut self, read: AgentsRead) {
        self.reading_agents = false;
        self.readiness_watched(read.changes);
        if let Ok(read) = read.read {
            self.take_agents(read);
        }
        if std::mem::take(&mut self.agents_again) {
            self.reread_agents();
        }
    }

    /// Lost, the source answers only the Nodes menu, its acts, the node forms and `!` commands,
    /// until a switch names a node or the shell closes.
    async fn lost_until_switch(
        &mut self,
        why: String,
        intents: &mut mpsc::UnboundedReceiver<Intent>,
    ) -> Option<NodeRef> {
        let why = match self.node.local {
            true => why,
            false => nodes::lost_words(&self.home, &self.node, why).await,
        };
        self.lost(why);
        self.stop_shells();
        self.tasks.close();
        let _ = self.tasks.drain(std::time::Duration::MAX).await;
        self.tasks = self.runtime.scope();
        let mut next = None;
        while let Some(intent) = intents.recv().await {
            if !nodes::answered_while_lost(&intent) {
                if let Some(update) = intent.unsent_submission() {
                    self.tell(update);
                }
                continue;
            }
            if let Some(node) = self.take(intent).await {
                next = Some(node);
                break;
            }
        }
        self.leave_shells(next.is_some());
        self.tasks.close();
        let _ = self.tasks.drain(std::time::Duration::MAX).await;
        next
    }

    /// The node a switch names, or this computer once the node the shell is on is removed;
    /// every other intent is handled.
    async fn take(&mut self, intent: Intent) -> Option<NodeRef> {
        match intent {
            Intent::Act {
                act: MenuAct::Node(NodeAct::Use { node, .. }),
                ..
            } => Some(node),
            Intent::Act {
                act:
                    MenuAct::Node(NodeAct::Remove {
                        node,
                        confirmed: true,
                    }),
                ..
            } => {
                let removed = nodes::remove(&self.home, &node.did).await;
                let (Ok(notice) | Err(notice)) = &removed;
                self.tell(Update::Notice(notice.clone()));
                if removed.is_ok() && node.did == self.node.did {
                    return Some(self.local.clone());
                }
                self.read_menu(MenuId::Nodes);
                None
            }
            intent => {
                self.handle(intent).await;
                None
            }
        }
    }

    async fn handle(&mut self, intent: Intent) {
        if let Some(here) = nodes::only_here(&intent).filter(|_| !self.node.local) {
            return self.tell(here);
        }
        match intent {
            Intent::Open { session, .. } => self.open(session).await,
            Intent::Close { session } => {
                self.open.remove(&session);
                self.told.remove(&session);
                self.tell_prompts();
            }
            Intent::Watch { session, requests } => {
                let sent = requests.into_iter().map(|sent| (sent, session.clone()));
                self.unended.extend(sent);
                self.read_ended();
            }
            Intent::Send {
                tab,
                session,
                agent,
                text,
                request,
                images,
                steer,
            } => {
                let input = (attached(images), DeliveryChoice::steer_when(steer));
                if let Some(sent) = self
                    .send(tab, session, &agent, text, input, Some(request))
                    .await
                {
                    self.follow_typed_turn(
                        tab,
                        &agent,
                        sent.session,
                        sent.request,
                        steer,
                        sent.queued,
                    );
                }
            }
            Intent::ChangeQueued {
                tab,
                session,
                request_doc_id,
                change,
            } => self.change_queued(tab, session, request_doc_id, change),
            Intent::ReadSkills { agent } => self.read_skills(agent).await,
            Intent::SendSkill {
                tab,
                session,
                agent,
                skill,
                text,
                images,
            } => {
                let listed = self.skills.get(&agent).into_iter().flatten();
                if !listed.into_iter().any(|listed| *listed == skill) {
                    let message = format!("unknown skill /{skill}");
                    return self.tell(Update::StartFailed {
                        tab,
                        message,
                        request: None,
                    });
                }
                let input = RequestInput {
                    selected_skill_ids: vec![skill],
                    ..attached(images)
                };
                let input = (input, DeliveryChoice::Unspecified);
                if let Some(sent) = self.send(tab, session, &agent, text, input, None).await {
                    self.follow_typed_turn(
                        tab,
                        &agent,
                        sent.session,
                        sent.request,
                        false,
                        sent.queued,
                    );
                }
            }
            Intent::SetGoal {
                tab,
                session,
                agent,
                objective,
            } => self.goal(tab, session, &agent, objective).await,
            Intent::Interrupt { session, turn, .. } => self.interrupt(session, turn).await,
            Intent::ReadImage { tab, path } => {
                let updates = self.updates.clone();
                self.spawn(async move {
                    let image = image::read(path).await;
                    let _ = updates.send(Input::Runtime(Update::ImageRead { tab, image }));
                });
            }
            Intent::ReadSentImages {
                tab,
                session,
                request,
            } => {
                let (work, node) = (self.work.clone(), self.principal.clone());
                let updates = self.updates.clone();
                self.spawn(async move {
                    let images = match work {
                        Ok(work) => sent_images(&work.access(), &node, session, &request).await,
                        Err(why) => Err(why),
                    };
                    let update = Update::SentImages {
                        tab,
                        request,
                        images,
                    };
                    let _ = updates.send(Input::Runtime(update));
                });
            }
            Intent::Refresh => self.reread_work(),
            Intent::Reply { item, text, picks } => self.reply(&item, &text, &picks).await,
            Intent::RunShell { id, command, .. } => self.run_shell(id, command),
            Intent::StopShell { id } => self.stop_shell(id),
            Intent::Approve { item, choice } => self.approve(item, choice).await,
            Intent::ReadApprovalDiff { item } => self.read_approval_diff(item),
            Intent::WorkingTree { .. } => self.read_tree(),
            Intent::ReadMenu(menu) => self.read_menu(menu),
            Intent::ReadProfiles { agent } => self.read_profiles(agent),
            Intent::SavePrefs(prefs) => self.save_prefs(prefs),
            Intent::Voice {
                tab,
                session,
                agent,
                on: true,
            } => self.start_voice(tab, session, agent).await,
            Intent::Voice { on: false, .. } => self.voice_off(),
            Intent::Act {
                act: MenuAct::Pack(act),
                ..
            } => self.pack_act(act),
            Intent::Act {
                act: MenuAct::RefreshUsage,
                ..
            } => self.refresh_usage(),
            Intent::Act {
                act: MenuAct::Node(NodeAct::Remove { node, .. }),
                ..
            } => self.tell(nodes::confirm_remove(node)),
            Intent::Act {
                act: MenuAct::Node(act),
                ..
            } => self.node_act(act),
            Intent::Act {
                act: MenuAct::Sharing(act),
                ..
            } => self.sharing_act(act),
            Intent::Act { menu, act } => self.act(menu, act),
            Intent::ReadSetup => self.answer_setup(Update::Setup, |access, node| async move {
                let rows = account_rows(&access, &node, None, Utc::now()).await;
                rows.map(|rows| setup::catalog(&rows))
                    .map_err(|error| format!("{error:#}"))
            }),
            Intent::SignIn {
                provider,
                method,
                label,
            } => self.sign_in(provider, method, label),
            Intent::CancelSignIn => {
                if let Some(waiting) = self.signing_in.take() {
                    waiting.cancel();
                }
            }
            Intent::Discover(connection) => {
                let asked = connection.clone();
                let models = move |found| Update::Models {
                    connection: asked,
                    found,
                };
                self.answer_setup(models, |access, node| async move {
                    setup::discover(&access, &node, &connection).await
                });
            }
            Intent::Recommend { connection, model } => {
                let model = setup::recommend(&connection, &model);
                self.tell(Update::Recommended { connection, model });
            }
            Intent::SaveBackend {
                connection,
                model,
                settings,
            } => {
                // A save binds no agent, so while none can run the default agent takes the
                // model it adds: nothing else would wake the shell.
                let default = self.agents.iter().find(|view| view.is_default);
                let waiting = default.filter(|_| self.shown_agents.is_empty());
                let waiting = waiting.map(|view| (view.agent_did.clone(), items::agent_name(view)));
                let (work, home) = (self.work.clone(), self.home.clone());
                self.answer_change(Update::Saved, |access, node| async move {
                    let saved = setup::save(&access, &node, &connection, &model, &settings).await?;
                    let (Some((agent, name)), Ok(work)) = (waiting, work) else {
                        return Ok(saved.notice);
                    };
                    let notice = saved.notice;
                    let bind = MenuAct::SetAgentProfile {
                        agent,
                        name: name.clone(),
                        profile: saved.profile,
                        label: String::new(),
                    };
                    Ok(match menus::act(&work, &home, &node, &bind).await {
                        Ok(_) => format!("{notice}, now {name}'s model"),
                        Err(why) => format!("{notice}. Choose it for {name} under Agents ({why})"),
                    })
                });
            }
            Intent::OpenForm {
                form: FormRef::PackSearch,
                opening,
            } => self.tell(Update::Form {
                form: FormRef::PackSearch,
                opening,
                result: Ok(packs::search_form(&self.pack_query)),
            }),
            // The desktop says nothing of a search, and the shell rereads Packs on its save.
            Intent::SaveForm {
                form: FormRef::PackSearch,
                opening,
                values,
            } => {
                self.pack_query = forms::value(&values.0, "query").trim().to_string();
                self.pack_page = 1;
                self.tell(Update::FormSaved {
                    form: FormRef::PackSearch,
                    opening,
                    result: Ok(String::new()),
                });
            }
            Intent::OpenForm {
                form: FormRef::AddNode,
                opening,
            } => {
                let home = self.home.clone();
                self.tell_off_loop(async move {
                    let result = nodes::add_form(&home).await;
                    let form = FormRef::AddNode;
                    Update::Form {
                        form,
                        opening,
                        result,
                    }
                });
            }
            Intent::SaveForm {
                form: FormRef::AddNode,
                opening,
                values,
            } => {
                let home = self.home.clone();
                self.tell_off_loop(async move {
                    let result = nodes::add(&home, &values).await;
                    let form = FormRef::AddNode;
                    Update::FormSaved {
                        form,
                        opening,
                        result,
                    }
                });
            }
            Intent::OpenForm {
                form: FormRef::RenameNode(node),
                opening,
            } => {
                let home = self.home.clone();
                self.tell_off_loop(async move {
                    let result = nodes::rename_form(&home, &node).await;
                    let form = FormRef::RenameNode(node);
                    Update::Form {
                        form,
                        opening,
                        result,
                    }
                });
            }
            Intent::SaveForm {
                form: FormRef::RenameNode(node),
                opening,
                values,
            } => {
                let home = self.home.clone();
                self.tell_off_loop(async move {
                    let result = nodes::rename(&home, &node, &values).await;
                    let form = FormRef::RenameNode(node);
                    Update::FormSaved {
                        form,
                        opening,
                        result,
                    }
                });
            }
            Intent::OpenForm {
                form: FormRef::PackSignIn,
                opening,
            } => self.tell(Update::Form {
                form: FormRef::PackSignIn,
                opening,
                result: Ok(packs::sign_in_form()),
            }),
            Intent::SaveForm {
                form: FormRef::PackSignIn,
                opening,
                values,
            } => self.registry_sign_in(opening, &values),
            Intent::OpenForm { form, opening } => {
                if let FormRef::New(doc) = form {
                    self.new_ids.insert(doc, new_id(sections::prefix(doc)));
                }
                let (id, asked) = (self.form_id(&form), form.clone());
                let opened = move |result| Update::Form {
                    form: asked,
                    opening,
                    result,
                };
                self.answer_setup(opened, |access, node| async move {
                    let opened = forms::open(&access, &node, &form, &id).await;
                    opened.map_err(|error| format!("{error:#}"))
                });
            }
            Intent::SaveForm {
                form,
                opening,
                values,
            } => {
                let (id, asked) = (self.form_id(&form), form.clone());
                let home = self.home.clone();
                let saved = move |saved: Result<_, String>| Update::FormSaved {
                    form: asked,
                    opening,
                    result: saved.unwrap_or_else(|off| Err(forms::refused(off))),
                };
                self.answer_change(saved, |access, node| async move {
                    Ok(forms::save(&access, &home, &node, &form, &values.0, &id).await)
                });
            }
            Intent::FormAct {
                form,
                opening,
                act,
                values,
            } => {
                let (id, asked) = (self.form_id(&form), form.clone());
                let noted = move |noted: Result<_, String>| {
                    let (text, tone) = noted.unwrap_or_else(|off| (off, Tone::Warn));
                    Update::FormNote {
                        form: asked,
                        opening,
                        text,
                        tone,
                    }
                };
                let edge = self.runtime.clone();
                self.answer_setup(noted, move |access, node| async move {
                    Ok(forms::act(edge, &access, &node, &form, &act, &values.0, &id).await)
                });
            }
        }
    }

    /// The id `form`'s document saves under. A new document's is made when its form opens and
    /// kept for its save, since the shell sends no fixed field's value.
    fn form_id(&self, form: &FormRef) -> String {
        match form {
            FormRef::Edit(_, id) => id.clone(),
            FormRef::New(doc) => self.new_ids.get(doc).cloned().unwrap_or_default(),
            FormRef::Node
            | FormRef::AddFolder
            | FormRef::Delete(..)
            | FormRef::PackSearch
            | FormRef::PackSignIn
            | FormRef::AddNode
            | FormRef::RenameNode(_) => String::new(),
        }
    }

    /// Off the chat loop, as `read_menu` reads: `answer` gets the node's access and DID, and
    /// with `work` off the update says why.
    fn answer_setup<T, U, A, F>(&self, update: U, answer: A)
    where
        T: 'static,
        U: FnOnce(Result<T, String>) -> Update + Send + 'static,
        A: FnOnce(ConfigAccess, String) -> F + Send + 'static,
        F: Future<Output = Result<T, String>> + Send + 'static,
    {
        let (work, node) = (self.work.clone(), self.principal.clone());
        self.tell_off_loop(async move {
            let answered = match work {
                Ok(work) => answer(work.access(), node).await,
                Err(off) => Err(off),
            };
            update(answered)
        });
    }

    /// As `answer_setup`, for a write that may change which agents can run: they are read
    /// again once its answer is told.
    fn answer_change<T, U, A, F>(&self, update: U, answer: A)
    where
        T: 'static,
        U: FnOnce(Result<T, String>) -> Update + Send + 'static,
        A: FnOnce(ConfigAccess, String) -> F + Send + 'static,
        F: Future<Output = Result<T, String>> + Send + 'static,
    {
        let configured = self.watching.clone();
        let told = move |answered| {
            let update = update(answered);
            let _ = configured.send(Watched::Configured);
            update
        };
        self.answer_setup(told, answer);
    }

    /// One sign-in waits at a time. Its URL is told from its run.
    fn sign_in(&mut self, provider: String, method: String, label: Option<String>) {
        if self.signing_in.is_some() {
            let refused = setup::ALREADY_WAITING.to_string();
            return self.tell(Update::SignedIn(Err(refused)));
        }
        let work = match &self.work {
            Ok(work) => work.clone(),
            Err(off) => return self.tell(Update::SignedIn(Err(off.clone()))),
        };
        let (node, told) = (self.principal.clone(), self.updates.clone());
        self.start_sign_in(move |cancel, run| async move {
            let on_url = move |url| {
                if !cancel.is_cancelled() {
                    let _ = told.send(Input::Runtime(Update::SignInUrl { url }));
                }
            };
            let access = work.access();
            setup::sign_in(&access, &node, &provider, &method, label, on_url, &run).await
        });
    }

    /// `login` gets the token `CancelSignIn` cancels and `run`, its child, which the login and
    /// its timer stop on: a timeout stops the login and its answer is still told. The answer
    /// reaches the shell through `watched`, on the loop `CancelSignIn` runs on, so a cancelled
    /// run's late answer is never taken for a newer sign-in's.
    fn start_sign_in<L, F>(&mut self, login: L)
    where
        L: FnOnce(CancellationToken, CancellationToken) -> F + Send + 'static,
        F: Future<Output = Result<SavedAccount, String>> + Send + 'static,
    {
        let cancel = CancellationToken::new();
        self.signing_in = Some(cancel.clone());
        let done = self.watching.clone();
        self.spawn(async move {
            let signed = login(cancel.clone(), cancel.child_token()).await;
            let _ = done.send(Watched::SignedIn(cancel, signed));
        });
    }

    /// Off the chat loop, as `read_menu` reads, and then `menu` is reread to show what changed.
    fn act(&self, menu: MenuId, act: MenuAct) {
        // A profile is chosen from Profiles, but it shows on the Agents menu.
        let menu = match act {
            MenuAct::SetAgentProfile { .. } => MenuId::Agents,
            _ => menu,
        };
        let (work, home) = (self.work.clone(), self.home.clone());
        let (principal, updates) = (self.principal.clone(), self.updates.clone());
        let configured = self.watching.clone();
        self.spawn(async move {
            let done = match &work {
                Ok(live) => menus::act(live, &home, &principal, &act).await,
                Err(message) => Err(message.clone()),
            };
            let (Ok(notice) | Err(notice)) = done;
            let _ = updates.send(Input::Runtime(Update::Notice(notice)));
            let _ = configured.send(Watched::Configured);
            let rows = menus::read_menu(&work, &home, &principal, menu).await;
            let _ = updates.send(Input::Runtime(Update::Menu { menu, rows }));
        });
    }

    /// A remove asks first, and a change answers its notice or the desktop's question. Reads, the
    /// questions before a change among them, run while a change does.
    fn pack_act(&mut self, act: PackAct) {
        let (runtime, home) = (self.runtime.clone(), self.home.clone());
        match act {
            PackAct::Page(page) => {
                self.pack_page = page;
                self.read_menu(MenuId::Packs);
            }
            PackAct::Keyword(word) => {
                self.pack_query = word;
                self.pack_page = 1;
                self.read_menu(MenuId::Packs);
            }
            PackAct::Install {
                pack,
                edited,
                grant,
                slots,
            } => self.pack_change(
                Some(format!("Installing {pack}…")),
                packs::install(runtime, home, pack.clone(), edited, grant, slots.clone()),
                move |done| packs::installed(pack, edited, grant, slots, done),
            ),
            PackAct::Update { pack, edited } => self.pack_change(
                Some(format!("Updating {pack}…")),
                packs::update(runtime, home, pack.clone(), edited),
                move |done| packs::updated(pack, done),
            ),
            PackAct::Remove {
                pack,
                confirmed: false,
            } => self.tell(packs::confirm_remove(pack)),
            PackAct::Remove {
                pack,
                confirmed: true,
            } => self.pack_change(
                Some(format!("Removing {pack}…")),
                packs::remove(runtime, home, pack.clone()),
                move |done| packs::removed(&pack, done),
            ),
            PackAct::ChooseSlot { plugin } => {
                self.tell_off_loop(packs::choose_slot(runtime, home, plugin));
            }
            PackAct::BindSlot { plugin, profile } => self.pack_change(
                None,
                packs::bind(runtime, home, plugin, profile),
                packs::quiet,
            ),
            PackAct::SignOut => {
                self.pack_change(None, packs::sign_out(runtime, home), packs::quiet);
            }
            PackAct::Info { pack, installed } => {
                self.tell_off_loop(packs::page(runtime, home, pack, installed));
            }
        }
    }

    /// One at a time, as the desktop's `busy` disables every pack button (`PacksPanel.tsx:136`):
    /// one asked for while another runs is refused. It says it `started`, when the desktop shows
    /// it waiting, runs off the chat loop, and `answer` says what it did, if anything. Packs is
    /// read again only once it succeeds, as the desktop refreshes (`:141`, `:168`, `:189`, `:201`,
    /// `:226`, `:257`).
    fn pack_change<E, C, A, U>(&self, started: Option<String>, change: C, answer: A)
    where
        C: Future<Output = Result<Value, E>> + Send + 'static,
        A: FnOnce(Result<Value, E>) -> U + Send + 'static,
        U: Into<Option<Update>>,
    {
        let Ok(one) = self.pack_changes.clone().try_lock_owned() else {
            return self.tell(Update::Notice(BUSY.to_string()));
        };
        if let Some(started) = started {
            self.tell(Update::Notice(started));
        }
        let (updates, ended) = (self.updates.clone(), self.watching.clone());
        self.spawn(async move {
            let done = change.await;
            // Released before the answer, so the question it asks can be answered at once.
            drop(one);
            let succeeded = done.is_ok();
            if let Some(answer) = answer(done).into() {
                let _ = updates.send(Input::Runtime(answer));
            }
            if succeeded {
                let _ = ended.send(Watched::PackChanged);
            }
        });
    }

    /// A change to a queued message against the queue its tab was last told, off the chat loop:
    /// the owner waits on the runtime's receipt. Only a failure is told; the queue's next read
    /// shows the change.
    fn change_queued(
        &self,
        tab: u64,
        session: String,
        request_doc_id: String,
        change: QueueChange,
    ) {
        let known = self.chats.get(&session).and_then(|chat| chat.queue.clone());
        let (work, node, updates) = (
            self.work.clone(),
            self.principal.clone(),
            self.updates.clone(),
        );
        self.spawn(async move {
            let changed = match (work, known) {
                (Ok(work), Some(known)) => {
                    let access = work.access();
                    queue::change(&access, &node, &session, &known, &request_doc_id, &change).await
                }
                (Err(off), _) => Err(off),
                (Ok(_), None) => Err(queue::NOT_READ.to_string()),
            };
            if let Err(message) = changed {
                let failed = Update::QueueChangeFailed {
                    tab,
                    change,
                    message,
                };
                let _ = updates.send(Input::Runtime(failed));
            }
        });
    }

    /// An answer off the chat loop, told as it lands.
    fn tell_off_loop<R>(&self, read: R)
    where
        R: Future<Output = Update> + Send + 'static,
    {
        let updates = self.updates.clone();
        self.spawn(async move {
            let _ = updates.send(Input::Runtime(read.await));
        });
    }

    /// A pack change, refused as the others are while one runs. Its form shows it saving, so it
    /// says nothing it started, and the shell reads Packs again once it succeeds.
    fn registry_sign_in(&self, opening: u64, values: &FormValues) {
        let saved = move |result| Update::FormSaved {
            form: FormRef::PackSignIn,
            opening,
            result,
        };
        let token = forms::value(&values.0, "token").trim().to_string();
        if token.is_empty() {
            let required = forms::problem("token", "Registry token is required");
            return self.tell(saved(Err(required)));
        }
        let Ok(one) = self.pack_changes.clone().try_lock_owned() else {
            return self.tell(saved(Err(forms::refused(BUSY))));
        };
        let (runtime, home) = (self.runtime.clone(), self.home.clone());
        let updates = self.updates.clone();
        self.spawn(async move {
            let done = packs::sign_in(runtime, home, token).await;
            drop(one);
            let _ = updates.send(Input::Runtime(saved(packs::signed_in(done))));
        });
    }

    /// Off the chat loop: what the act says, then the Nodes menu again.
    fn node_act(&self, act: NodeAct) {
        let (home, local) = (self.home.clone(), self.local.clone());
        let (current, updates) = (self.principal.clone(), self.updates.clone());
        self.spawn(async move {
            if let Some(notice) = nodes::act(&home, &act).await {
                let _ = updates.send(Input::Runtime(Update::Notice(notice)));
            }
            let rows = nodes::rows(&home, &local, &current).await;
            let menu = MenuId::Nodes;
            let _ = updates.send(Input::Runtime(Update::Menu { menu, rows }));
        });
    }

    /// Off the chat loop: a decision tells only why it failed, or the question it asks first,
    /// and Sharing is read again even after one that failed part way.
    fn sharing_act(&self, act: SharingAct) {
        let (work, node) = (self.work.clone(), self.node.clone());
        let updates = self.updates.clone();
        self.spawn(async move {
            let decided = match &work {
                Ok(live) => sharing::decide(live, &node.did, &act).await,
                Err(off) => Err(off.clone()),
            };
            match decided {
                Ok(Some(asked)) => {
                    let _ = updates.send(Input::Runtime(asked));
                    return;
                }
                Ok(None) => {}
                Err(why) => {
                    let _ = updates.send(Input::Runtime(Update::Notice(why)));
                }
            }
            let rows = sharing::rows(&work, &node).await;
            let menu = MenuId::Sharing;
            let _ = updates.send(Input::Runtime(Update::Menu { menu, rows }));
        });
    }

    /// Every account's limits asked of its provider again, off the chat loop, as the desktop's
    /// refresh button says "Refreshing…" until they land.
    fn refresh_usage(&self) {
        self.tell(Update::Notice("Refreshing…".to_string()));
        let work = self.work.clone();
        self.tell_off_loop(async move {
            let rows = usage::read(&work, true).await;
            let menu = MenuId::Usage;
            Update::Menu { menu, rows }
        });
    }

    /// Off the chat loop, so a slow owner holds up no other intent. A notice the read answers
    /// follows its rows.
    fn read_menu(&self, menu: MenuId) {
        let (work, home) = (self.work.clone(), self.home.clone());
        let (principal, updates) = (self.principal.clone(), self.updates.clone());
        let (local, node) = (self.local.clone(), self.node.clone());
        let (runtime, query, page) = (
            self.runtime.clone(),
            self.pack_query.clone(),
            self.pack_page,
        );
        self.spawn(async move {
            let (rows, notice) = match menu {
                MenuId::Packs => {
                    match packs::read(&work, &home, &principal, &runtime, &query, page).await {
                        Ok((rows, notice)) => (Ok(rows), notice),
                        Err(off) => (Err(off), None),
                    }
                }
                MenuId::Usage => (usage::read(&work, false).await, None),
                MenuId::Nodes => (nodes::rows(&home, &local, &principal).await, None),
                MenuId::Sharing => (sharing::rows(&work, &node).await, None),
                _ => (menus::read_menu(&work, &home, &principal, menu).await, None),
            };
            let _ = updates.send(Input::Runtime(Update::Menu { menu, rows }));
            if let Some(notice) = notice {
                let _ = updates.send(Input::Runtime(Update::Notice(notice)));
            }
        });
    }

    fn read_profiles(&self, agent: String) {
        let (work, principal) = (self.work.clone(), self.principal.clone());
        self.tell_off_loop(async move {
            let rows = menus::read_profiles(&work, &principal, &agent).await;
            let menu = MenuId::Profiles;
            Update::Menu { menu, rows }
        });
    }

    fn save_prefs(&self, prefs: Prefs) {
        let (home, updates) = (self.home.clone(), self.updates.clone());
        self.spawn(async move {
            let failed = nuclei::task::spawn_blocking(move || prefs::save_prefs(&home, prefs))
                .await
                .err()
                .map(|e| e.to_string());
            if let Some(error) = failed {
                let notice = format!("could not save the shell preferences: {error}");
                let _ = updates.send(Input::Runtime(Update::Notice(notice)));
            }
        });
    }

    /// One read at a time, off the chat loop, as `reread_work` reads: a slow git diff holds up
    /// no other intent, and one asked for while a read is out runs after it lands, so the
    /// newest answer lands last.
    fn read_tree(&mut self) {
        if self.reading_tree {
            self.tree_again = true;
            return;
        }
        let Some(tree) = self.tree.clone() else {
            let unread = "no working directory to read".to_string();
            return self.tell(Update::WorkingTree(Err(unread)));
        };
        self.reading_tree = true;
        let done = self.watching.clone();
        self.spawn(async move {
            let read = git::diff_to_remote(&tree).await;
            let _ = done.send(Watched::Tree(read.map(|diff| git_changes(&diff))));
        });
    }

    /// Runs a `!` command as the user in the working tree. A node switch or a lost node stops
    /// it; a closing shell leaves it to `Groups::end_all`.
    fn run_shell(&mut self, id: u64, command: String) {
        let stop = CancellationToken::new();
        self.shells.insert(id, stop.clone());
        let (tree, updates) = (self.tree.clone(), self.updates.clone());
        let groups = self.groups.clone();
        self.spawn(async move {
            bang::run(tree.as_deref(), id, &command, stop, &groups, &updates).await;
        });
    }

    fn stop_shell(&mut self, id: u64) {
        if let Some(stop) = self.shells.remove(&id) {
            stop.cancel();
        }
    }

    /// The source waits for what it started as it ends, so its `!` commands stop first.
    fn stop_shells(&mut self) {
        for (_, stop) in self.shells.drain() {
            stop.cancel();
        }
    }

    /// Stops the `!` commands as the source ends for a switch. A closing shell's are hung up by
    /// `Groups::end_all`, which an interrupt from here would race; off unix it hangs up none.
    fn leave_shells(&mut self, switching: bool) {
        if switching || cfg!(not(unix)) {
            self.stop_shells();
        }
    }

    /// One reread at a time, off the chat loop: a change while one is out asks for one more.
    fn reread_work(&mut self) {
        let Ok(work) = &self.work else {
            return;
        };
        if self.reading {
            self.again = true;
            return;
        }
        self.reading = true;
        let (work, subscribe, done) = (work.clone(), !self.live, self.watching.clone());
        let sessions = self.open.iter().cloned().collect();
        self.spawn(async move {
            let read = read_work(work, subscribe, sessions).await;
            let _ = done.send(Watched::Read(Box::new(read)));
        });
    }

    fn reread_prompts(&mut self) {
        let Ok(work) = self.work.clone() else {
            return;
        };
        if self.asking {
            self.ask_again = true;
            return;
        }
        self.asking = true;
        let subscribe = !self.questions_live;
        let (node, done) = (self.principal.clone(), self.watching.clone());
        self.spawn(async move {
            let asked = read_asked(work, node, subscribe).await;
            let _ = done.send(Watched::Asked(Box::new(asked)));
        });
    }

    /// The sent replies' requests, read again off the chat loop. A failed read waits for the
    /// next change.
    fn reread_replies(&mut self) {
        let Ok(work) = self.work.clone() else {
            return;
        };
        if self.replies.is_empty() {
            return;
        }
        let docs: Vec<String> = self.replies.iter().map(|(doc, _)| doc.clone()).collect();
        let done = self.watching.clone();
        self.spawn(async move {
            if let Ok(rows) = read_requests(&work.access(), &docs).await {
                let _ = done.send(Watched::Replied(rows));
            }
        });
    }

    /// A sent reply that ended is no longer followed, and one the runtime failed is told with
    /// its reason.
    fn replied(&mut self, rows: Vec<AgentRequestRow>) {
        for row in rows {
            let Some(state) = row.lifecycle_state.filter(|state| state.is_terminal()) else {
                continue;
            };
            let sent = self
                .replies
                .iter()
                .position(|(doc, _)| row.doc_id.as_ref() == Some(doc));
            let Some(at) = sent else {
                continue;
            };
            let (_, title) = self.replies.remove(at);
            if state == RequestLifecycleState::Failed {
                let why = row.failure_reason.unwrap_or_default();
                self.tell(Update::Notice(format!(
                    "your answer to \"{title}\" failed: {why}"
                )));
            }
        }
    }

    fn watched(&mut self, event: Watched) {
        match event {
            Watched::Changed(Feed::Work, _) => self.reread_work(),
            Watched::Changed(Feed::Questions, _) => self.reread_prompts(),
            Watched::Changed(Feed::Chat(collection), change) => {
                if collection == "InferenceCall" {
                    self.calls_changed(Some(&change));
                }
                // A turn starting or ending, or a session starting, subscribes the views again
                // once their feed has ended.
                if matches!(collection, "AgentRequest" | "AgentSession") {
                    if !self.live {
                        self.reread_work();
                    }
                    if !self.questions_live {
                        self.reread_prompts();
                    }
                    if collection == "AgentRequest" {
                        self.reread_replies();
                    }
                }
                self.reread_chat(stale(&self.principal, collection, Some(&change)));
            }
            Watched::Ended(Feed::Work, error) => {
                self.live = false;
                if let Some(error) = error {
                    self.tell(Update::Notice(not_live(&error)));
                }
                self.tell_jobs();
                self.tell_background();
            }
            Watched::Ended(Feed::Questions, error) => {
                self.questions_live = false;
                self.tell(Update::Notice(prompts_not_live(error.as_deref())));
            }
            // The next action that may change the agents reads them and subscribes again.
            Watched::Ended(Feed::Readiness, _) => self.readiness_live = false,
            Watched::Renew(Feed::Readiness) => {
                self.readiness_live = false;
                self.reread_agents();
            }
            Watched::Changed(Feed::Readiness, _) | Watched::Configured => self.reread_agents(),
            Watched::VoiceEnded(id) => self.voice_ended(id),
            Watched::Agents(read) => self.agents_read(*read),
            // The loop ends the source on it: the shell has no chat without its feed.
            Watched::Ended(Feed::Chat(collection), _) => {
                self.chat_live.remove(collection);
            }
            Watched::Renew(Feed::Work) => {
                self.live = false;
                self.reread_work();
            }
            Watched::Renew(Feed::Questions) => {
                self.questions_live = false;
                self.reread_prompts();
            }
            Watched::Renew(Feed::Chat(collection)) => {
                self.chat_live.remove(collection);
                self.reread_chat(stale(&self.principal, collection, None));
            }
            // A feed that failed to open is tried again with the next renewal of another.
            Watched::Renewed => {
                if self.feed_failed {
                    self.reread_chat(Stale::default());
                }
            }
            Watched::Read(read) => self.landed(*read),
            Watched::Asked(asked) => self.asked(*asked),
            Watched::Replied(rows) => self.replied(rows),
            Watched::Chatted(read) => self.chatted(*read),
            Watched::Unended(Ok(rows)) => self.tell_ended(rows),
            Watched::Unended(Err(error)) => self.tell(Update::Notice(error)),
            Watched::ChatDue => {
                self.chat_resting = false;
                if let Some(stale) = self.chat_again.take() {
                    self.reread_chat(stale);
                }
            }
            Watched::NodeDue => {
                self.node_waiting = false;
                let owed = self.chat_again.take().unwrap_or_default();
                self.reread_chat(owed.and(Stale {
                    node: true,
                    ..Default::default()
                }));
            }
            Watched::Tree(tree) => {
                self.reading_tree = false;
                self.tell(Update::WorkingTree(tree));
                if std::mem::take(&mut self.tree_again) {
                    self.read_tree();
                }
            }
            // Uncancelled, it is the waiting sign-in's: only its answer or a cancel frees the
            // slot a newer one would need.
            Watched::SignedIn(cancel, signed) => {
                if !cancel.is_cancelled() {
                    self.signing_in = None;
                    self.tell(Update::SignedIn(signed));
                }
            }
            Watched::PackChanged => {
                self.read_menu(MenuId::Packs);
                self.reread_agents();
            }
        }
    }

    /// The tool approvals waiting in this home, oldest first.
    fn waiting_approvals(&self) -> Vec<Request> {
        let approvals = self.approvals.as_ref();
        approvals.map(Approvals::waiting).unwrap_or_default()
    }

    /// Resolves originating agent and session labels for an approval shown
    /// outside its own session tab.
    fn prompt_origin(&self, request: &Request) -> approvals::PromptOrigin {
        let agent = request.binding().map(|binding| {
            let did = &binding.scope.workspace.agent_did;
            self.told_agents
                .iter()
                .find(|agent| agent.id == *did)
                .map(|agent| agent.name.clone())
                .unwrap_or_else(|| did.clone())
        });
        let session = request.session_id.as_deref().map(|id| {
            self.listed
                .iter()
                .find(|session| session.id == id)
                .map(|session| session.name.clone())
                .unwrap_or_else(|| id.to_owned())
        });
        approvals::PromptOrigin { agent, session }
    }

    /// The open questions read, followed until their feed ends; a failed read keeps the last list.
    fn asked(&mut self, asked: Asked) {
        self.asking = false;
        match asked.question_changes {
            Some(Ok(changes)) => {
                self.questions_live = true;
                let watching = self.watching.clone();
                self.runtime
                    .spawn(forward(changes, Feed::Questions, watching));
            }
            Some(Err(error)) => self.tell(Update::Notice(prompts_not_live(Some(&error)))),
            None => {}
        }
        match asked.questions {
            Ok(questions) => {
                self.questions = questions;
                self.tell_prompts();
            }
            Err(error) => self.tell(Update::Notice(format!("questions: {error}"))),
        }
        if std::mem::take(&mut self.ask_again) {
            self.reread_prompts();
        }
    }

    /// The User this shell signs as, to whom core questions are put.
    fn reader(&self) -> String {
        let reader = self.work.as_ref().ok();
        reader
            .and_then(|work| work.access().actor_did())
            .unwrap_or_default()
    }

    /// Resolves originating agent and session labels for a core question shown outside its tab.
    fn question_origin(&self, asked: &QuestionView) -> approvals::PromptOrigin {
        let agent = self
            .told_agents
            .iter()
            .find(|agent| agent.id == asked.asker_did)
            .map(|agent| agent.name.clone())
            .or_else(|| Some(asked.asker_did.clone()));
        let session = asked.session_id.as_deref().map(|id| {
            self.listed
                .iter()
                .find(|session| session.id == id)
                .map(|session| session.name.clone())
                .unwrap_or_else(|| id.to_owned())
        });
        approvals::PromptOrigin { agent, session }
    }

    /// The waiting tool approvals and open core questions, as each session's prompts and its
    /// subagents' rows, each where it changed.
    fn tell_prompts(&mut self) {
        let approvals = self.waiting_approvals();
        let reader = self.reader();
        let prompts = |session: &str| work::prompts(&approvals, &self.questions, &reader, session);
        for session in &self.open {
            let prompts = prompts(session);
            let told = self.told.get(session).map_or(&[][..], Vec::as_slice);
            if told != prompts.as_slice() {
                self.told.insert(session.clone(), prompts.clone());
                self.tell(Update::Prompts {
                    session: session.clone(),
                    prompts,
                });
            }
        }
        let global = work::prompts_where(
            &approvals,
            &self.questions,
            &reader,
            |request| work::is_unclaimed(request, &self.open, &self.parents),
            |request| Some(self.prompt_origin(request)),
            |asked| work::question_is_unclaimed(asked, &self.open, &self.parents),
            |asked| Some(self.question_origin(asked)),
        );
        if self.told_global != global {
            self.told_global = global.clone();
            self.tell(Update::GlobalPrompts(global));
        }
        let asking = |child: &&String| !prompts(child).is_empty();
        let waiting = self.parents.keys().filter(asking).cloned().collect();
        if waiting != self.waiting {
            self.waiting = waiting;
            let parents = self.open.iter();
            for session in parents.filter(|open| self.children.contains_key(*open)) {
                self.tell(Update::Running {
                    session: session.clone(),
                    rows: self.running(session),
                });
            }
        }
    }

    fn landed(&mut self, read: Read) {
        self.reading = false;
        match read.changes {
            Some(Ok(changes)) => {
                self.live = true;
                self.runtime
                    .spawn(forward(changes, Feed::Work, self.watching.clone()));
            }
            Some(Err(error)) => self.tell(Update::Notice(not_live(&error))),
            None => {}
        }
        if let Some(error) = self.jobs.take(read.jobs, read.at) {
            self.tell(Update::Notice(format!("jobs: {error}")));
        }
        self.tell_jobs();
        if let Some(error) = self.background.take(read.background, read.at) {
            self.tell(Update::Notice(format!("background calls: {error}")));
        }
        self.tell_background();
        for session in &self.open {
            self.tell(Update::Running {
                session: session.clone(),
                rows: self.running(session),
            });
        }
        if std::mem::take(&mut self.again) {
            self.reread_work();
        }
    }

    /// `live` while subscribed and the view's last read held, else when its rows were read.
    fn as_of<T>(&self, shown: &Shown<T>) -> String {
        match shown.read {
            None => "off".to_string(),
            Some(_) if self.live && !shown.failed => "live".to_string(),
            Some(read) => format!("as of {}", work::clock(read)),
        }
    }

    fn tell_jobs(&self) {
        self.tell(Update::Jobs {
            jobs: self.jobs.rows.clone(),
            as_of: self.as_of(&self.jobs),
        });
    }

    fn tell_background(&self) {
        self.tell(Update::Background {
            calls: self.background.rows.clone(),
            as_of: self.as_of(&self.background),
        });
    }

    /// The session's subagents, each waiting on the user saying so, then its jobs.
    fn running(&self, session: &str) -> Vec<Running> {
        let children = self.children.get(session).into_iter().flatten();
        let children = children.map(|row| {
            let mut row = match &row.opens {
                Opens::Agent(child) if self.waiting.contains(child) => Running {
                    status: "waiting for you".to_string(),
                    state: RunState::Waiting,
                    ..row.clone()
                },
                _ => row.clone(),
            };
            if row.state == RunState::Working {
                if let Opens::Agent(child) = &row.opens {
                    if let Some(activity) = self.activities.get(child) {
                        row.status = activity.clone();
                    }
                }
            }
            row
        });
        let jobs = self.jobs.rows.iter();
        let jobs = jobs.filter(|job| job.session == session && job.ended.is_none());
        let jobs = jobs.map(|job| Running {
            name: job.name.clone(),
            job: job.title.clone(),
            status: job.status.clone(),
            state: RunState::Working,
            opens: Opens::Workflow(job.address.clone()),
        });
        children.chain(jobs).collect()
    }

    fn child_scopes(&self, session: &str) -> Vec<SessionScope> {
        let store = self.store.snapshot();
        self.children
            .get(session)
            .into_iter()
            .flatten()
            .filter_map(|row| match (&row.opens, row.state) {
                (Opens::Agent(child), RunState::Working) => {
                    let requester_did = store
                        .sessions
                        .iter()
                        .find(|listed| {
                            listed.node_did == self.principal && listed.session_id == *child
                        })
                        .and_then(|listed| listed.requester_did.clone());
                    Some(SessionScope {
                        node_did: self.principal.clone(),
                        session_id: child.clone(),
                        requester_did,
                    })
                }
                _ => None,
            })
            .collect()
    }

    /// Stores the latest child activities and returns the parents whose row changed.
    fn apply_activities(
        &mut self,
        activities: RapidHashMap<String, Option<String>>,
    ) -> RapidHashSet<String> {
        let mut parents = RapidHashSet::new();
        for (child, activity) in activities {
            let previous = self.activities.get(&child).cloned();
            let changed = match activity {
                Some(activity) if previous.as_deref() != Some(activity.as_str()) => {
                    self.activities.insert(child.clone(), activity);
                    true
                }
                Some(_) => false,
                None => self.activities.remove(&child).is_some(),
            };
            if changed {
                if let Some(parent) = self.parents.get(&child) {
                    parents.insert(parent.clone());
                }
            }
        }
        parents
    }

    /// A chat subscription opened for `collection` goes live; why one failed is returned to tell.
    fn chat_watched(
        &mut self,
        collection: &'static str,
        changes: Option<Result<Changes, String>>,
        subscribed: nuclei::time::Instant,
    ) -> Option<String> {
        match changes? {
            Ok(changes) => {
                self.chat_live.insert(collection);
                if let Ok(work) = self.work.clone() {
                    let (runtime, node) = (self.runtime.clone(), self.principal.clone());
                    let watching = self.watching.clone();
                    self.runtime.spawn(forward_chat(
                        work, runtime, node, collection, changes, subscribed, watching,
                    ));
                }
                if collection == "AgentRequest" {
                    self.reread_replies();
                }
                None
            }
            Err(error) => {
                self.feed_failed = true;
                Some(error)
            }
        }
    }

    /// One reread at a time, off the chat loop, as `reread_work` reads: a change while one is
    /// out asks for one more, which reads all that the changes since made stale. While the
    /// back-off after a failed read of the node is pending, reads of the node and its scopes
    /// wait for it (`ObserverResync.startable`, `collectionStartable`).
    fn reread_chat(&mut self, mut stale: Stale) {
        let Ok(work) = self.work.clone() else {
            return;
        };
        if self.node_waiting && stale.sessions() {
            let node = std::mem::take(&mut stale.node);
            let scopes = std::mem::take(&mut stale.scopes);
            self.owe(Stale {
                node,
                scopes,
                ..Default::default()
            });
            let touched = stale.all_touched || !stale.touched.is_empty();
            if !touched && !stale.transcripts && !stale.activities && !stale.context {
                return;
            }
        }
        if self.chatting || self.chat_resting {
            return self.owe(stale);
        }
        // This read opens the failed feeds again, so it reads all that they would have told.
        if std::mem::take(&mut self.feed_failed) {
            self.calls_changed(None);
            stale.transcripts = true;
            stale.activities = true;
            stale.context = true;
            stale.all_touched = true;
            // A session or request change missed while its feed was down is only in the node's
            // rows. A pending node read, held back above, reads them.
            let fed = |collection| self.chat_live.contains(collection);
            stale.node |= !self.node_waiting && !(fed("AgentSession") && fed("AgentRequest"));
        }
        let subscribe = CHAT
            .into_iter()
            .filter(|collection| !self.chat_live.contains(collection));
        let subscribe: Vec<_> = subscribe.collect();
        let asking = self.chats.iter().map(|(session, chat)| Asking {
            session: session.clone(),
            requester: chat.requester.clone(),
            opened: chat.opened,
            next: chat.next,
            told: chat.queued.as_ref().map(|told| !told.is_empty()),
            children: self.child_scopes(session),
            calls: chat.calls,
            context_read: chat.context_read,
        });
        let asking: Vec<_> = asking.filter(|asked| stale.concerns(asked)).collect();
        // A change to sessions that are not open reads nothing, so no rest may follow it.
        if subscribe.is_empty() && !stale.sessions() && asking.is_empty() {
            return;
        }
        self.chatting = true;
        self.chat_began = nuclei::time::Instant::now();
        if stale.sessions() {
            self.read_ended();
        }
        let (node, store) = (self.principal.clone(), self.store.clone());
        let (edits, done) = (self.edits.clone(), self.watching.clone());
        self.spawn(async move {
            let read = read_chat(work, node, stale, subscribe, store, asking, edits).await;
            let _ = done.send(Watched::Chatted(Box::new(read)));
        });
    }

    /// Reads the requests the shell sent whose end it has not read, beside any other read.
    fn read_ended(&mut self) {
        let Ok(work) = self.work.clone() else {
            return;
        };
        if self.unended.is_empty() {
            return;
        }
        let requests = self.unended.clone();
        let (node, done) = (self.principal.clone(), self.watching.clone());
        self.spawn(async move {
            let read = unended_requests(&work.access(), &node, requests).await;
            let _ = done.send(Watched::Unended(read));
        });
    }

    fn chatted(&mut self, read: ChatRead) {
        self.chatting = false;
        let mut failed = None;
        for (collection, changes) in read.changes {
            if let Some(error) = self.chat_watched(collection, changes, read.subscribed) {
                failed.get_or_insert(error);
            }
        }
        if let Some(error) = failed {
            self.tell(Update::Notice(chat_not_live(&error)));
        }
        let settled = read.scopes.as_ref().map(|(_, settled)| *settled);
        let published = match read.node {
            Some((node, error)) => self.node_settled(node, error),
            None => settled == Some(CollectionSettlement::Published),
        };
        if published {
            self.tell_sessions();
            self.tell_recaps();
            self.tell_turns();
        }
        for session in read.sessions {
            self.chatted_session(session);
        }
        self.voice_turn_ended();
        if let Some((scopes, settled)) = read.scopes {
            let again = match requeue(settled) {
                Requeue::Nothing => None,
                Requeue::Parts => Some(Stale {
                    scopes,
                    ..Default::default()
                }),
                Requeue::Node => Some(Stale {
                    node: true,
                    ..Default::default()
                }),
            };
            if let Some(again) = again {
                self.owe(again);
            }
        }
        let runnable = self
            .chat_again
            .as_ref()
            .is_some_and(|owed| self.runnable(owed));
        if runnable {
            self.chat_resting = true;
            let rest = self.chat_began.elapsed().clamp(CHAT_REST, CHAT_REST_MAX);
            let due = self.watching.clone();
            self.spawn(async move {
                nuclei::select! {
                    () = nuclei::time::sleep(rest) => {
                        let _ = due.send(Watched::ChatDue);
                    }
                    () = due.closed() => {}
                }
            });
        } else if !self.node_waiting {
            self.chat_again = None;
        }
    }

    /// Whether `reread_chat` would read anything of `owed` now, so that it is worth a rest.
    fn runnable(&self, owed: &Stale) -> bool {
        self.feed_failed
            || CHAT
                .into_iter()
                .any(|collection| !self.chat_live.contains(collection))
            || !self.node_waiting && owed.sessions()
            || self
                .chats
                .keys()
                .any(|session| owed.names(session, &self.child_scopes(session)))
    }

    /// Counts a model call change for the open sessions `change` names, or for every one when
    /// there is none to go by.
    fn calls_changed(&mut self, change: Option<&Value>) {
        let named = named_sessions("InferenceCall", change);
        for (session, chat) in &mut self.chats {
            let changed = named
                .as_ref()
                .is_none_or(|named| named.contains(&session.as_str()));
            if changed {
                chat.calls += 1;
            }
        }
    }

    /// Adds `stale` to what the next chat read reads.
    fn owe(&mut self, stale: Stale) {
        self.chat_again = Some(self.chat_again.take().unwrap_or_default().and(stale));
    }

    /// Tells a failed read of the node once per streak of failures and asks for the read
    /// `ObserverResync.retry` names; true when it published.
    fn node_settled(&mut self, settled: Settlement, error: Option<String>) -> bool {
        let failures = std::mem::take(&mut self.node_failures);
        let repeated = failures > 0 && settled == Settlement::TransportFailed;
        if let Some(error) = error.filter(|_| !repeated) {
            self.tell(Update::Notice(error));
        }
        match retry(settled) {
            Retry::Nothing => {}
            Retry::Now => self.owe(Stale {
                node: true,
                ..Default::default()
            }),
            Retry::Backoff => {
                self.node_failures = failures.saturating_add(1);
                self.node_waiting = true;
                let (due, delay) = (self.watching.clone(), snapshot_retry_delay(failures));
                self.spawn(async move {
                    nuclei::select! {
                        () = nuclei::time::sleep(delay) => {
                            let _ = due.send(Watched::NodeDue);
                        }
                        () = due.closed() => {}
                    }
                });
            }
        }
        settled == Settlement::Published
    }

    /// A read for an earlier opening of its tab is older than that opening told, so it tells
    /// nothing.
    fn chatted_session(&mut self, read: SessionRead) {
        let SessionRead {
            session,
            opened,
            transcript,
            edits,
            live,
            children,
            activities,
            context,
            context_read,
            queue,
        } = read;
        let Some(chat) = self.chats.get_mut(&session) else {
            return;
        };
        if chat.opened != opened {
            return;
        }
        self.edits.extend(edits);
        chat.context_read = context_read.or(chat.context_read);
        match transcript {
            Some(Ok(transcript)) => {
                chat.next = transcript.next;
                self.tell_lines(&session, transcript.lines);
            }
            Some(Err(error)) => self.tell(Update::Notice(error)),
            None => {}
        }
        if let Some(context) = context {
            let session = session.clone();
            self.tell(Update::Context { session, context });
        }
        match live {
            Ok(lines) => self.tell_live(&session, lines),
            Err(error) => self.tell(Update::Notice(error)),
        }
        match children {
            Some(Ok(children)) => self.tell_children(&session, &children, false),
            Some(Err(error)) => self.tell(Update::Notice(error)),
            None => {}
        }
        let changed = self.apply_activities(activities);
        if changed.contains(&session) {
            let rows = self.running(&session);
            self.tell(Update::Running {
                session: session.clone(),
                rows,
            });
        }
        self.tell_queue(&session, queue);
    }

    /// The session's queue, when it differs from what its tab was last told. A failed read
    /// would repeat on every reread, so it is logged and not noticed.
    fn tell_queue(&mut self, session: &str, read: Option<Result<queue::Read, String>>) {
        let (snapshot, entries) = match read {
            Some(Ok(read)) => read,
            Some(Err(error)) => {
                tracing::warn!(session, %error, "reading the session's queue failed");
                return;
            }
            None => return,
        };
        let Some(chat) = self.chats.get_mut(session) else {
            return;
        };
        chat.queue = Some(snapshot);
        let told = chat.queued.as_deref().unwrap_or(&[]);
        let changed = told != entries.as_slice();
        chat.queued = Some(entries.clone());
        if changed {
            let session = session.to_string();
            self.tell(Update::Queue { session, entries });
        }
    }

    /// The sessions list, when it changed.
    fn tell_sessions(&mut self) {
        let listed = items::sessions(&self.store.snapshot(), &self.principal, today());
        if listed != self.listed {
            self.listed = listed.clone();
            self.tell(Update::Sessions(listed));
        }
    }

    /// Each open session's recap, when it differs from what its tab was last told.
    fn tell_recaps(&mut self) {
        let snapshot = self.store.snapshot();
        let mut changed = Vec::new();
        for (session, chat) in &mut self.chats {
            let recap = items::recap(&snapshot, &self.principal, session);
            if chat.recap != recap {
                chat.recap = recap.clone();
                changed.push(Update::Recap {
                    session: session.clone(),
                    recap,
                });
            }
        }
        for update in changed {
            self.tell(update);
        }
    }

    /// Each unended request that ended is no longer read, and one the runtime never claimed is
    /// told ended: the session never publishes its message.
    fn tell_ended(&mut self, rows: Vec<AgentRequestRow>) {
        for row in rows {
            let terminal = RequestLifecycleState::is_terminal;
            if !row.lifecycle_state.is_some_and(terminal) {
                continue;
            }
            self.unended.remove(&row.request_id);
            let (Some(session), Some(ending)) = (row.session_id.clone(), ended_unclaimed(&row))
            else {
                continue;
            };
            let request = row.request_id;
            self.tell(Update::Ended {
                session,
                request,
                ending,
            });
        }
    }

    /// Each open session's turn that ended, with why when it failed, then any that started.
    fn tell_turns(&mut self) {
        let mut told = Vec::new();
        let store = self.store.snapshot();
        for (session, chat) in &mut self.chats {
            let now = turn_of(&store, &self.principal, &self.interrupted, session);
            if chat.turn == now {
                continue;
            }
            if let Some(turn) = chat.turn.take() {
                let failed = failure(&store, &turn);
                let session = session.clone();
                told.push(Update::TurnEnded { session, turn });
                told.extend(failed.map(Update::Notice));
            }
            if let Some(turn) = now.clone() {
                let session = session.clone();
                told.push(Update::Turn { session, turn });
            }
            chat.turn = now;
        }
        for update in told {
            self.tell(update);
        }
    }

    /// Each line that is new or differs from the one its tab shows.
    fn tell_lines(&mut self, session: &str, lines: Vec<ChatLine>) {
        let Some(chat) = self.chats.get_mut(session) else {
            return;
        };
        let mut told = Vec::new();
        for line in lines {
            let id = line.item.clone().unwrap_or_default();
            if chat.lines.get(&id) == Some(&line) {
                continue;
            }
            voice::tap(&mut self.speaking, session, &line);
            chat.lines.insert(id, line.clone());
            let session = session.to_string();
            told.push(Update::Item { session, line });
        }
        for update in told {
            self.tell(update);
        }
    }

    /// A running turn's text arrives whole: what it added to the line its tab shows is told
    /// as a delta, and anything else replaces the line.
    fn tell_live(&mut self, session: &str, lines: Vec<ChatLine>) {
        let Some(chat) = self.chats.get_mut(session) else {
            return;
        };
        let mut told = Vec::new();
        for line in lines {
            let id = line.item.clone().unwrap_or_default();
            voice::tap(&mut self.speaking, session, &line);
            let shown = chat.lines.get(&id).filter(|shown| shown.tone == line.tone);
            let added = shown.and_then(|shown| line.text.strip_prefix(shown.text.as_str()));
            let session = session.to_string();
            match added {
                Some("") => {}
                Some(added) => told.push(Update::Delta {
                    session,
                    item: id.clone(),
                    text: added.to_string(),
                    tone: line.tone,
                }),
                None => told.push(Update::Item {
                    session,
                    line: line.clone(),
                }),
            }
            chat.lines.insert(id, line);
        }
        for update in told {
            self.tell(update);
        }
    }

    /// The session's own subagents, oldest first; its rows are told when they changed, or
    /// `always`.
    fn tell_children(&mut self, session: &str, caused: &[CausedSession], always: bool) {
        let own = caused
            .iter()
            .filter(|child| child.caused_by_scope.session_id == session);
        let mut rows = Vec::new();
        let mut parents_changed = false;
        for child in own {
            let parent = session.to_string();
            if self
                .parents
                .insert(child.scope.session_id.clone(), parent.clone())
                .as_deref()
                != Some(parent.as_str())
            {
                parents_changed = true;
            }
            rows.push(items::subagent(child, &self.agents, &self.told_agents));
        }
        let changed = self.children.get(session) != Some(&rows);
        self.children.insert(session.to_string(), rows);
        if changed || always {
            self.tell(Update::Running {
                session: session.to_string(),
                rows: self.running(session),
            });
        }
        if parents_changed {
            self.tell_prompts();
        }
    }

    /// A continued session is in use again, so it rejoins the sessions list, which the change
    /// this writes rereads. Refused, it opens all the same.
    async fn unarchive(&mut self, access: &ConfigAccess, session: &str) {
        let restore = SessionArchiveInput {
            session: SessionRef {
                node_did: self.principal.clone(),
                session_id: session.to_string(),
                requester_did: None,
            },
            expected_revision: None,
            archived: false,
        };
        let restored = async {
            let signer = access.client_signer()?;
            anyhow::Ok(
                gents_session::operations::session::set_archived(access, &signer, &restore).await?,
            )
        };
        if let Err(error) = restored.await {
            let why = format!("Could not unarchive this session: {error:#}");
            self.tell(Update::Notice(why));
        }
    }

    /// Reads the session afresh: its running turn, which is told first so the shell never
    /// draws its card, then its transcript, the turn's text so far and its subagents.
    async fn open(&mut self, session: String) {
        let work = match self.work.clone() {
            Ok(work) => work,
            Err(message) => return self.tell(Update::OpenFailed { session, message }),
        };
        let access = work.access();
        let captured = self.store.capture_read();
        let fresh = match load_active_node_snapshot_on(&access, &self.principal).await {
            Ok(fresh) => fresh,
            Err(error) => {
                let message = format!("{error:#}");
                return self.tell(Update::OpenFailed { session, message });
            }
        };
        if !self
            .store
            .replace_reloaded_snapshot_at_read(&captured, fresh.clone())
        {
            self.reread_chat(Stale {
                node: true,
                ..Default::default()
            });
        }
        let listed = fresh
            .sessions
            .iter()
            .find(|row| row.node_did == self.principal && row.session_id == session);
        let selected = if listed.is_none() {
            match load_agent_session_owner(&access, &self.principal, &session).await {
                Ok(row) => row,
                Err(error) => {
                    let message = format!("{error:#}");
                    return self.tell(Update::OpenFailed { session, message });
                }
            }
        } else {
            None
        };
        let found = listed.or_else(|| selected.as_ref().map(|row| &row.session));
        if let Some(name) = found.and_then(items::session_name) {
            let session = session.clone();
            self.tell(Update::Named { session, name });
        }
        let archived = found.is_some_and(|row| row.archived_at.is_some());
        let first = self.chats.get(&session).is_none_or(|chat| chat.opened == 0);
        if first && archived && self.continued.as_ref() == Some(&session) {
            self.unarchive(&access, &session).await;
        }
        let kept = self
            .chats
            .get(&session)
            .and_then(|chat| chat.requester.clone());
        let requester = found.and_then(|row| row.requester_did.clone()).or(kept);
        let asked = Asking {
            session: session.clone(),
            requester: requester.clone(),
            opened: 0,
            next: 0,
            told: None,
            children: Vec::new(),
            calls: self.chats.get(&session).map_or(0, |chat| chat.calls),
            context_read: None,
        };
        let every = Stale {
            node: true,
            transcripts: true,
            context: true,
            all_touched: true,
            ..Default::default()
        };
        let node = &self.principal;
        let read = read_session(&access, node, &fresh, asked, &every, &self.edits).await;
        let turn = turn_of(&fresh, &self.principal, &self.interrupted, &session);
        let transcript = match read.transcript {
            Some(Ok(transcript)) => transcript,
            Some(Err(error)) => {
                return self.tell(Update::OpenFailed {
                    session,
                    message: error,
                })
            }
            None => items::Transcript::default(),
        };
        self.edits.extend(read.edits);
        if self.open.insert(session.clone()) {
            self.reread_work();
        }
        let chat = self.chats.entry(session.clone()).or_default();
        chat.opened += 1;
        chat.queue = None;
        chat.queued = None;
        chat.recap = None;
        chat.requester = requester;
        chat.context_read = read.context_read;
        chat.next = transcript.next;
        chat.turn = turn.clone();
        let shown = transcript.lines.iter();
        let shown = shown.map(|line| (line.item.clone().unwrap_or_default(), line.clone()));
        chat.lines = shown.collect();
        if let Some(turn) = turn {
            let session = session.clone();
            self.tell(Update::Turn { session, turn });
        }
        let lines = transcript.lines.into_iter();
        let lines = lines.flat_map(|line| [line, blank()]).collect();
        let opened = session.clone();
        self.tell(Update::Opened {
            session: opened,
            lines,
        });
        if let Some(context) = read.context {
            let session = session.clone();
            self.tell(Update::Context { session, context });
        }
        match read.live {
            Ok(lines) => self.tell_live(&session, lines),
            Err(error) => self.tell(Update::Notice(error)),
        }
        match read.children {
            Some(Ok(children)) => self.tell_children(&session, &children, true),
            Some(Err(error)) => {
                self.tell(Update::Notice(error));
                let rows = self.running(&session);
                let session = session.clone();
                self.tell(Update::Running { session, rows });
            }
            None => {}
        }
        let changed = self.apply_activities(read.activities);
        if changed.contains(&session) {
            let rows = self.running(&session);
            self.tell(Update::Running {
                session: session.clone(),
                rows,
            });
        }
        self.tell_queue(&session, read.queue);
        self.tell_recaps();
        // A new tab shows no prompts until it is told them.
        self.told.remove(&session);
        self.tell_prompts();
    }

    /// Answers the approval `item`. Another client may have answered it first, which the notice
    /// says; its panel goes as the queue drops it.
    async fn approve(&mut self, item: String, choice: ApprovalChoice) {
        if let Err(error) = approvals::answer(&self.home, item, choice).await {
            self.tell(Update::Notice(format!("{error:#}")));
        }
    }

    /// Reads the diff the approval `item` would make, from its call's recorded arguments and the
    /// file as it is now.
    fn read_approval_diff(&self, item: String) {
        let waiting = self.waiting_approvals();
        let request = waiting.into_iter().find(|request| request.id == item);
        let (work, node) = (self.work.clone(), self.principal.clone());
        let store = self.store.snapshot();
        let updates = self.updates.clone();
        self.spawn(async move {
            let diff = match (request, work) {
                (Some(request), Ok(work)) => {
                    let session = request.session_id.clone();
                    let listed = store.sessions.iter();
                    let mut listed = listed.filter(|row| Some(&row.session_id) == session.as_ref());
                    let requester = listed.next().and_then(|row| row.requester_did.clone());
                    work::approval_diff(&work.access(), &node, requester.as_deref(), request)
                        .await
                        .map_err(|error| format!("no diff to show: {error:#}"))
                }
                (None, _) => Err("this approval no longer waits".to_string()),
                (_, Err(error)) => Err(error),
            };
            let _ = updates.send(Input::Runtime(Update::ApprovalDiff { item, diff }));
        });
    }

    /// The answer is a request the core question caused, sent without waiting: the claim
    /// decides it, the question's feed then drops the prompt, and a refusal ends the request
    /// with its reason.
    async fn reply(&mut self, item: &str, text: &str, picks: &[usize]) {
        let Ok(work) = self.work.clone() else {
            return;
        };
        let answered = async {
            use gents_session::operations::question as operations;
            let access = work.access();
            let asked = operations::get(&access, item)
                .await
                .map_err(|error| question::failure_on(error, item))?;
            let response = work::response_from(text, picks, &asked).map_err(anyhow::Error::msg)?;
            let prepared = operations::prepare_reply(&asked, response)
                .map_err(|error| question::failure_on(error, item))?;
            let receipt = question::send_reply(&access, prepared).await?;
            anyhow::Ok((receipt.request_doc_id, asked.title))
        };
        match answered.await {
            Ok(sent) => self.replies.push(sent),
            Err(error) => self.tell(Update::Notice(format!("{error:#}"))),
        }
        self.reread_prompts();
    }

    /// The node's enabled skills, sorted by name, narrowed to the agent's context as admission
    /// narrows them.
    async fn read_skills(&mut self, agent: String) {
        let work = match self.work.clone() {
            Ok(work) => work,
            Err(off) => return self.skills_unread(agent, off),
        };
        let (access, node) = (work.access(), self.principal.clone());
        let read = async {
            let rows = query_collection_sorted(&access, SKILL_SPEC, &node).await?;
            let allowed = forms::skill::allowed(&access, &node, &agent).await?;
            anyhow::Ok((rows, allowed))
        };
        let (rows, allowed) = match read.await {
            Ok(read) => read,
            Err(error) => return self.skills_unread(agent, format!("{error:#}")),
        };
        let text = |row: &Value, field: &str| {
            let text = row[field].as_str().map(str::trim).unwrap_or_default();
            text.to_string()
        };
        let mut skills: Vec<_> = rows
            .iter()
            .filter(|row| row["enabled"] != Value::Bool(false))
            .map(|row| {
                (
                    text(row, "skill_id"),
                    text(row, "name"),
                    text(row, "description"),
                )
            })
            .filter(|(id, ..)| !id.is_empty() && allowed.contains(id))
            .map(|(id, name, about)| {
                let name = if name.is_empty() { id.clone() } else { name };
                (name, id, about)
            })
            .collect();
        skills.sort();
        let rows = skills.iter().map(|(name, id, about)| Skill {
            id: id.clone(),
            name: gents_documents::skills::skill_short_name(id).to_string(),
            about: if about.is_empty() { name } else { about }.clone(),
        });
        let rows = rows.collect();
        let ids = skills.into_iter().map(|(_, id, _)| id).collect();
        self.skills.insert(agent.clone(), ids);
        self.tell(Update::Skills {
            agent,
            skills: rows,
        });
    }

    /// An earlier read's rows are dropped, so a stale skill is neither shown nor sent.
    fn skills_unread(&mut self, agent: String, message: String) {
        self.skills.remove(&agent);
        self.tell(Update::Notice(message));
        self.tell(Update::Skills {
            agent,
            skills: Vec::new(),
        });
    }

    /// The session to start on: `session`, or a new one told as `Started`, which its first
    /// request makes.
    fn session_for(&mut self, tab: u64, session: Option<String>) -> String {
        session.unwrap_or_else(|| {
            let session = uuid::Uuid::new_v4().to_string();
            self.started.insert(session.clone());
            self.tell(Update::Started {
                tab,
                session: session.clone(),
            });
            session
        })
    }

    /// The folder a message to `session` names: the start folder for a session this shell
    /// started, else the one the session last worked in, which the `--continue`d session backs
    /// with the start folder. A steer names the running turn's own, as it joins no turn in
    /// another folder. A node on another computer is named none.
    async fn folder(
        &mut self,
        access: &ConfigAccess,
        session: &str,
        steer: bool,
    ) -> anyhow::Result<Option<String>> {
        if !self.node.local {
            return Ok(None);
        }
        if steer {
            let running = request_folder(access, &self.principal, session, true).await?;
            if let Some(folder) = running {
                return Ok(folder);
            }
        }
        if self.started.contains(session) {
            return Ok(self.launch.clone());
        }
        let latest = request_folder(access, &self.principal, session, false).await?;
        let continued = self.continued.as_deref() == Some(session);
        Ok(latest
            .flatten()
            .or_else(|| self.launch.clone().filter(|_| continued)))
    }

    /// A tab with no session gets one first, and `Started` either way. A refused turn is told
    /// as `StartFailed`; a sent one answers its session and request.
    async fn send(
        &mut self,
        tab: u64,
        session: Option<String>,
        agent: &str,
        text: String,
        (input, delivery): (RequestInput<RequestAttachment>, DeliveryChoice),
        request: Option<String>,
    ) -> Option<Sent> {
        let work = match self.work.clone() {
            Ok(work) => work,
            Err(message) => {
                self.tell(Update::StartFailed {
                    tab,
                    message,
                    request,
                });
                return None;
            }
        };
        if !self.shown_agents.iter().any(|shown| shown == agent) {
            let message = not_connected(agent);
            self.tell(Update::StartFailed {
                tab,
                message,
                request,
            });
            return None;
        }
        let session = self.session_for(tab, session);
        let steer = delivery == DeliveryChoice::Steer;
        let cwd = match self.folder(&work.access(), &session, steer).await {
            Ok(cwd) => cwd,
            Err(error) => {
                let message = format!("{error:#}");
                self.tell(Update::StartFailed {
                    tab,
                    message,
                    request,
                });
                return None;
            }
        };
        let resent = request
            .clone()
            .is_some_and(|sent| self.unended.insert(sent, session.clone()).is_some());
        let input = MessageSendInput {
            node_did: self.principal.clone(),
            session_id: Some(session.clone()),
            agent_did: Some(agent.to_owned()),
            content: text,
            request_id: request.clone(),
            input: RequestInput {
                cwd,
                unrestricted_run: self.unrestricted_agent.as_deref() == Some(agent),
                ..input
            },
            delivery,
            ..Default::default()
        };
        let submitted = submit(&work, &self.node.name, input).await;
        if self.open.insert(session.clone()) {
            self.reread_work();
            self.tell_prompts();
        }
        match submitted {
            Ok(submitted) => {
                let chat = self.chats.entry(session.clone()).or_default();
                chat.requester = chat.requester.take().or(submitted.requester_did);
                let queue = submitted.input.and_then(|input| input.queue);
                let queued = queue.is_some_and(|queue| queue.queued_after_request_id.is_some());
                let reply = Update::reply(
                    session.clone(),
                    submitted.request_id.clone(),
                    chat.turn.as_deref(),
                    queued,
                );
                if matches!(reply, Update::Turn { .. }) {
                    chat.turn = Some(submitted.request_id.clone());
                }
                self.tell(reply);
                // A resend makes no change when the runtime already holds its request, so only a
                // reread tells whether its turn and request already ended.
                if resent {
                    self.reread_chat(stale(&self.principal, "AgentRequest", None));
                }
                Some(Sent {
                    session,
                    request: submitted.request_id,
                    queued,
                })
            }
            Err(error) => {
                self.tell(Update::StartFailed {
                    tab,
                    message: format!("{error:#}"),
                    request,
                });
                None
            }
        }
    }

    /// Starts the hands-free conversation; one already running keeps going.
    async fn start_voice(&mut self, tab: u64, session: Option<String>, agent: String) {
        if self.speaking.is_some() {
            let running = "voice is already on; /voice off stops it".to_owned();
            return self.tell(Update::Notice(running));
        }
        let work = match self.work.clone() {
            Ok(work) => work,
            Err(message) => return self.tell(Update::Notice(message)),
        };
        let Some(host) = voice::media_host() else {
            let missing = "voice needs gents-media-host beside gents".to_owned();
            return self.tell(Update::Notice(missing));
        };
        let view = gents_documents::views::config::VoiceProfileList::new(&self.principal);
        let profiles = match work.access().read_view(&view).await {
            Ok(rows) => rows.into_iter().map(|row| row.document).collect(),
            Err(error) => {
                tracing::warn!("voice profiles: {error}");
                Vec::new()
            }
        };
        let Some(profile) = voice::pick(profiles, &agent) else {
            let missing = "voice needs a voice profile: install the voice pack".to_owned();
            return self.tell(Update::Notice(missing));
        };
        let view = gents_documents::views::config::VoiceDictionaryList::new(&self.principal);
        let dictionaries = match work.access().read_view(&view).await {
            Ok(rows) => rows.into_iter().map(|row| row.document).collect(),
            Err(error) => {
                tracing::warn!("voice dictionaries: {error}");
                Vec::new()
            }
        };
        let script = match voice::script(&profile, dictionaries) {
            Ok(script) => script,
            Err(message) => return self.tell(Update::Notice(format!("voice: {message}"))),
        };
        let calls = self.voice_calls.clone();
        let mut voice = match gents_voice::start(
            ShellAgent {
                calls,
                turns: self.turns.clone(),
            },
            profile,
            script,
            &host,
            self.runtime.clone(),
        )
        .await
        {
            Ok(voice) => voice,
            Err(error) => return self.tell(Update::Notice(format!("voice: {error}"))),
        };
        self.voice_runs += 1;
        let id = self.voice_runs;
        let mut phase = voice.phase();
        let mut heard = voice.heard();
        let mut notices = voice.notices();
        let voice: Box<dyn voice::Conversation> = Box::new(voice);
        let updates = self.updates.clone();
        let watching = self.watching.clone();
        self.spawn(async move {
            let mut state = Some(voice::state(*phase.borrow_and_update()));
            loop {
                if let Some(state) = state.take() {
                    let _ = updates.send(Input::Runtime(Update::Voice(Some(state))));
                }
                let notice = async {
                    match &mut notices {
                        Some(notices) => notices.recv().await,
                        None => std::future::pending().await,
                    }
                };
                nuclei::select! {
                    changed = phase.changed() => match changed {
                        Ok(()) => state = Some(voice::state(*phase.borrow_and_update())),
                        Err(_) => break,
                    },
                    Ok(()) = heard.changed() => {
                        let words = heard.borrow_and_update().clone();
                        let _ = updates.send(Input::Runtime(Update::VoiceHeard(words)));
                    }
                    Some(notice) = notice => {
                        let _ = updates.send(Input::Runtime(Update::Notice(format!("voice: {notice}"))));
                    }
                }
            }
            let _ = watching.send(Watched::VoiceEnded(id));
        });
        self.speaking = Some(Speaking {
            id,
            tab,
            session,
            agent,
            voice,
            turn: None,
        });
        self.follow_approvals();
    }

    /// `/voice off`: stops the conversation running, if there is one.
    fn voice_off(&mut self) {
        if self.speaking.is_none() {
            return self.tell(Update::Notice("voice is already off".to_owned()));
        }
        self.stop_voice();
    }

    fn stop_voice(&mut self) {
        let Some(speaking) = self.speaking.take() else {
            return;
        };
        self.tell(Update::Voice(None));
        self.spawn(async move {
            if let Err(error) = speaking.voice.stop().await {
                tracing::warn!("voice: {error}");
            }
        });
    }

    /// A conversation whose device or speech service failed says why.
    fn voice_ended(&mut self, id: u64) {
        if !self
            .speaking
            .as_ref()
            .is_some_and(|speaking| speaking.id == id)
        {
            return;
        }
        let Some(speaking) = self.speaking.take() else {
            return;
        };
        self.tell(Update::Voice(None));
        let updates = self.updates.clone();
        self.spawn(async move {
            if let Err(error) = speaking.voice.stop().await {
                let notice = Update::Notice(format!("voice stopped: {error}"));
                let _ = updates.send(Input::Runtime(notice));
            }
        });
    }

    async fn voice_call(&mut self, call: VoiceCall) {
        match call {
            VoiceCall::Send { text, turns, reply } => {
                let Some(speaking) = &self.speaking else {
                    return;
                };
                let (tab, session) = (speaking.tab, speaking.session.clone());
                let agent = speaking.agent.clone();
                let Some(sent) = self
                    .send(
                        tab,
                        session,
                        &agent,
                        text,
                        (RequestInput::default(), DeliveryChoice::Unspecified),
                        None,
                    )
                    .await
                else {
                    let refused = gents_voice::VoiceError::Agent("The turn was not sent.".into());
                    let _ = reply.send(Err(refused));
                    return;
                };
                let (turn, old) = self.spoken_following(turns, sent.session, sent.request);
                let _ = reply.send(Ok(turn));
                drop(old);
            }
            VoiceCall::Interrupt { turn } => {
                let Some(speaking) = &mut self.speaking else {
                    return;
                };
                if speaking
                    .turn
                    .as_ref()
                    .is_some_and(|following| following.request == turn)
                {
                    speaking.turn = None;
                }
                if let Some(session) = speaking.session.clone() {
                    self.interrupt(session, turn).await;
                }
            }
            VoiceCall::Decide {
                approval,
                allow,
                reply,
            } => {
                let session = self
                    .speaking
                    .as_ref()
                    .and_then(|speaking| speaking.session.clone());
                let decided = approvals::decide(&self.home, approval, allow, session).await;
                if let Err(error) = &decided {
                    self.tell(Update::Notice(format!("voice approval: {error:#}")));
                }
                let _ = reply.send(
                    decided.map_err(|error| gents_voice::VoiceError::Agent(format!("{error:#}"))),
                );
            }
        }
    }

    /// Attaches the following of a spoken turn the conversation asked for when
    /// `turns` was current. A typed turn attached while the spoken turn was
    /// being sent supersedes it: the typed following stays, and the engine is
    /// handed a closed turn for the spoken request so its adopted typed turn
    /// interrupts it.
    fn spoken_following(
        &mut self,
        turns: u64,
        session: String,
        request: String,
    ) -> (gents_voice::Turn, Option<Following>) {
        if self.turns.superseded(turns) {
            let (events, received) = mpsc::channel(1);
            drop(events);
            return (
                gents_voice::Turn {
                    id: request,
                    events: received,
                },
                None,
            );
        }
        self.attach_following(session, request)
    }

    /// Starts following `request` in `session` as the conversation's current
    /// turn, and returns the turn events the conversation reads.
    fn attach_following(
        &mut self,
        session: String,
        request: String,
    ) -> (gents_voice::Turn, Option<Following>) {
        let (events, received) = mpsc::channel(256);
        let empty = RapidHashMap::new();
        let shown = self.chats.get(&session).map_or(&empty, |chat| &chat.lines);
        let Some(speaking) = &mut self.speaking else {
            drop(events);
            return (
                gents_voice::Turn {
                    id: request,
                    events: received,
                },
                None,
            );
        };
        let following = Following::after(speaking.turn.as_ref(), request.clone(), events, shown);
        speaking.session = Some(session);
        let old = speaking.turn.replace(following);
        self.turns.attach();
        self.follow_approvals();
        (
            gents_voice::Turn {
                id: request,
                events: received,
            },
            old,
        )
    }

    /// Follows a typed turn already sent for the conversation's tab and agent
    /// when it belongs to the conversation's session. A steered message joins
    /// the active turn and is not followed separately.
    fn follow_typed_turn(
        &mut self,
        tab: u64,
        agent: &str,
        session: String,
        request: String,
        steer: bool,
        queued: bool,
    ) {
        let speaking = self.speaking.as_ref().map(|speaking| {
            (
                speaking.tab,
                speaking.agent.as_str(),
                speaking.session.as_deref(),
            )
        });
        if !voice::follows(speaking, tab, agent, &session, steer, queued) {
            return;
        }
        let (turn, old) = self.attach_following(session, request);
        if let Some(speaking) = &self.speaking {
            if let Err(error) = speaking.voice.follow_turn(turn) {
                tracing::warn!("voice follow: {error}");
            }
        }
        // The old following's sender goes only after the adopted turn is enqueued, so the
        // engine never sees the old turn close first and finish it as done.
        drop(old);
    }

    /// Tells the followed turn what the approval queue shows its session: a
    /// waiting question is asked aloud, and one answered or expired is
    /// settled.
    fn follow_approvals(&mut self) {
        let Some(approvals) = self.approvals.as_ref().map(Approvals::waiting) else {
            return;
        };
        let Some(speaking) = &mut self.speaking else {
            return;
        };
        let Some(following) = &mut speaking.turn else {
            return;
        };
        let waiting = approvals::aloud(&approvals, speaking.session.as_deref());
        for event in voice::approval_changed(following, waiting.as_ref()) {
            let _ = following.events.try_send(event);
        }
    }

    /// The followed turn ended once the node shows its request finished and its last lines
    /// were passed on. A tab's turn changing is no sign: a read older than the send shows none.
    fn voice_turn_ended(&mut self) {
        let Some(speaking) = &mut self.speaking else {
            return;
        };
        let (store, node) = (self.store.snapshot(), &self.principal);
        let finished = speaking.turn.as_ref().is_some_and(|following| {
            store
                .derive_turn_for_request_for_node(&following.request, node)
                .is_some_and(|state| state.is_terminal())
        });
        if !finished {
            return;
        }
        if let Some(following) = speaking.turn.take() {
            let _ = following.events.try_send(gents_voice::TurnEvent::Done);
        }
    }

    /// The goal and its first request, whose content is the objective, commit together through
    /// the goal owner, which refuses replacing a live goal.
    async fn goal(&mut self, tab: u64, session: Option<String>, agent: &str, objective: String) {
        let work = match self.work.clone() {
            Ok(work) => work,
            Err(message) => {
                return self.tell(Update::StartFailed {
                    tab,
                    message,
                    request: None,
                })
            }
        };
        if !self.shown_agents.iter().any(|shown| shown == agent) {
            let message = not_connected(agent);
            return self.tell(Update::StartFailed {
                tab,
                message,
                request: None,
            });
        }
        let session = self.session_for(tab, session);
        let access = work.access();
        let cwd = self.folder(&access, &session, false).await;
        let principal = &self.principal;
        let submitted = async {
            let cwd = cwd?;
            let create = crate::request_helpers::goal_request(
                &access, principal, &session, agent, &objective, cwd,
            )
            .await?;
            let input = gents_protocol::operations::goal::GoalStartInput {
                session_id: session.clone(),
                objective: objective.clone(),
                token_budget: None,
            };
            gents_observe::operations::goal::start(&access, principal, &input, &create)
                .await
                .map_err(anyhow::Error::from)
        };
        match submitted.await {
            Ok(_) => {
                self.open(session).await;
                self.tell_sessions();
            }
            Err(error) => self.tell(Update::StartFailed {
                tab,
                message: format!("Couldn’t set the goal: {error:#}"),
                request: None,
            }),
        }
    }

    /// Stops exactly the turn the tab shows. One the node already shows ended is only
    /// cleared.
    async fn interrupt(&mut self, session: String, turn: String) {
        let Ok(work) = self.work.clone() else {
            return;
        };
        let request = crate::request_helpers::request_ref(&self.principal, &turn);
        let input = RequestInterruptInput { request };
        match gents::operations::request::interrupt(&work.access(), input).await {
            Ok(_) => {}
            Err(error) => {
                let failure = crate::operation_failure::OperationFailure::from(error);
                return self.tell(Update::Notice(failure.to_string()));
            }
        }
        self.interrupted.insert(turn.clone());
        if let Some(chat) = self.chats.get_mut(&session) {
            if chat.turn.as_ref() == Some(&turn) {
                chat.turn = None;
            }
        }
        self.tell(Update::TurnEnded { session, turn });
    }
}

/// The input that carries the box's images as the request's attachments.
fn attached(images: Vec<Image>) -> RequestInput<RequestAttachment> {
    let attachments = images.into_iter().map(|image| RequestAttachment {
        name: image.name,
        media_type: image.media_type,
        data: image.data,
    });
    RequestInput {
        attachments: attachments.collect(),
        ..Default::default()
    }
}

/// The user's message, queued behind a turn still running in the session unless it steers into
/// it.
async fn submit(
    work: &Work,
    runtime: &str,
    input: MessageSendInput,
) -> anyhow::Result<RequestReceipt> {
    if !input.input.attachments.is_empty() && !takes_files(&work.endpoint, &input.node_did).await? {
        let runtime = runtime.to_owned();
        return Err(FilesRefused { runtime }.into());
    }
    let access = work.access();
    let signer = crate::request_helpers::client_signer(&access)?;
    let sent = gents::operations::request::send(&access, &signer, input).await;
    Ok(sent.map_err(crate::operation_failure::OperationFailure::from)?)
}

/// The folder of `session`'s latest request, or of its running one: `None` without such a request,
/// `Some(None)` when it names no folder. A superseded request is neither: a steer folded into a
/// turn is newer than it and may name none.
pub(super) async fn request_folder(
    access: &ConfigAccess,
    node: &str,
    session: &str,
    running: bool,
) -> anyhow::Result<Option<Option<String>>> {
    use gents_protocol::document_query::{
        fields::agent_request as fields, filed_under_session, Filter, Query, Selection,
    };
    let counts: fn(RequestLifecycleState) -> bool = if running {
        |state| RequestLifecycleState::unsettled_execution().any(|unsettled| unsettled == state)
    } else {
        |state| state != RequestLifecycleState::Superseded
    };
    let latest =
        gents_session::session::load_latest_request_in_state(access, node, session, counts).await?;
    let Some(latest) = latest else {
        return Ok(None);
    };
    let query = Query::select(Selection::doc_id().field(fields::INPUT))
        .filter(Filter::eq(fields::NODE_DID, node))
        .filter(filed_under_session(node, session))
        .filter(Filter::eq(fields::REQUEST_ID, &latest.observed.request_id));
    let response = access.read(&query.render()).await?;
    let row = response["data"]["AgentRequest"].get(0);
    let row = anyhow::Context::context(row, "request folder query omitted its row")?;
    Ok(Some(row["input"]["cwd"].as_str().map(str::to_owned)))
}

/// The goal's first request, signed by this CLI's User. The goal owner commits it with the goal
/// and recognises a retried submission by its retry key, so it is built here rather than sent.
/// The session's running request, unless the user stopped it.
fn turn_of(
    store: &ClientStore,
    node: &str,
    stopped: &RapidHashSet<String>,
    session: &str,
) -> Option<String> {
    let request = store.turn_request_id_for_session_for_node(session, node)?;
    let state = store.derive_turn_for_request_for_node(&request, node)?;
    (!state.is_terminal() && !stopped.contains(&request)).then_some(request)
}

/// Why `request` failed, when it did.
fn failure(store: &ClientStore, request: &str) -> Option<String> {
    use RequestLifecycleState::{Dead, Failed};
    let row = store.request_row(request)?;
    let failed = matches!(row.lifecycle_state, Some(Failed | Dead));
    let reason = row.failure_reason.as_deref().map(str::trim);
    let reason = reason.filter(|reason| failed && !reason.is_empty())?;
    Some(items::clean(reason))
}

fn chat_not_live(error: &str) -> String {
    format!("sessions are not live: reopen the shell to follow them ({error})")
}

fn not_connected(agent: &str) -> String {
    format!("agent {agent} is not open in this shell")
}

/// The shell puts a blank after each new item's line; an opened transcript matches it.
fn blank() -> ChatLine {
    ChatLine {
        text: String::new(),
        tone: Tone::Plain,
        item: None,
        change: None,
        under: None,
        tool: None,
        request: None,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gents_pack::pack::PackChangeError;

    use super::super::tests::{home_serving, within, ChatNode, OWNER, WAIT};
    use super::*;

    const OFF: &str = "jobs are off";

    #[nuclei::test]
    async fn a_node_reload_reads_unarchived_heads_and_keeps_nonterminal_requests() {
        let node = ChatNode::new().await;
        for session in ["current", "archived"] {
            node.session(session, "a").await;
            let request = node
                .request(session, &format!("head-{session}"), "completed")
                .await;
            let observation = serde_json::json!({
                "last_activity_at": "2026-11-05T12:00:00Z",
                "latest_request": {
                    "request_doc_id": request.doc_id,
                    "request_id": request.request_id,
                    "lifecycle_state": "completed",
                },
            });
            let input = gents_protocol::graphql::graphql_input_literal(&observation).unwrap();
            node.run(&format!(
                r#"mutation {{ update_AgentSession(filter: {{session_id: {{_eq: "{session}"}}}},
                    input: {{observation: {input}}}) {{ _docID }} }}"#
            ))
            .await;
        }
        node.run(
            r#"mutation { update_AgentSession(filter: {session_id: {_eq: "archived"}},
                input: {archived_at: "2026-11-06T00:00:00Z"}) { _docID } }"#,
        )
        .await;
        node.request("archived", "pending", "pending").await;

        let store = ObservedStores::new().ensure(OWNER);
        let (settled, error) = read_node(&node.work().access(), OWNER, &store).await;
        assert_eq!(settled, Settlement::Published, "{error:?}");
        let snapshot = store.snapshot();
        assert_eq!(snapshot.sessions.len(), 1);
        assert_eq!(snapshot.sessions[0].session_id, "current");
        assert_eq!(snapshot.requests.len(), 2);
        assert!(snapshot.request_row("head-current").is_some());
        assert!(snapshot.request_row("pending").is_some());
    }

    /// A source with `work` off, so no intent can start a real sign-in, and the updates it
    /// tells and the events its loop would read.
    fn idle_source_on(
        runtime: edge::Edge,
    ) -> (
        Source,
        std::sync::mpsc::Receiver<Input>,
        mpsc::UnboundedReceiver<Watched>,
    ) {
        let (updates, told) = std::sync::mpsc::channel();
        let (watching, watched) = mpsc::unbounded_channel();
        let off = Err(OFF.to_string());
        let source = Source::new(
            updates,
            off,
            PathBuf::new(),
            runtime,
            watching,
            String::new(),
        );
        (source, told, watched)
    }

    fn idle_source() -> (
        Source,
        std::sync::mpsc::Receiver<Input>,
        mpsc::UnboundedReceiver<Watched>,
    ) {
        idle_source_on(gents_store::test_support::test_edge())
    }

    #[test]
    fn a_tool_call_change_refreshes_child_activity() {
        let changed = stale("node", "AgentToolCall", None);
        assert!(changed.activities());
        assert!(!stale("node", "AgentMessage", None).activities());
    }

    #[nuclei::test]
    async fn running_child_rows_show_and_clear_tool_activity() {
        let (mut source, _told, _watched) = idle_source();
        source.children.insert(
            "parent".to_string(),
            vec![Running {
                name: "Reviewer".to_string(),
                job: "review the change".to_string(),
                status: "working".to_string(),
                state: RunState::Working,
                opens: Opens::Agent("child".to_string()),
            }],
        );
        source
            .parents
            .insert("child".to_string(), "parent".to_string());

        let mut activity = RapidHashMap::new();
        activity.insert(
            "child".to_string(),
            Some("reading crates/gents-cli".to_string()),
        );
        let changed = source.apply_activities(activity);
        assert!(changed.contains("parent"));
        assert_eq!(
            source.running("parent")[0].status,
            "reading crates/gents-cli"
        );

        let mut clear = RapidHashMap::new();
        clear.insert("child".to_string(), None);
        let changed = source.apply_activities(clear);
        assert!(changed.contains("parent"));
        assert_eq!(source.running("parent")[0].status, "working");

        let child = &mut source.children.get_mut("parent").unwrap()[0];
        child.status = "done".to_string();
        child.state = RunState::Done;
        let mut activity = RapidHashMap::new();
        activity.insert("child".to_string(), Some("reading README.md".to_string()));
        source.apply_activities(activity);
        assert_eq!(source.running("parent")[0].status, "done");
    }

    fn sign_in() -> Intent {
        Intent::SignIn {
            provider: "anthropic".to_string(),
            method: "claude_oauth".to_string(),
            label: None,
        }
    }

    fn signed_in(told: &std::sync::mpsc::Receiver<Input>) -> Vec<Result<SavedAccount, String>> {
        let told = told.try_iter().filter_map(|input| match input {
            Input::Runtime(Update::SignedIn(signed)) => Some(signed),
            _ => None,
        });
        told.collect()
    }

    /// The picker lists what it was last told, so an agent that stops being runnable and
    /// recovers is told again, though it is not new.
    #[nuclei::test]
    async fn an_agent_that_recovers_is_listed_again() {
        let (mut source, told, _watched) = idle_source();
        let runnable = |names: &[&str]| Runnable {
            views: Vec::new(),
            agents: names
                .iter()
                .map(|name| Agent {
                    id: name.to_string(),
                    name: name.to_string(),
                    text: name.to_string(),
                    tone: Tone::Plain,
                    model: None,
                    account: None,
                    role: None,
                    ready: Readiness::Ready,
                })
                .collect(),
            unready: None,
        };

        source.take_agents(runnable(&["a"]));
        source.take_agents(runnable(&["b"]));
        source.take_agents(runnable(&["a", "b"]));
        source.take_agents(runnable(&["a", "b"]));

        let listed: Vec<Vec<String>> = told
            .try_iter()
            .filter_map(|input| match input {
                Input::Runtime(Update::Agents(agents)) => {
                    Some(agents.into_iter().map(|agent| agent.id).collect())
                }
                _ => None,
            })
            .collect();
        assert_eq!(listed, [vec!["a"], vec!["b"], vec!["a", "b"]]);
    }

    #[nuclei::test]
    async fn a_second_sign_in_waits_its_turn() {
        let (mut source, told, _watched) = idle_source();
        let waiting = CancellationToken::new();
        source.signing_in = Some(waiting.clone());

        source.handle(sign_in()).await;

        let refused = "A sign-in is already waiting. Finish or cancel it first.";
        assert_eq!(signed_in(&told), [Err(refused.to_string())]);
        assert!(!waiting.is_cancelled(), "the waiting sign-in is left alone");
    }

    #[nuclei::test]
    async fn a_sign_in_right_after_a_cancel_starts() {
        let (mut source, told, _watched) = idle_source();
        let waiting = CancellationToken::new();
        source.signing_in = Some(waiting.clone());

        source.handle(Intent::CancelSignIn).await;
        source.handle(sign_in()).await;

        assert!(waiting.is_cancelled());
        // Taken, not refused: with `work` off it answers why it cannot sign in.
        assert_eq!(signed_in(&told), [Err(OFF.to_string())]);
    }

    #[nuclei::test]
    async fn a_cancelled_sign_in_never_answers_for_the_next() {
        let (mut source, told, mut watched) = idle_source();
        let old = SavedAccount {
            label: "Old".to_string(),
            account_ref: "old".to_string(),
        };
        let (returned, drained) = nuclei::sync::oneshot::channel();
        // As a login draining after its stop, whose tokens were already issued.
        source.start_sign_in(move |_, run| async move {
            run.cancelled().await;
            let _ = returned.send(());
            Ok(old)
        });
        source.handle(Intent::CancelSignIn).await;
        source.start_sign_in(|_, _| std::future::pending());

        // The run answers in the poll its login returns in, so by now it has.
        within(drained).await.expect("the old login returned");
        while let Ok(answered) = watched.try_recv() {
            source.watched(answered);
        }

        assert_eq!(signed_in(&told), []);
        let newer = source.signing_in.as_ref().expect("the newer sign-in waits");
        assert!(!newer.is_cancelled());
    }

    #[test]
    fn a_sign_in_past_its_wait_says_it_timed_out() {
        gents_store::test_support::paused_edge(|edge| async move {
            let (mut source, told, mut watched) = idle_source_on(edge);
            let (returned, stopped) = nuclei::sync::oneshot::channel();
            source.start_sign_in(|_, run| async move {
                let login = async {
                    run.cancelled().await;
                    let _ = returned.send(());
                    Err::<SavedAccount, _>(anyhow::anyhow!("Sign-in cancelled."))
                };
                setup::waited(login, &run, "Grok").await
            });

            // Paused, the clock jumps to the wait's end; the run answers as its login returns.
            stopped.await.expect("the timer stopped the login");
            let answered = watched.recv().await.expect("the timed-out login answered");
            source.watched(answered);
            while let Ok(extra) = watched.try_recv() {
                source.watched(extra);
            }

            let timed_out = "Grok sign-in timed out waiting for the browser.";
            assert_eq!(signed_in(&told), [Err(timed_out.to_string())]);
            assert!(source.signing_in.is_none(), "the next sign-in may start");
        });
    }

    /// On a remote, what reads or writes this computer's home stays here; running a task goes to
    /// the node the shell is on.
    #[nuclei::test(threads = 2)]
    async fn a_remote_node_keeps_this_computers_menus_here() {
        let (mut source, told, _watched) = idle_source();
        source.node.local = false;
        let here = " Only on this computer.";
        for menu in [
            MenuId::Workflows,
            MenuId::AllowedFolders,
            MenuId::UxPlugins,
            MenuId::Packs,
            MenuId::Status,
            MenuId::Usage,
        ] {
            source.handle(Intent::ReadMenu(menu)).await;
            let update = told.recv_timeout(WAIT).unwrap();
            let Input::Runtime(Update::Menu { menu: read, rows }) = update else {
                panic!("{update:?}");
            };
            assert_eq!(read, menu);
            let rows = rows.unwrap();
            let shown: Vec<_> = rows.iter().map(|row| row.text.as_str()).collect();
            assert_eq!(shown, [here], "{menu:?}");
        }
        for act in [
            MenuAct::RefreshUsage,
            MenuAct::Pack(PackAct::Page(2)),
            MenuAct::Pack(PackAct::SignOut),
        ] {
            let menu = MenuId::Packs;
            source.handle(Intent::Act { menu, act }).await;
            let update = told.recv_timeout(WAIT).unwrap();
            let Input::Runtime(Update::Notice(notice)) = update else {
                panic!("{update:?}");
            };
            assert_eq!(notice, here.trim());
        }
        let act = MenuAct::RunTask {
            task: "nightly".to_string(),
        };
        let menu = MenuId::Tasks;
        source.handle(Intent::Act { menu, act }).await;
        let update = told.recv_timeout(WAIT).unwrap();
        let Input::Runtime(Update::Notice(notice)) = update else {
            panic!("{update:?}");
        };
        assert_eq!(notice, OFF);
    }

    #[nuclei::test]
    async fn a_pack_search_is_kept_and_starts_at_page_one() {
        use gents_shell::source::PackAct;
        let (mut source, told, _watched) = idle_source();
        let page = |page| Intent::Act {
            menu: MenuId::Packs,
            act: MenuAct::Pack(PackAct::Page(page)),
        };
        let typed = vec![("query".to_string(), " git ".to_string())];
        let save = Intent::SaveForm {
            form: FormRef::PackSearch,
            opening: 7,
            values: FormValues(typed),
        };
        let open = Intent::OpenForm {
            form: FormRef::PackSearch,
            opening: 8,
        };

        source.handle(page(3)).await;
        let paged = source.pack_page;
        source.handle(save).await;
        source.handle(open).await;

        assert_eq!(paged, 3);
        assert_eq!((source.pack_query.as_str(), source.pack_page), ("git", 1));
        let told: Vec<_> = told
            .try_iter()
            .filter_map(|input| match input {
                Input::Runtime(update @ (Update::Form { .. } | Update::FormSaved { .. })) => {
                    Some(update)
                }
                _ => None,
            })
            .collect();
        let saved = Update::FormSaved {
            form: FormRef::PackSearch,
            opening: 7,
            result: Ok(String::new()),
        };
        assert_eq!(told[0], saved);
        let Update::Form {
            opening: 8,
            result: Ok(form),
            ..
        } = &told[1]
        else {
            panic!("{told:?}");
        };
        assert_eq!(form.fields[0].value, "git");
    }

    type Told = Arc<std::sync::Mutex<std::sync::mpsc::Receiver<Input>>>;

    /// A source with `work` on, over a home whose runtime does not answer, and the home and its
    /// key's folder.
    async fn without_runtime_on(
        runtime: edge::Edge,
    ) -> (
        Source,
        Told,
        mpsc::UnboundedReceiver<Watched>,
        [tempfile::TempDir; 2],
    ) {
        let keys = tempfile::tempdir().unwrap();
        let key = keys.path().join("principal.key");
        let (home, _) = home_serving("http://127.0.0.1:1/api/v0/graphql", Some(&key));
        gents_host::test_support::cli_user().await;
        let work = work::work_for(home.path()).await;
        assert!(work.is_ok(), "this CLI's User signs: {:?}", work.err());
        let (updates, told) = std::sync::mpsc::channel();
        let (watching, watched) = mpsc::unbounded_channel();
        let source = Source::new(
            updates,
            work,
            home.path().into(),
            runtime,
            watching,
            String::new(),
        );
        let told = Arc::new(std::sync::Mutex::new(told));
        (source, told, watched, [home, keys])
    }

    async fn without_runtime() -> (
        Source,
        Told,
        mpsc::UnboundedReceiver<Watched>,
        [tempfile::TempDir; 2],
    ) {
        without_runtime_on(gents_store::test_support::test_edge()).await
    }

    async fn next(told: &Told) -> Update {
        let told = told.clone();
        let input = nuclei::task::spawn_blocking(move || {
            told.lock().unwrap().recv_timeout(Duration::from_secs(10))
        })
        .await
        .expect("the source should have told an update by now");
        match input {
            Input::Runtime(update) => update,
            other => panic!("{other:?}"),
        }
    }

    /// A `!` command needs no runtime, so a lost source still runs it; with no working tree, as on
    /// a remote node, it answers why it ran nothing.
    #[nuclei::test]
    async fn a_bang_command_without_a_working_tree_says_why() {
        let (mut source, told, _watched, _home) = without_runtime().await;
        let run = Intent::RunShell {
            tab: 0,
            id: 4,
            command: "true".to_string(),
        };
        assert!(nodes::answered_while_lost(&run));
        assert!(nodes::answered_while_lost(&Intent::StopShell { id: 4 }));
        source.handle(run).await;
        let ended = next(&told).await;
        assert!(
            matches!(
                &ended,
                Update::ShellEnded {
                    id: 4,
                    cwd: None,
                    end: gents_shell::source::ShellEnd::Failed(_),
                    ..
                }
            ),
            "{ended:?}"
        );
        source.handle(Intent::StopShell { id: 4 }).await;
    }

    /// Packs is read by its own owner, which waits for the runtime, not by `menus::read_menu`,
    /// which answers no rows for it.
    #[nuclei::test]
    async fn packs_are_read_by_their_owner() {
        let (mut source, told, _watched, _dirs) = without_runtime().await;

        source.handle(Intent::ReadMenu(MenuId::Packs)).await;

        let rows = Err(closed(None));
        let menu = MenuId::Packs;
        assert_eq!(next(&told).await, Update::Menu { menu, rows });
    }

    fn install_git() -> Intent {
        let install = PackAct::Install {
            pack: "acme/git".to_string(),
            edited: gents_shell::source::EditedChoice::Refuse,
            grant: false,
            slots: Vec::new(),
        };
        let act = MenuAct::Pack(install);
        let menu = MenuId::Packs;
        Intent::Act { menu, act }
    }

    fn installing_git() -> Update {
        Update::Notice("Installing acme/git…".to_string())
    }

    /// Once the source ends, `watched` closes when the change's task does: `None` means the
    /// change asked for no reread.
    async fn reread_asked(source: Source, mut watched: mpsc::UnboundedReceiver<Watched>) -> bool {
        drop(source);
        within(watched.recv()).await.is_some()
    }

    #[nuclei::test]
    async fn a_pack_change_waits_for_the_runtime() {
        let (mut source, told, watched, [home, _]) = without_runtime().await;

        source.handle(install_git()).await;

        assert_eq!(next(&told).await, installing_git());
        assert_eq!(next(&told).await, Update::Notice(closed(None)));
        assert!(
            !reread_asked(source, watched).await,
            "a failure reads nothing"
        );
        let data = gents_service::home_state::default_data_dir(home.path());
        assert!(!data.exists(), "a pack call opened the store");
    }

    #[nuclei::test]
    async fn a_refusal_asks_and_reads_nothing_again() {
        use gents_shell::source::EditedChoice::Refuse;
        let (source, told, watched, _dirs) = without_runtime().await;
        let refused = PackChangeError::Edited {
            coordinate: "acme/git".to_string(),
            edited: vec!["skill review".to_string()],
        };
        let answer =
            |done| packs::installed("acme/git".to_string(), Refuse, false, Vec::new(), done);

        source.pack_change(
            Some("Installing acme/git…".into()),
            async { Err(refused) },
            answer,
        );

        assert_eq!(next(&told).await, installing_git());
        let asked = next(&told).await;
        assert!(matches!(&asked, Update::Ask { title, .. } if title == "Install acme/git"));
        assert!(
            !reread_asked(source, watched).await,
            "a refusal reads nothing"
        );
        let menus = told.lock().unwrap().try_iter().count();
        assert_eq!(menus, 0, "no Update::Menu follows the Ask");
    }

    /// A read of the node asked during the back-off after a failed one waits for it
    /// (`ObserverResync.startable`): the source hears the back-off end before any read lands.
    #[nuclei::test]
    async fn a_node_read_waits_out_the_back_off() {
        let (mut source, _told, mut watched, _dirs) = without_runtime().await;
        let node = || Stale {
            node: true,
            ..Default::default()
        };

        source.reread_chat(node());
        let failed = within(watched.recv()).await.unwrap();
        assert!(matches!(failed, Watched::Chatted(_)), "the read failed");
        source.watched(failed);
        source.reread_chat(node());

        let next = within(watched.recv()).await.unwrap();
        assert!(
            matches!(next, Watched::NodeDue),
            "no read before the back-off ends"
        );
    }

    #[nuclei::test]
    async fn a_change_reads_only_the_sessions_it_names() {
        let (mut source, _told, mut watched, _dirs) = without_runtime().await;
        source.chat_live.extend(CHAT);
        source.chats.insert("s1".into(), Default::default());
        let message = |session: &str| {
            let rows = serde_json::json!([{ "session_id": session }]);
            let change = serde_json::json!({ "data": { "AgentMessage": rows } });
            Watched::Changed(Feed::Chat("AgentMessage"), change)
        };
        // A change to a session that is not open starts no read, so no rest holds the next.
        source.watched(message("s2"));
        assert!(!source.chatting);
        source.watched(message("s1"));
        let Some(Watched::Chatted(chatted)) = within(watched.recv()).await else {
            panic!("a chat read");
        };
        assert_eq!(chatted.sessions.len(), 1);
    }

    #[nuclei::test]
    async fn live_text_is_read_while_the_node_read_waits_out_its_back_off() {
        let (mut source, _told, mut watched, _dirs) = without_runtime().await;
        source.chat_live.extend(CHAT);
        source.chats.insert("s1".into(), Default::default());
        source.node_waiting = true;
        source.reread_chat(Stale {
            node: true,
            touched: ["s1".to_string()].into_iter().collect(),
            ..Default::default()
        });
        let Some(Watched::Chatted(chatted)) = within(watched.recv()).await else {
            panic!("a chat read");
        };
        assert_eq!(chatted.sessions.len(), 1);
        assert!(chatted.node.is_none(), "the node read waits");
        assert!(source.chat_again.as_ref().is_some_and(|owed| owed.node));
    }

    #[nuclei::test]
    async fn changes_during_a_chat_read_wait_out_its_rest() {
        let (mut source, _told, mut watched, _dirs) = without_runtime().await;
        let transcripts = || Stale {
            transcripts: true,
            all_touched: true,
            ..Default::default()
        };

        source.reread_chat(transcripts());
        source.reread_chat(transcripts());
        let first = within(watched.recv()).await.unwrap();
        source.watched(first);
        source.reread_chat(transcripts());

        let next = within(watched.recv()).await.unwrap();
        assert!(
            matches!(next, Watched::ChatDue),
            "no read before the rest ends"
        );
        source.watched(next);
        let owed = within(watched.recv()).await.unwrap();
        assert!(matches!(owed, Watched::Chatted(_)), "the owed read follows");
    }

    /// The back-off's timer ends with the source's loop, so a switch does not wait it out: on
    /// a paused clock, a timer still pending would advance it.
    #[test]
    fn the_back_off_ends_with_the_source() {
        gents_store::test_support::paused_edge(|edge| async move {
            let (mut source, _told, mut watched, _dirs) = without_runtime_on(edge).await;

            source.reread_chat(Stale {
                node: true,
                ..Default::default()
            });
            let failed = watched.recv().await.unwrap();
            source.watched(failed);
            let paused = nuclei::time::Instant::now();
            drop(watched);
            source.tasks.close();
            let _ = source.tasks.drain(std::time::Duration::MAX).await;

            assert_eq!(
                nuclei::time::Instant::now(),
                paused,
                "the back-off was waited out"
            );
        });
    }

    #[nuclei::test]
    async fn a_success_reads_packs_again() {
        use gents_shell::source::EditedChoice::Refuse;
        let (mut source, told, mut watched, _dirs) = without_runtime().await;
        let answer =
            |done| packs::installed("acme/git".to_string(), Refuse, false, Vec::new(), done);

        let done = async { Ok(serde_json::json!({})) };
        source.pack_change(Some("Installing acme/git…".into()), done, answer);
        assert_eq!(next(&told).await, installing_git());
        let installed = Update::Notice("Installed acme/git".to_string());
        assert_eq!(next(&told).await, installed);
        let ended = within(watched.recv())
            .await
            .expect("the change asked for a reread");
        source.watched(ended);

        let rows = Err(closed(None));
        let menu = MenuId::Packs;
        assert_eq!(
            next(&told).await,
            Update::Menu { menu, rows },
            "through packs::read"
        );
    }

    #[nuclei::test]
    async fn a_second_pack_change_is_refused_while_one_runs() {
        let (mut source, told, _watched) = idle_source();
        let running = source.pack_changes.clone().try_lock_owned().unwrap();

        source.handle(install_git()).await;

        let told: Vec<_> = told.try_iter().collect();
        let refused = "A pack change is still running".to_string();
        assert!(
            matches!(&told[..], [Input::Runtime(Update::Notice(notice))] if *notice == refused),
            "{told:?}"
        );
        assert_eq!(
            Arc::strong_count(&source.pack_changes),
            2,
            "nothing else runs"
        );
        drop(running);
    }

    #[nuclei::test]
    async fn remove_confirms_first() {
        let (mut source, told, _watched) = idle_source();
        let remove = |confirmed| {
            let pack = "acme/git".to_string();
            MenuAct::Pack(PackAct::Remove { pack, confirmed })
        };

        let act = remove(false);
        source
            .handle(Intent::Act {
                menu: MenuId::Packs,
                act,
            })
            .await;

        let told: Vec<_> = told.try_iter().collect();
        let [Input::Runtime(Update::Ask { title, rows })] = &told[..] else {
            panic!("{told:?}");
        };
        assert_eq!(title, "Remove acme/git and everything it installed?");
        let rows: Vec<_> = rows.iter().map(|row| (&row.text[..], &row.enter)).collect();
        assert_eq!(rows, [(" Remove", &Some(remove(true)))]);
        let started = Arc::strong_count(&source.pack_changes) > 1;
        assert!(!started, "packs::remove is not called");
    }

    fn pack(act: PackAct) -> Intent {
        let act = MenuAct::Pack(act);
        let menu = MenuId::Packs;
        Intent::Act { menu, act }
    }

    #[nuclei::test]
    async fn sign_in_saves_the_token_and_refuses_an_empty_one() {
        use gents_shell::source::FormError;
        let (mut source, told, _watched, _dirs) = without_runtime().await;
        let save = |token: &str| Intent::SaveForm {
            form: FormRef::PackSignIn,
            opening: 1,
            values: FormValues(vec![("token".to_string(), token.to_string())]),
        };
        let saved = |field: Option<&str>, message: &str| Update::FormSaved {
            form: FormRef::PackSignIn,
            opening: 1,
            result: Err(FormError {
                field: field.map(str::to_string),
                message: message.to_string(),
            }),
        };
        let open = Intent::OpenForm {
            form: FormRef::PackSignIn,
            opening: 1,
        };

        source.handle(open).await;
        let form = Update::Form {
            form: FormRef::PackSignIn,
            opening: 1,
            result: Ok(packs::sign_in_form()),
        };
        assert_eq!(next(&told).await, form);
        source.handle(save("  ")).await;
        let required = saved(Some("token"), "Registry token is required");
        assert_eq!(next(&told).await, required);

        let running = source.pack_changes.clone().try_lock_owned().unwrap();
        source.handle(save("tok")).await;
        assert_eq!(next(&told).await, saved(None, BUSY));
        drop(running);
        // The login waits for the runtime, which does not answer, and frees the lock after.
        source.handle(save(" tok ")).await;
        assert_eq!(next(&told).await, saved(None, &closed(None)));
        assert!(source.pack_changes.clone().try_lock_owned().is_ok());
    }

    /// Binding and signing out wait for a change that runs, as install does; the reads that ask
    /// do not.
    #[nuclei::test]
    async fn pack_writes_wait_their_turn_and_reads_do_not() {
        let (mut source, told, _watched, _dirs) = without_runtime().await;
        let running = source.pack_changes.clone().try_lock_owned().unwrap();
        let plugin = || "acme/git".to_string();
        let writes = [
            PackAct::BindSlot {
                plugin: plugin(),
                profile: None,
            },
            PackAct::SignOut,
        ];

        for write in writes {
            source.handle(pack(write)).await;
            assert_eq!(next(&told).await, Update::Notice(BUSY.to_string()));
        }
        source
            .handle(pack(PackAct::ChooseSlot { plugin: plugin() }))
            .await;
        assert_eq!(next(&told).await, Update::Notice(closed(None)));
        drop(running);
    }

    fn voice_source(
        tab: u64,
        session: &str,
        agent: &str,
    ) -> (Source, crate::test_support::RecordingConversation) {
        let (mut source, _told, _watched) = idle_source();
        let recording = crate::test_support::RecordingConversation::new();
        source.speaking = Some(Speaking {
            id: 1,
            tab,
            session: Some(session.to_string()),
            agent: agent.to_string(),
            voice: Box::new(recording.clone()),
            turn: None,
        });
        (source, recording)
    }

    #[nuclei::test]
    async fn a_typed_turn_follows_only_when_it_belongs_and_is_not_joined_to_the_active_turn() {
        let (mut source, recording) = voice_source(7, "s1", "a");
        source.speaking.as_mut().unwrap().session = None;
        source.follow_typed_turn(7, "a", "s1".into(), "r1".into(), false, false);
        assert_eq!(
            source
                .speaking
                .as_ref()
                .and_then(|speaking| speaking.session.as_deref()),
            Some("s1"),
            "following a typed turn binds the conversation to its session"
        );
        source.follow_typed_turn(8, "a", "s1".into(), "r2".into(), false, false);
        source.follow_typed_turn(7, "b", "s1".into(), "r3".into(), false, false);
        source.follow_typed_turn(7, "a", "s2".into(), "r4".into(), false, false);
        source.follow_typed_turn(7, "a", "s1".into(), "r5".into(), true, true);
        source.follow_typed_turn(7, "a", "s1".into(), "r6".into(), true, false);
        source.follow_typed_turn(7, "a", "s1".into(), "r7".into(), false, true);
        assert_eq!(recording.followed(), ["r1", "r6", "r7"]);
        assert!(
            recording.closed_before_next().is_empty(),
            "the old following closes only after the new turn is handed over"
        );
        assert_eq!(
            source
                .speaking
                .as_ref()
                .and_then(|speaking| speaking.turn.as_ref())
                .map(|following| following.request.as_str()),
            Some("r7")
        );
    }

    #[nuclei::test]
    async fn a_spoken_send_finishing_after_a_newer_typed_turn_keeps_the_typed_following() {
        let (mut source, recording) = voice_source(7, "s1", "a");
        let requested = source.turns.current();
        source.follow_typed_turn(7, "a", "s1".into(), "typed".into(), false, false);
        let (turn, old) = source.spoken_following(requested, "s1".into(), "spoken".into());
        assert!(old.is_none(), "the typed following is not replaced");
        assert_eq!(turn.id, "spoken");
        let mut events = turn.events;
        assert!(
            matches!(
                events.try_recv(),
                Err(nuclei::sync::mpsc::error::TryRecvError::Disconnected)
            ),
            "the superseded spoken turn is handed over closed"
        );
        assert_eq!(
            source
                .speaking
                .as_ref()
                .and_then(|speaking| speaking.turn.as_ref())
                .map(|following| following.request.as_str()),
            Some("typed")
        );
        assert_eq!(recording.followed(), ["typed"]);

        let after = source.turns.current();
        let (turn, old) = source.spoken_following(after, "s1".into(), "spoken-2".into());
        assert!(
            old.is_some(),
            "a spoken send no typed turn superseded replaces it"
        );
        assert_eq!(turn.id, "spoken-2");
        assert_eq!(
            source
                .speaking
                .as_ref()
                .and_then(|speaking| speaking.turn.as_ref())
                .map(|following| following.request.as_str()),
            Some("spoken-2")
        );
    }

    #[nuclei::test]
    async fn a_replacing_following_keeps_the_approval_the_old_one_saw() {
        let (mut source, _recording) = voice_source(7, "s1", "a");
        source.follow_typed_turn(7, "a", "s1".into(), "old".into(), false, false);
        source
            .speaking
            .as_mut()
            .and_then(|speaking| speaking.turn.as_mut())
            .unwrap()
            .approval = Some("approval-1".into());
        source.follow_typed_turn(7, "a", "s1".into(), "new".into(), false, false);
        assert_eq!(
            source
                .speaking
                .as_ref()
                .and_then(|speaking| speaking.turn.as_ref())
                .and_then(|following| following.approval.as_deref()),
            Some("approval-1"),
            "an unchanged queued approval must not be asked again for the new turn"
        );
    }

    /// Only reply lines naming the followed request, and only those past the
    /// snapshot, reach the turn's events.
    #[nuclei::test]
    async fn a_typed_turn_speaks_only_replies_of_its_own_request() {
        use gents_shell::sample::Tone;
        let (mut source, recording) = voice_source(7, "s1", "a");
        let mut lines = RapidHashMap::new();
        let line = |item: &str, text: &str, request: Option<&str>| ChatLine {
            text: text.into(),
            tone: Tone::Reply,
            item: Some(item.into()),
            change: None,
            under: None,
            tool: None,
            request: request.map(str::to_string),
        };
        lines.insert("m0".to_string(), line("m0", "earlier", Some("new")));
        source.chats.entry("s1".to_string()).or_default().lines = lines;
        source.follow_typed_turn(7, "a", "s1".into(), "new".into(), false, false);
        source.tell_lines(
            "s1",
            vec![
                line("m1", "old reply", Some("old")),
                line("m2", "live reply", Some("new")),
                line("m3", "untagged reply", None),
                line("m0", "new text for an old item", Some("new")),
            ],
        );
        let told: Vec<_> = recording
            .drain_last()
            .into_iter()
            .filter_map(|event| match event {
                gents_voice::TurnEvent::Text(text) => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(told, ["live reply"]);
    }

    #[nuclei::test]
    async fn a_matching_typed_send_installs_its_following_and_a_foreign_tab_s_does_not() {
        use super::super::tests::did;
        let node = ChatNode::new().await;
        let (updates, told) = std::sync::mpsc::channel();
        let (watching, _watched) = mpsc::unbounded_channel();
        let mut source = Source::new(
            updates,
            Ok(node.work()),
            PathBuf::new(),
            gents_store::test_support::test_edge(),
            watching,
            OWNER.to_string(),
        );
        let agent = did("a");
        source.shown_agents.push(agent.clone());
        let recording = {
            let (mut source_for_voice, recording) = voice_source(1, "s1", &agent);
            std::mem::swap(&mut source.speaking, &mut source_for_voice.speaking);
            recording
        };
        let request = || uuid::Uuid::new_v4().to_string();
        let send = |tab: u64, request: &str| Intent::Send {
            tab,
            session: Some("s1".to_string()),
            agent: agent.clone(),
            text: "hi".to_string(),
            request: request.to_string(),
            images: Vec::new(),
            steer: false,
        };
        let matching = request();
        source.handle(send(1, &matching)).await;
        let told_so_far: Vec<_> = told.try_iter().collect();
        let ids = recording.followed();
        assert_eq!(ids.len(), 1, "{told_so_far:?}");
        assert_eq!(ids[0], matching, "{told_so_far:?}");
        assert_eq!(
            source
                .speaking
                .as_ref()
                .and_then(|speaking| speaking.turn.as_ref())
                .map(|following| following.request.as_str()),
            Some(matching.as_str())
        );
        assert!(
            told_so_far.iter().any(|input| matches!(
                input,
                Input::Runtime(Update::Turn { .. } | Update::Accepted { .. })
            )),
            "the matching send was submitted to the runtime: {told_so_far:?}"
        );
        let foreign = request();
        source.handle(send(2, &foreign)).await;
        assert_eq!(
            recording.followed().len(),
            1,
            "a typed send from another tab must not replace the following"
        );
        assert!(recording.closed_before_next().is_empty());
    }

    #[nuclei::test]
    async fn a_keyword_searches_from_page_one() {
        let (mut source, told, _watched, _dirs) = without_runtime().await;
        source.pack_page = 3;

        source
            .handle(pack(PackAct::Keyword("vcs".to_string())))
            .await;

        assert_eq!((source.pack_query.as_str(), source.pack_page), ("vcs", 1));
        let rows = Err(closed(None));
        let menu = MenuId::Packs;
        assert_eq!(next(&told).await, Update::Menu { menu, rows });
    }

    #[nuclei::test]
    async fn closing_a_session_surfaces_its_approval_globally_while_open_subagent_is_not_duplicated(
    ) {
        let (mut source, told, _watched, _dirs) = without_runtime().await;
        let home = tempfile::tempdir().unwrap();
        approvals::tests::write_question_for(home.path(), "parent1", Some("s-parent"), 0);
        approvals::tests::write_question_for(home.path(), "sub1", Some("s-sub"), 0);
        let approvals = approvals::follow(home.path());
        let mut watch = approvals.watch();
        let _ = approvals::tests::shown(&mut watch, |reqs| reqs.len() == 2).await;
        source.approvals = Some(approvals);
        source.open.insert("s-parent".to_owned());
        source
            .parents
            .insert("s-sub".to_owned(), "s-parent".to_owned());
        source.tell_prompts();

        let initial: Vec<_> = told.lock().unwrap().try_iter().collect();
        // Neither s-parent (open) nor s-sub (tracked subagent of open s-parent) appears globally.
        assert!(
            !initial
                .iter()
                .any(|u| matches!(u, Input::Runtime(Update::GlobalPrompts(p)) if !p.is_empty())),
            "open session and its tracked subagent must not be duplicated into GlobalPrompts: {initial:?}"
        );

        // Closing s-parent (/clear) removes it from Source.open, surfacing both approvals globally.
        source
            .handle(Intent::Close {
                session: "s-parent".to_owned(),
            })
            .await;
        let after_close: Vec<_> = told.lock().unwrap().try_iter().collect();
        let global = after_close
            .iter()
            .rev()
            .find_map(|u| match u {
                Input::Runtime(Update::GlobalPrompts(prompts)) => Some(prompts),
                _ => None,
            })
            .expect("closing s-parent publishes GlobalPrompts");
        let ids: Vec<_> = global.iter().map(|p| p.item.as_str()).collect();
        assert!(ids.contains(&"parent1"), "expected parent1 in {ids:?}");
        assert!(ids.contains(&"sub1"), "expected sub1 in {ids:?}");
        assert!(
            global.iter().all(|p| p
                .summary
                .as_deref()
                .is_some_and(|s| s.starts_with("From session "))),
            "global prompts must name originating session: {global:?}"
        );
        if let Some(approvals) = source.approvals.take() {
            approvals.stop().await;
        }
    }
}
