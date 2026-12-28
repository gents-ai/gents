use std::fmt;
use std::io;

use ratatui::crossterm::event::Event;

use crate::app::transcript::ChatLine;
use crate::draw::theme::Theme;
use crate::keys::KeySet;
use crate::sample::{MenuId, Running, Tone};

/// The shell's own choices, kept across starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prefs {
    pub keys: KeySet,
    pub theme: Theme,
    pub motion: bool,
    /// The docked right panel's share of the window in thousandths, once resized.
    pub side: Option<u16>,
}

/// How the runtime ended a request before claiming it (Lean
/// `ClientOptimisticSend.Ending`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    Interrupted,
    Failed,
    Expired,
    Replaced,
    /// Its author took it out of the queue.
    Removed,
}

impl Ending {
    /// The model's name for it, which the shell also shows.
    pub fn name(self) -> &'static str {
        match self {
            Ending::Interrupted => "interrupted",
            Ending::Failed => "failed",
            Ending::Expired => "expired",
            Ending::Replaced => "replaced",
            Ending::Removed => "removed",
        }
    }
}

/// What the shell asks of its source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    Open {
        session: String,
        agent: String,
    },
    /// Read the end of these requests the shell sent in `session`, which this source did not send.
    Watch {
        session: String,
        requests: Vec<String>,
    },
    /// With no session, the source starts one and answers `Started` for `tab`.
    Send {
        tab: u64,
        session: Option<String>,
        agent: String,
        text: String,
        /// The identity the app picked at enter: the runtime holds one request under it however
        /// often it is sent.
        request: String,
        images: Vec<Image>,
        /// Into the running turn at its next step, not queued behind it.
        steer: bool,
    },
    /// A change to the queued message `request_doc_id` of `session`, made against the queue the
    /// source last told: a failure answers `QueueChangeFailed` for `tab`.
    ChangeQueued {
        tab: u64,
        session: String,
        request_doc_id: String,
        change: QueueChange,
    },
    /// The slash list opened: answered with `Update::Skills` for `agent`.
    ReadSkills {
        agent: String,
    },
    /// As `Send`, with the skill's input before the text. `text` may be empty.
    SendSkill {
        tab: u64,
        session: Option<String>,
        agent: String,
        skill: String,
        text: String,
        images: Vec<Image>,
    },
    /// Starts a goal whose objective is the session's next message. `Started` and
    /// `StartFailed` answer it as they answer `Send`.
    SetGoal {
        tab: u64,
        session: Option<String>,
        agent: String,
        objective: String,
    },
    Interrupt {
        session: String,
        agent: String,
        turn: String,
    },
    /// Reads an image for `tab`'s box: the file at `path`, else the clipboard's. Answered with
    /// `Update::ImageRead`.
    ReadImage {
        tab: u64,
        path: Option<String>,
    },
    /// Reads the images of the message sent as `request` in `session`, for `tab`'s recall of it.
    /// Answered with `Update::SentImages`.
    ReadSentImages {
        tab: u64,
        session: String,
        request: String,
    },
    /// The Workflows or Background view is shown.
    Refresh,
    /// Closes the mailbox item a prompt shows.
    Dismiss {
        item: String,
    },
    /// Answers the mailbox item a prompt shows with what the user typed.
    Reply {
        item: String,
        text: String,
        /// The ticked options' 0-based positions; empty when the text alone answers.
        picks: Vec<usize>,
    },
    /// Answers the approval a prompt shows.
    Approve {
        item: String,
        choice: ApprovalChoice,
    },
    /// Reads the whole diff the approval `item` would make: answered with
    /// `Update::ApprovalDiff`.
    ReadApprovalDiff {
        item: String,
    },
    /// The Diff view shows the working tree: `agent`'s connection reads its tool root's.
    WorkingTree {
        agent: String,
    },
    /// A menu is shown: the source answers its rows with `Update::Menu`.
    ReadMenu(MenuId),
    /// The profiles `agent` can run on: answered with `Update::Menu` for `MenuId::Profiles`.
    ReadProfiles {
        agent: String,
    },
    /// The choices the user changed, for the next start.
    SavePrefs(Prefs),
    /// Starts a hands-free conversation with `agent` in the tab's session, or stops the one
    /// running. A tab with no session gets one with its first spoken turn, as `Send`.
    Voice {
        tab: u64,
        session: Option<String>,
        agent: String,
    },
    Act {
        menu: MenuId,
        act: MenuAct,
    },
    /// The Setup layer opens: the source answers its providers with `Update::Setup`.
    ReadSetup,
    /// The source tells the URL to open with `Update::SignInUrl`, then answers `Update::SignedIn`.
    /// With no label, the source picks one.
    SignIn {
        provider: String,
        method: String,
        label: Option<String>,
    },
    CancelSignIn,
    /// Answered with `Update::Models`.
    Discover(SetupConnection),
    /// The recommended settings for a model typed in: answered with `Update::Recommended`.
    Recommend {
        connection: SetupConnection,
        model: String,
    },
    /// Writes one backend and one profile: answered with `Update::Saved`.
    SaveBackend {
        connection: SetupConnection,
        model: String,
        settings: Vec<(SettingKey, String)>,
    },
    /// Answered with `Update::Form`. `opening` numbers this opening of the form: the form's
    /// intents carry it and their answers echo it.
    OpenForm {
        form: FormRef,
        opening: u64,
    },
    /// Answered with `Update::FormSaved`.
    SaveForm {
        form: FormRef,
        opening: u64,
        values: FormValues,
    },
    /// Runs one of the form's actions on its current values: answered with `Update::FormNote`.
    FormAct {
        form: FormRef,
        opening: u64,
        act: FormAct,
        values: FormValues,
    },
    /// Runs `command` as the user, in the working folder and outside the agent's tools, for
    /// `tab`'s `!` box: answered with `Update::ShellOutput` as it writes, then one
    /// `Update::ShellEnded`.
    RunShell {
        tab: u64,
        id: u64,
        command: String,
    },
    /// Stops the command `RunShell` started as `id`.
    StopShell {
        id: u64,
    },
}

/// How a `!` command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellEnd {
    /// Its exit code; none when a signal ended it.
    Exited(Option<i32>),
    /// The user stopped it.
    Stopped,
    /// It never ran, and why.
    Failed(String),
}

/// An image the source read for the box, which the shell only carries to the send.
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    pub name: String,
    pub media_type: String,
    /// The bytes, in base64.
    pub data: String,
}

impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Image")
            .field("name", &self.name)
            .field("media_type", &self.media_type)
            .finish_non_exhaustive()
    }
}

/// What the shell says of a submission the source never took.
pub const NOT_SENT: &str = "Submission was not sent.";

impl Intent {
    /// What the shell is told of a submission the source never took: a message stays as its
    /// own line, not sent; other drafts return to their box.
    pub fn unsent_submission(self) -> Option<Update> {
        let (tab, draft, images) = match self {
            Self::Send { tab, request, .. } => {
                return Some(Update::StartFailed {
                    tab,
                    message: NOT_SENT.to_string(),
                    request: Some(request),
                });
            }
            Self::SendSkill {
                tab,
                skill,
                text,
                images,
                ..
            } => (tab, format!("/{skill} {text}"), images),
            Self::SetGoal { tab, objective, .. } => (tab, format!("/goal {objective}"), Vec::new()),
            Self::Reply { text, .. } => {
                return Some(Update::Notice(format!("Reply was not sent: {text}")));
            }
            Self::Open { session, .. } => {
                let message = "The session could not be opened.".to_string();
                return Some(Update::OpenFailed { session, message });
            }
            Self::ChangeQueued { tab, change, .. } => {
                let message = "Change not sent.".to_string();
                return Some(Update::QueueChangeFailed {
                    tab,
                    change,
                    message,
                });
            }
            Self::RunShell { id, .. } => {
                return Some(Update::ShellEnded {
                    id,
                    cwd: None,
                    end: ShellEnd::Failed(NOT_SENT.to_string()),
                    duration_ms: 0,
                });
            }
            _ => return None,
        };
        Some(Update::DraftReturned { tab, draft, images })
    }
}

impl Update {
    /// The reply to a send the runtime holds as `request` in `session`, while the source follows
    /// the turn `followed` there, and `queued` says whether the send was queued after the
    /// session's running request (Lean `ClientOptimisticSend.replyOf`).
    pub fn reply(session: String, request: String, followed: Option<&str>, queued: bool) -> Update {
        if queued && followed != Some(request.as_str()) {
            Update::Accepted { session, request }
        } else {
            Update::Turn {
                session,
                turn: request,
            }
        }
    }
}

/// The shown fields' keys and values, in order. Its `Debug` shows only the keys, as a `Secret`
/// field's value is among them.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct FormValues(pub Vec<(String, String)>);

impl fmt::Debug for FormValues {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<_> = self.0.iter().map(|(key, _)| key).collect();
        f.debug_tuple("FormValues").field(&keys).finish()
    }
}

/// The estimated input, model window and compaction threshold of a session's latest model call
/// that stored them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Context {
    pub used: usize,
    pub window: usize,
    pub threshold: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceState {
    Listening,
    Hearing,
    Thinking,
    Speaking,
    Asking,
}

impl VoiceState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Listening => "listening",
            Self::Hearing => "hearing you",
            Self::Thinking => "thinking",
            Self::Speaking => "speaking",
            Self::Asking => "asking",
        }
    }
}

/// What the source tells the shell. One for a session no tab shows is dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    DraftReturned {
        tab: u64,
        draft: String,
        images: Vec<Image>,
    },
    Connection(Connection),
    /// The working directory's git branch, told once after `Ready`.
    Branch(String),
    /// Where the hands-free conversation is; `None` once it stopped.
    Voice(Option<VoiceState>),
    /// What the user has said in the turn they are speaking, as transcribed so far; empty
    /// once it is sent or turned out to be noise.
    VoiceHeard(String),
    /// The node the next run is on, told before that run starts.
    Node(NodeRef),
    Agents(Vec<Agent>),
    /// The skills `agent` may run, replaced whole.
    Skills {
        agent: String,
        skills: Vec<Skill>,
    },
    Sessions(Vec<Session>),
    SessionState {
        session: String,
        state: SessionState,
    },
    Opened {
        session: String,
        lines: Vec<ChatLine>,
    },
    /// The session's running rows, replaced whole.
    Running {
        session: String,
        rows: Vec<Running>,
    },
    Started {
        tab: u64,
        session: String,
    },
    /// The runtime ended `request`, which this shell sent, before claiming it, so the session
    /// never publishes its message.
    Ended {
        session: String,
        request: String,
        ending: Ending,
    },
    /// The source could not start `tab`'s session or turn.
    StartFailed {
        tab: u64,
        message: String,
        /// The message that was not sent, under the identity the app picked.
        request: Option<String>,
    },
    /// The source could not open `session`.
    OpenFailed {
        session: String,
        message: String,
    },
    Item {
        session: String,
        line: ChatLine,
    },
    Delta {
        session: String,
        item: String,
        text: String,
        tone: Tone,
    },
    /// The session's turn in progress.
    Turn {
        session: String,
        turn: String,
    },
    /// The runtime holds `request`, a message this shell sent, behind the session's running
    /// turn; its own turn is told when it starts.
    Accepted {
        session: String,
        request: String,
    },
    /// The person's messages the runtime holds in `session`, in the order they run, replaced
    /// whole.
    Queue {
        session: String,
        entries: Vec<Queued>,
    },
    /// A change to a queued message failed, and why.
    QueueChangeFailed {
        tab: u64,
        change: QueueChange,
        message: String,
    },
    /// A tab still showing `turn` as in progress clears it; a newer turn stays.
    TurnEnded {
        session: String,
        turn: String,
    },
    /// The session's latest model call that stored its context accounting.
    Context {
        session: String,
        context: Context,
    },
    Notice(String),
    /// What `Intent::ReadImage` read for `tab`'s box, or why it read none.
    ImageRead {
        tab: u64,
        image: Result<Image, String>,
    },
    /// What `Intent::ReadSentImages` read: the images `request` was sent with, in order.
    SentImages {
        tab: u64,
        request: String,
        images: Result<Vec<Image>, String>,
    },
    /// The session's open questions and approvals, oldest first, replaced whole.
    Prompts {
        session: String,
        prompts: Vec<Prompt>,
    },
    /// The unified diff the approval `item` would make, or why it could not be read.
    ApprovalDiff {
        item: String,
        diff: Result<String, String>,
    },
    /// The open mailbox items asked of this node, oldest first, replaced whole.
    Mailbox(Vec<MailboxEntry>),
    /// The Workflows view's jobs, replaced whole. `as_of` says how current they are, in the
    /// view's header: `live`, `as of 14:05`, or nothing.
    Jobs {
        jobs: Vec<Job>,
        as_of: String,
    },
    /// The Background view's calls, replaced whole, with `as_of` as for `Jobs`.
    Background {
        calls: Vec<BackgroundCall>,
        as_of: String,
    },
    /// What `gents` was opened with: the starter tab takes `agent` and sends `prompt`.
    Begin {
        agent: Option<String>,
        prompt: Option<String>,
    },
    /// What `gents --continue` was opened with: the starter tab takes `session`, on `agent`.
    Continue {
        session: String,
        agent: Option<String>,
    },
    /// The working tree's changes in git's order, replaced whole, or why it could not be read.
    WorkingTree(Result<Vec<Change>, String>),
    /// A menu's rows, replaced whole, or why they could not be read.
    Menu {
        menu: MenuId,
        rows: Result<Vec<MenuRow>, String>,
    },
    /// A question the source asks before it acts, shown on top as `MenuId::Ask`: a row's enter
    /// answers it, and esc leaves it unanswered.
    Ask {
        title: String,
        rows: Vec<MenuRow>,
    },
    /// The providers the Setup layer offers, or why they could not be read.
    Setup(Result<Vec<SetupProvider>, String>),
    SignInUrl {
        url: String,
    },
    SignedIn(Result<SavedAccount, String>),
    /// Answers the `Discover` sent with `connection`.
    Models {
        connection: SetupConnection,
        found: Result<Discovered, String>,
    },
    /// Answers the `Recommend` sent with `connection`.
    Recommended {
        connection: SetupConnection,
        model: Result<SetupModel, String>,
    },
    /// The notice for what was saved, or why it was not.
    Saved(Result<String, String>),
    /// Answers `OpenForm`: the form to show, or why it could not be read.
    Form {
        form: FormRef,
        opening: u64,
        result: Result<Form, String>,
    },
    /// Answers `SaveForm`: the notice for what was saved, or why it was not.
    FormSaved {
        form: FormRef,
        opening: u64,
        result: Result<String, FormError>,
    },
    /// Answers `FormAct` with what the action did.
    FormNote {
        form: FormRef,
        opening: u64,
        text: String,
        tone: Tone,
    },
    /// What the `!` command `id` wrote since it was last told, stdout and stderr as they came.
    ShellOutput {
        id: u64,
        bytes: Vec<u8>,
    },
    /// The `!` command `id` ended, in `cwd`, after `duration_ms`.
    ShellEnded {
        id: u64,
        cwd: Option<String>,
        end: ShellEnd,
        duration_ms: u64,
    },
}

/// What a change to a queued message does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueChange {
    /// Its text becomes this.
    Rewrite(String),
    Remove,
    /// It joins the running turn at its next step.
    SteerNow,
}

/// One of the person's messages the runtime holds, waiting for its turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queued {
    pub request_doc_id: String,
    /// The identity the message was sent under, which its own line is kept by.
    pub request_id: String,
    pub text: String,
    pub skills: Vec<String>,
    pub attachments: usize,
    /// Sent to join the running turn at its next step, when the runtime finds it compatible.
    pub steering: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuRow {
    pub text: String,
    pub tone: Tone,
    pub enter: Option<MenuAct>,
    pub d: Option<MenuAct>,
    /// What `.` offers, each with its label.
    pub more: Vec<(String, MenuAct)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAct {
    SetDefaultAgent {
        agent: String,
        name: String,
    },
    RunTask {
        task: String,
    },
    /// `label` names the document in the notice.
    SetEnabled {
        doc: Doc,
        id: String,
        label: String,
        enabled: bool,
    },
    Duplicate(Doc, String),
    /// `access` is `read` or `read_write`.
    SetFolderAccess {
        path: String,
        access: String,
    },
    RemoveFolder(String),
    SetAgentProfile {
        agent: String,
        name: String,
        profile: String,
        label: String,
    },
    /// Handled by the shell.
    Open(FormRef),
    /// Handled by the shell: the queued message goes into the box to edit.
    EditQueued {
        request_doc_id: String,
    },
    /// Handled by the shell: the source changes the queued message.
    ChangeQueued {
        request_doc_id: String,
        change: QueueChange,
    },
    /// Handled by the shell: the message that was not sent goes again, or is discarded.
    RetrySend {
        request: String,
    },
    DiscardSend {
        request: String,
    },
    /// Handled by the shell: asks for `name` typed before it deletes.
    ConfirmDelete {
        doc: Doc,
        id: String,
        label: String,
        name: String,
    },
    /// Handled by the shell: lists the profiles `agent` can run on.
    ChooseProfile {
        agent: String,
        name: String,
    },
    /// Handled by the shell: the active tab's message box gets `text`.
    Insert {
        text: String,
    },
    /// Handled by the shell: opens the Setup layer.
    OpenSetup,
    /// Handled by the shell: opens subagent `session` beside its parent and settles it.
    OpenSubagent {
        session: String,
        name: String,
    },
    /// Handled by the shell: settles failed subagent `session`, which folds its row.
    DismissSubagent {
        session: String,
    },
    /// `label` names the document in the notice.
    Delete {
        doc: Doc,
        id: String,
        label: String,
    },
    Pack(PackAct),
    Node(NodeAct),
    Sharing(SharingAct),
    /// Handled by the shell: closes the question unanswered, as esc does.
    Cancel,
    /// Reads every account's limits from its provider again (`ProviderUsage.tsx:343-356`).
    RefreshUsage,
}

/// What a row of the Packs menu does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackAct {
    /// Shows this page of the registry's search.
    Page(u32),
    /// With `grant`, the pack's plugins get the authority they ask for; `slots` are the
    /// `slot=profile` models chosen so far.
    Install {
        pack: String,
        edited: EditedChoice,
        grant: bool,
        slots: Vec<String>,
    },
    Update {
        pack: String,
        edited: EditedChoice,
    },
    /// Unconfirmed, the source asks first.
    Remove {
        pack: String,
        confirmed: bool,
    },
    /// Asks which profile `plugin`'s model calls run on.
    ChooseSlot {
        plugin: String,
    },
    /// With no profile, the plugin runs without a model.
    BindSlot {
        plugin: String,
        profile: Option<String>,
    },
    SignOut,
    /// The registry pack's page; one not `installed` offers Install.
    Info {
        pack: String,
        installed: bool,
    },
    /// Searches the registry for this from its first page.
    Keyword(String),
}

/// What a pack change does with documents edited since their pack installed them, as
/// `gents_protocol::operations::pack::EditedDocuments` says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditedChoice {
    Refuse,
    Overwrite,
    Keep,
}

/// A node the shell can be on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRef {
    pub did: String,
    pub name: String,
    /// This computer's own node, from its setup.
    pub local: bool,
}

/// What a row of the Nodes menu does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeAct {
    /// Switches to `node`. Unconfirmed, the shell asks first while a tab holds unsent input.
    Use { node: NodeRef, confirmed: bool },
    /// Asks the node about this terminal's retained request once.
    Status { node: NodeRef },
    /// A new request at the saved address.
    RequestAgain { node: NodeRef },
    /// One signed probe; nothing is stored.
    Check { node: NodeRef },
    /// Unconfirmed, the source asks first.
    Remove { node: NodeRef, confirmed: bool },
}

/// What a row of the Sharing menu does; `device` is the client DID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharingAct {
    Approve {
        device: String,
    },
    Deny {
        device: String,
    },
    /// Unconfirmed, the source asks first.
    Revoke {
        device: String,
        confirmed: bool,
    },
}

/// A kind of document a form edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Doc {
    Task,
    Skill,
    Trigger,
    Schedule,
    EventSource,
    RemoteTool,
}

impl Doc {
    /// The desktop's nouns (`ListDetail.tsx:503-516`).
    pub fn noun(self) -> &'static str {
        match self {
            Doc::Task => "task",
            Doc::Skill => "skill",
            Doc::Trigger => "trigger",
            Doc::Schedule => "schedule",
            Doc::EventSource => "event source",
            Doc::RemoteTool => "tool service",
        }
    }

    /// The menu that lists them.
    pub fn menu(self) -> MenuId {
        match self {
            Doc::Task => MenuId::Tasks,
            Doc::Skill => MenuId::Skills,
            Doc::Trigger => MenuId::Triggers,
            Doc::Schedule => MenuId::Schedules,
            Doc::EventSource => MenuId::EventSources,
            Doc::RemoteTool => MenuId::RemoteTools,
        }
    }
}

/// What a form is for. `Delete` is the shell's own confirmation, which the source never reads.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FormRef {
    New(Doc),
    Edit(Doc, String),
    Node,
    AddFolder,
    Delete(Doc, String),
    /// The registry search Packs shows, one text field keyed `query`.
    PackSearch,
    /// The registry token, one `Secret` field keyed `token`.
    PackSignIn,
    AddNode,
    /// The saved node's DID.
    RenameNode(String),
}

/// A form the source describes for the shell to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form {
    pub form: FormRef,
    pub title: String,
    pub note: Vec<String>,
    pub fields: Vec<FormField>,
    pub actions: Vec<FormAction>,
}

/// With `when`, the field shows only while the field `.0` shows and holds one of `.1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormField {
    pub key: String,
    pub label: String,
    pub kind: FieldKind,
    pub value: String,
    pub placeholder: String,
    pub help: Option<String>,
    pub when: Option<(String, Vec<String>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldKind {
    Text,
    /// Text drawn masked.
    Secret,
    Lines,
    /// Its `(value, label)` pairs.
    Choice(Vec<(String, String)>),
    Fixed,
    Heading,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormAction {
    pub label: String,
    pub act: FormAct,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormAct {
    RunSchedule,
    TestConnection,
    /// Opens the shell's confirmation, titled with `label`, which asks for `name` typed.
    Delete {
        label: String,
        name: String,
    },
}

/// A save's failure: under `field`'s value when it names one, else in the form's status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormError {
    pub field: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Connection {
    Sample,
    Connecting,
    Ready,
    /// The runtime answers and none of its agents can run: why, in one line. The menus work,
    /// and a message has no agent to go to until `Agents` and `Ready` follow.
    NoAgent(String),
    Lost(String),
}

/// The UI blocks on one channel of these.
#[derive(Debug)]
pub enum Input {
    Terminal(Event),
    /// Reading the terminal failed: the shell ends with this error.
    TerminalError(io::Error),
    Runtime(Update),
    SwitchNode(NodeRef, std::sync::mpsc::Sender<Intent>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    /// The id of the agent the session runs on.
    pub agent: String,
    pub name: String,
    pub tab: String,
    pub day: Day,
    pub state: SessionState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Day {
    Today,
    Yesterday,
    Older,
}

impl Day {
    pub fn label(self) -> &'static str {
        match self {
            Day::Today => "today",
            Day::Yesterday => "yesterday",
            Day::Older => "older",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Active,
    Idle,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub address: String,
    pub session: String,
    pub name: String,
    pub title: String,
    pub status: String,
    pub waiting: bool,
    pub ended: Option<JobEnd>,
    /// The phase and active-child lines, already formatted.
    pub detail: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobEnd {
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundCall {
    pub session: String,
    pub name: String,
    pub status: String,
    pub done: bool,
}

/// A mailbox item as it is answered: on the panel of the conversation that asked it, or of the
/// Mailbox list's opened item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    pub item: String,
    /// The item's kind as the mailbox names it: `ask`, `gate`, `finished`, …
    pub kind: String,
    pub title: String,
    pub summary: Option<String>,
    pub answer: Answer,
    pub dismissable: bool,
}

/// A mailbox item as the list shows it. `prompt.item` is its doc id and `agent` the id of the
/// agent it was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxEntry {
    pub prompt: Prompt,
    pub agent: String,
    pub day: Day,
    /// When it was asked, local time: `10:42` today, `yest` yesterday, else `Dec 3`.
    pub when: String,
    pub opens: Option<ItemSession>,
}

impl MailboxEntry {
    /// A gate, a tool approval, or an item answered by choosing or typing.
    pub fn needs_you(&self) -> bool {
        let asks = matches!(
            self.prompt.answer,
            Answer::Reply | Answer::Choose { .. } | Answer::Approve { .. }
        );
        self.prompt.kind == "gate" || asks
    }
}

/// Where an item's session opens: the root session's tab, on that session's agent, and for a
/// subagent's item its own session shown beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemSession {
    pub root: String,
    pub agent: String,
    pub child: Option<String>,
}

/// How the item is answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Ack,
    Reply,
    Choose {
        options: Vec<String>,
        /// Several options may be ticked.
        multi_select: bool,
        free_text: bool,
        skip: bool,
    },
    /// By writing a document of `collection`, which names the item by `key`.
    Document {
        collection: String,
        key: String,
    },
    /// By allowing or denying a tool call that waits for it.
    Approve {
        /// The transcript item of the waiting call, where its approval names one.
        tool: Option<String>,
        /// What "always" would cover, as its choice reads; none where the runtime remembers no
        /// answer for this kind of call.
        always: Option<String>,
        /// Whether the call changes a file and so has a diff to read.
        diff: bool,
    },
}

/// What a person answers a tool approval with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalChoice {
    Allow,
    Always,
    Deny,
}

/// One file a turn changed, as the runtime recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub turn: String,
    pub path: String,
    pub kind: ChangeKind,
    pub diff: String,
    added: usize,
    removed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeKind {
    Add,
    Delete,
    Update,
    Move { to: String },
}

impl Change {
    /// Counts the lines once. An add's lines are all added and a delete's all removed. An
    /// update's `---` and `+++` lines before its first `@@` name the files, not lines.
    pub fn new(turn: String, path: String, kind: ChangeKind, diff: String) -> Change {
        let (added, removed) = match kind {
            ChangeKind::Add => (diff.lines().count(), 0),
            ChangeKind::Delete => (0, diff.lines().count()),
            ChangeKind::Update | ChangeKind::Move { .. } => {
                let (mut added, mut removed, mut hunk) = (0, 0, false);
                for line in diff.lines() {
                    hunk |= line.starts_with("@@");
                    if !hunk && (line.starts_with("---") || line.starts_with("+++")) {
                        continue;
                    }
                    added += usize::from(line.starts_with('+'));
                    removed += usize::from(line.starts_with('-'));
                }
                (added, removed)
            }
        };
        Change {
            turn,
            path,
            kind,
            diff,
            added,
            removed,
        }
    }

    pub fn counts(&self) -> (usize, usize) {
        (self.added, self.removed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub id: String,
    pub name: String,
    /// The agent's row in the picker.
    pub text: String,
    pub tone: Tone,
    pub model: Option<String>,
    /// The display name of the backend it runs on, as `ChatGPT`.
    pub account: Option<String>,
    pub role: Option<String>,
    pub ready: Readiness,
}

/// Whether an agent can run, as its runtime published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Readiness {
    Ready,
    SignedOut,
    /// Why not, as a short lower-case phrase.
    Unavailable(String),
}

/// A skill the tab's agent may run, as `/` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    pub id: String,
    /// The id without its namespace.
    pub name: String,
    pub about: String,
}

/// An API key. Its `Debug` never shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// `id` is the provider's serde name, as `openai` or `local`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupProvider {
    pub id: String,
    pub name: String,
    pub about: String,
    pub methods: Vec<SetupMethod>,
}

/// `id` is the method's serde name, as `claude_oauth` or `api_key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupMethod {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    pub endpoint_fixed: bool,
    pub auth: SetupAuth,
    /// A sign-in's saved accounts.
    pub accounts: Vec<SavedAccount>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupAuth {
    SignIn,
    Key,
    OptionalKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedAccount {
    pub label: String,
    pub account_ref: String,
}

/// `provider` and `method` are their ids, and `account` a saved account's `account_ref`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupConnection {
    pub provider: String,
    pub method: String,
    pub endpoint: String,
    pub key: Option<Secret>,
    pub account: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupModel {
    pub id: String,
    pub name: String,
    pub settings: Vec<SetupSetting>,
}

/// Numbers are formatted as text; a reasoning effort's `choices` are its serde names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupSetting {
    pub key: SettingKey,
    pub value: String,
    pub min: Option<String>,
    pub max: Option<String>,
    pub choices: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKey {
    ContextWindow,
    MaxOutputTokens,
    Temperature,
    TopP,
    ReasoningEffort,
    MaxConcurrent,
}

impl SettingKey {
    pub fn label(self) -> &'static str {
        match self {
            SettingKey::ContextWindow => "Context window",
            SettingKey::MaxOutputTokens => "Max output tokens",
            SettingKey::Temperature => "Temperature",
            SettingKey::TopP => "Top-p",
            SettingKey::ReasoningEffort => "Reasoning effort",
            SettingKey::MaxConcurrent => "Concurrency",
        }
    }

    pub fn whole(self) -> bool {
        matches!(
            self,
            SettingKey::ContextWindow | SettingKey::MaxOutputTokens | SettingKey::MaxConcurrent
        )
    }
}

/// With `manual`, the user may type a model id the provider did not advertise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    pub models: Vec<SetupModel>,
    pub failure: Option<String>,
    pub manual: bool,
}
