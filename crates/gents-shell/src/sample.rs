use std::borrow::Cow;

use crate::app::transcript::{sample_chat, ChatLine, Tool, ToolState};
use crate::app::NOT_WIRED;
use crate::draw::theme::Theme;
use crate::keys::KeySet;
use crate::source::{
    Agent, Answer, BackgroundCall, Change, ChangeKind, Day, Discovered, Doc, FieldKind, Form,
    FormAct, FormAction, FormField, FormRef, Intent, Job, MenuAct, MenuRow, NodeAct, NodeRef,
    Prompt, Readiness, SavedAccount, Session, SessionState, SettingKey, SetupAuth, SetupMethod,
    SetupModel, SetupProvider, SetupSetting, SharingAct, ShellEnd, Update,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    /// Bold and brightest: titles and headings.
    Heading,
    Secondary,
    Accent,
    Label,
    Warn,
    Add,
    Del,
    /// The asker's message: right-aligned on a tinted block.
    You,
    /// An agent's prose.
    Reply,
    /// A row of a reply's code block: on a tinted block across the conversation.
    Code,
    /// A changed file in the conversation, which opens that file's diff.
    File(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowAction {
    OpenMenu(MenuId),
    None,
    /// A position in `App.sessions`.
    OpenSession(usize),
    /// A position in `App.mailbox`.
    ShowItem(usize),
    OpenDiff(usize),
    /// A position in `App.jobs`.
    OpenJob(usize),
    /// A position in the menu's rows as the source read them.
    MenuRow(usize),
    NodeForm,
    UseKeys(KeySet),
    UseTheme(Theme),
    ToggleMotion,
    NotWired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarRow {
    pub text: Cow<'static, str>,
    pub tone: Tone,
    pub action: RowAction,
    /// A session's name and day for the jump bar; empty on every other row.
    pub name: Cow<'static, str>,
    pub date: &'static str,
}

impl SidebarRow {
    pub fn selectable(&self) -> bool {
        self.action != RowAction::None
    }
}

impl AsRef<str> for SidebarRow {
    fn as_ref(&self) -> &str {
        &self.text
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Diff,
    Workflows,
    Agents,
    /// The conversation of a subagent opened from the tab's running rows.
    Subagent,
}

/// What the Diff view lists: this tab's session, or the folder its tools work in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Session,
    Tree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MenuId {
    Accounts,
    Agents,
    Tools,
    Tasks,
    Status,
    NodeSettings,
    AppSettings,
    Workflows,
    Skills,
    Triggers,
    Schedules,
    EventSources,
    RemoteTools,
    AllowedFolders,
    UxPlugins,
    Packs,
    Profiles,
    /// The accounts' limits, as the desktop's Usage limits (`ProviderUsage.tsx:329`).
    Usage,
    /// The nodes this terminal can be on, and adding one.
    Nodes,
    /// Which devices may use the node, as the desktop's Sharing section.
    Sharing,
    /// The selected row's further acts.
    More,
    /// The source's question, as `Update::Ask` titles it.
    Ask,
    General,
    /// The key sets to choose from.
    KeySets,
    /// The themes to choose from.
    Themes,
    Developer,
    Experimental,
}

impl MenuId {
    pub fn name(self) -> &'static str {
        match self {
            MenuId::Accounts => "Accounts",
            MenuId::Agents => "Agents",
            MenuId::Tools => "Tools",
            MenuId::Tasks => "Tasks",
            MenuId::Status => "Status",
            MenuId::NodeSettings => "Node settings",
            MenuId::AppSettings => "App settings",
            MenuId::Workflows => "Workflows",
            MenuId::Skills => "Skills",
            MenuId::Triggers => "Triggers",
            MenuId::Schedules => "Schedules",
            MenuId::EventSources => "Event sources",
            MenuId::RemoteTools => "Remote Tools",
            MenuId::AllowedFolders => "Allowed folders",
            MenuId::UxPlugins => "UX Plugins",
            MenuId::Packs => "Packs",
            MenuId::Profiles => "Inference profile",
            MenuId::Usage => "Usage limits",
            MenuId::Nodes => "Nodes",
            MenuId::Sharing => "Sharing",
            MenuId::More => "Actions",
            MenuId::Ask => "Question",
            MenuId::General => "General",
            MenuId::KeySets => "Key set",
            MenuId::Themes => "Theme",
            MenuId::Developer => "Developer",
            MenuId::Experimental => "Experimental features",
        }
    }
}

pub const fn row(text: &'static str, tone: Tone, action: RowAction) -> SidebarRow {
    SidebarRow {
        text: Cow::Borrowed(text),
        tone,
        action,
        name: Cow::Borrowed(""),
        date: "",
    }
}

pub const fn note(text: &'static str, tone: Tone) -> SidebarRow {
    row(text, tone, RowAction::None)
}

const fn item(text: &'static str, tone: Tone) -> SidebarRow {
    row(text, tone, RowAction::NotWired)
}

const fn opens(text: &'static str, id: MenuId) -> SidebarRow {
    row(text, Tone::Plain, RowAction::OpenMenu(id))
}

const BLANK: SidebarRow = note("", Tone::Plain);

fn session(name: &str, tab: &str, agent: &str, day: Day, state: SessionState) -> Session {
    Session {
        id: name.to_string(),
        agent: agent.to_string(),
        name: name.to_string(),
        tab: tab.to_string(),
        day,
        state,
    }
}

#[rustfmt::skip]
pub fn sessions() -> Vec<Session> {
    use Day::{Today, Yesterday};
    use SessionState::{Active, Error, Idle};
    vec![
        session("cli ux redesign", "cli ux", "Engineer", Today, Active),
        session("flaky recovery test", "flaky", "Reviewer", Today, Idle),
        session("pack registry login", "packs", "Engineer", Today, Error),
        session("eval baseline", "eval", "Researcher", Yesterday, Idle),
        session("desktop plugin page", "desktop", "Engineer", Yesterday, Idle),
        session("weekly triage", "triage", "Triage", Yesterday, Idle),
        session("pack review notes", "review notes", "Reviewer", Yesterday, Idle),
    ]
}

pub const START_SESSION: usize = 1;

/// The session whose row is `START_SESSION`. Each work view lists only the shown session's work,
/// so all of the sample's is here.
const SAMPLE_SESSION: &str = "cli ux redesign";

/// Today's Workflows view: the sample's running row opens the first.
pub fn jobs() -> Vec<Job> {
    let job = |address: &str, name: &str, title: &str, status: &str| Job {
        address: address.to_string(),
        session: SAMPLE_SESSION.to_string(),
        name: name.to_string(),
        title: title.to_string(),
        status: status.to_string(),
        waiting: false,
        ended: None,
        detail: Vec::new(),
    };
    let phases = ["✓ plan", "✓ edit", "● build", "○ test", "○ review"];
    vec![
        Job {
            detail: phases.map(str::to_string).into(),
            ..job(
                "sample:change-unit",
                "change unit",
                "cli ux",
                "build · step 3 of 5",
            )
        },
        job("sample:nightly-eval", "nightly eval", "", "trial 12 of 40"),
        Job {
            waiting: true,
            ..job(
                "sample:pack-release",
                "pack release",
                "",
                "waiting on your approval",
            )
        },
    ]
}

pub fn background() -> Vec<BackgroundCall> {
    let call = |name: &str, status: &str, done| BackgroundCall {
        session: SAMPLE_SESSION.to_string(),
        name: name.to_string(),
        status: status.to_string(),
        done,
    };
    vec![
        call("Reviewer · cli ux", "reading crates/gents-cli", false),
        call("Researcher · flaky test", "running for 4m", false),
        call("Engineer · pack sync", "running for 11m", false),
        call("Triage · inbox", "finished 2m ago", true),
    ]
}

pub const CHAT: &[(&str, Tone)] = &[
    ("Group the sign-in commands under one parent.", Tone::You),
    ("", Tone::Plain),
    (
        " Moving them under `gents auth`, one subcommand per provider,",
        Tone::Reply,
    ),
    (" and folding the probes in beside them.", Tone::Reply),
    ("", Tone::Plain),
];

/// The sample turn's edits, as a source shows them.
pub fn changes() -> Vec<ChatLine> {
    let edit = |n: usize, path: &str, kind, diff: &str| {
        let tool = Tool {
            verb: "edit".to_string(),
            subject: path.to_string(),
            state: ToolState::Done,
            since: None,
            reason: None,
        };
        ChatLine {
            change: Some(Change::new(
                "sample:turn".to_string(),
                path.to_string(),
                kind,
                diff.to_string(),
            )),
            ..tool.line(Some(format!("sample:edit/{n}")))
        }
    };
    vec![
        edit(
            0,
            "cli/args.rs",
            ChangeKind::Update,
            "@@ -85,8 +85,4 @@\n #[derive(Subcommand)]\n-CodexLogin(CodexLoginArgs),\n-GrokLogin(GrokLoginArgs),\n-ClaudeLogin(ClaudeLoginArgs),\n+Auth {\n+    command: AuthCommand,\n+},\n",
        ),
        edit(
            1,
            "cli/mod.rs",
            ChangeKind::Update,
            "@@ -12,7 +12,13 @@\n mod args;\n-mod login;\n+mod auth;\n+mod shell;\n",
        ),
        edit(
            2,
            "shell/mod.rs",
            ChangeKind::Add,
            "pub fn run() {\n    start();\n}\n",
        ),
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Working,
    /// On a question or approval the user has not answered.
    Waiting,
    SignedOut,
    Done,
    Failed,
}

/// What `enter` on a running row reaches: a subagent's session, which opens on its parent tab's
/// connection, or a job of the Workflows view, by its address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opens {
    Agent(String),
    Workflow(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    pub name: String,
    pub job: String,
    pub status: String,
    pub state: RunState,
    pub opens: Opens,
}

/// Your message to a subagent and its reply.
type Chat = [&'static str; 2];

/// Each tool's verb, subject and state.
type Tools = &'static [(&'static str, &'static str, ToolState)];

/// Name, job, status, state, conversation and tool calls. Each is the session `child:<name>`.
const SUBAGENTS: [(&str, &str, &str, RunState, Chat, Tools); 3] = [
    (
        "Reviewer",
        "auth grouping",
        "reading crates/gents-cli",
        RunState::Working,
        [
            "Review the `gents auth` grouping and report only real problems.",
            "Checking the new subcommands against the old login flags.",
        ],
        &[
            ("read", "crates/gents-cli/src/cli/args.rs", ToolState::Done),
            (
                "read",
                "crates/gents-cli/src/cli/mod.rs",
                ToolState::Running,
            ),
        ],
    ),
    (
        "Researcher",
        "registry login",
        "signed out of Claude",
        RunState::SignedOut,
        [
            "Find out how the pack registry expects clients to sign in.",
            "Reading the registry client and its token handling.",
        ],
        &[("search", "registry token refresh", ToolState::Done)],
    ),
    (
        "Engineer",
        "inbox",
        "done 2m 4s",
        RunState::Done,
        [
            "Sort the new issues by area.",
            "Done: 4 for the CLI, 2 for packs, 1 for desktop.",
        ],
        &[],
    ),
];

pub fn running() -> Vec<Running> {
    let row = |name: &str, job: &str, status: &str, state, opens| Running {
        name: name.to_string(),
        job: job.to_string(),
        status: status.to_string(),
        state,
        opens,
    };
    let workflow = row(
        "change unit",
        "cli ux",
        "build · step 3 of 5",
        RunState::Working,
        Opens::Workflow("sample:change-unit".to_string()),
    );
    SUBAGENTS
        .iter()
        .map(|&(name, job, status, state, ..)| {
            row(
                name,
                job,
                status,
                state,
                Opens::Agent(format!("child:{name}")),
            )
        })
        .chain([workflow])
        .collect()
}

fn agent(
    name: &str,
    text: &str,
    model: Option<&str>,
    account: &str,
    role: &str,
    ready: Readiness,
) -> Agent {
    Agent {
        id: name.to_string(),
        name: name.to_string(),
        text: text.to_string(),
        tone: match ready {
            Readiness::Ready => Tone::Plain,
            _ => Tone::Warn,
        },
        model: model.map(str::to_string),
        account: Some(account.to_string()),
        role: Some(role.to_string()),
        ready,
    }
}

pub fn agents() -> Vec<Agent> {
    vec![
        agent(
            "Engineer",
            " Engineer     default       ChatGPT subscription",
            Some("sonnet 5.5"),
            "ChatGPT",
            "writes and changes code",
            Readiness::Ready,
        ),
        agent(
            "Reviewer",
            " Reviewer                   Claude subscription",
            Some("opus 5.5"),
            "Claude",
            "reviews what Engineer changes",
            Readiness::Ready,
        ),
        agent(
            "Researcher",
            " Researcher   signed out    Claude subscription",
            None,
            "Claude",
            "reads docs and the web",
            Readiness::SignedOut,
        ),
    ]
}

const SAMPLE_REPLY: &str = " sample reply: nothing is wired to an agent yet.";

/// The sample session's approval, asked as `agent`.
pub(crate) fn approval(agent: &str) -> Prompt {
    Prompt {
        item: "sample:approval".to_string(),
        kind: "gate".to_string(),
        title: format!("Allow {agent} to run `cargo test -p gents-cli`?"),
        summary: None,
        answer: Answer::Ack,
        dismissable: true,
    }
}

/// Your message, a blank, the reply, a blank, then the tool rows and a blank after them.
fn chat_lines([asked, replied]: Chat, tools: Tools) -> Vec<ChatLine> {
    let line = |text: &str, tone| ChatLine {
        text: text.to_string(),
        tone,
        item: None,
        change: None,
        under: None,
        tool: None,
        request: None,
    };
    let blank = || line("", Tone::Plain);
    let mut lines = vec![
        line(asked, Tone::You),
        blank(),
        line(replied, Tone::Reply),
        blank(),
    ];
    if !tools.is_empty() {
        lines.extend(tools.iter().map(|&(verb, subject, state)| {
            Tool {
                verb: verb.to_string(),
                subject: subject.to_string(),
                state,
                since: None,
                reason: None,
            }
            .line(None)
        }));
        lines.push(blank());
    }
    lines
}

/// What a source would answer, at once. Its lines carry no transcript item, so each appends.
pub fn answer(intent: &Intent) -> Vec<Update> {
    match intent {
        Intent::Open { session, agent } => {
            let child = SUBAGENTS
                .iter()
                .find(|(name, ..)| session.strip_prefix("child:") == Some(name));
            let (lines, rows, prompts) = match child {
                Some(&(.., chat, tools)) => (chat_lines(chat, tools), Vec::new(), Vec::new()),
                None => {
                    let approval = Prompt {
                        item: format!("sample:approval:{session}"),
                        ..approval(agent)
                    };
                    (sample_chat(), running(), vec![approval])
                }
            };
            vec![
                Update::Opened {
                    session: session.clone(),
                    lines,
                },
                Update::Running {
                    session: session.clone(),
                    rows,
                },
                Update::Prompts {
                    session: session.clone(),
                    prompts,
                },
            ]
        }
        Intent::Send {
            tab, session, text, ..
        }
        | Intent::SendSkill {
            tab, session, text, ..
        }
        | Intent::SetGoal {
            tab,
            session,
            objective: text,
            ..
        } => {
            let request = match intent {
                Intent::Send { request, .. } => Some(request.clone()),
                _ => None,
            };
            let mut updates = Vec::new();
            let session = match session {
                Some(session) => session.clone(),
                None => {
                    let session = format!("sample:{tab}");
                    updates.push(Update::Started {
                        tab: *tab,
                        session: session.clone(),
                    });
                    session
                }
            };
            let lines = [
                (text.as_str(), Tone::You, request),
                (SAMPLE_REPLY, Tone::Reply, None),
            ];
            for (text, tone, request) in lines {
                let line = ChatLine {
                    text: text.to_string(),
                    tone,
                    item: None,
                    change: None,
                    under: None,
                    tool: None,
                    request,
                };
                updates.push(Update::Item {
                    session: session.clone(),
                    line,
                });
            }
            updates
        }
        Intent::RunShell { id, command, .. } => {
            let said = format!("sample data runs nothing: {command}\n");
            vec![
                Update::ShellOutput {
                    id: *id,
                    bytes: said.into_bytes(),
                },
                Update::ShellEnded {
                    id: *id,
                    cwd: Some("~/sample".to_string()),
                    end: ShellEnd::Exited(Some(0)),
                    duration_ms: 0,
                },
            ]
        }
        Intent::Dismiss { item } | Intent::Approve { item, .. } => {
            let Some(session) = item.strip_prefix("sample:approval:") else {
                return Vec::new();
            };
            vec![Update::Prompts {
                session: session.to_string(),
                prompts: Vec::new(),
            }]
        }
        Intent::Reply { item, text, .. } => {
            let Some(session) = item.strip_prefix("sample:approval:") else {
                return Vec::new();
            };
            vec![
                Update::Prompts {
                    session: session.to_string(),
                    prompts: Vec::new(),
                },
                Update::Item {
                    session: session.to_string(),
                    line: ChatLine {
                        text: text.clone(),
                        tone: Tone::You,
                        item: None,
                        change: None,
                        under: None,
                        tool: None,
                        request: None,
                    },
                },
            ]
        }
        Intent::WorkingTree { .. } => vec![Update::WorkingTree(Ok(Vec::new()))],
        Intent::ReadMenu(id) => vec![Update::Menu {
            menu: *id,
            rows: Ok(menu_rows(*id)),
        }],
        Intent::ReadProfiles { agent } => {
            let profile = |text: &str, profile: &str, label: &str| MenuRow {
                text: text.to_string(),
                tone: Tone::Plain,
                enter: Some(MenuAct::SetAgentProfile {
                    agent: agent.clone(),
                    name: agent.clone(),
                    profile: profile.to_string(),
                    label: label.to_string(),
                }),
                d: None,
                more: Vec::new(),
            };
            let rows = vec![
                profile(" ● Claude Sonnet 4.5", "sonnet", "Claude Sonnet 4.5"),
                profile("   Claude Opus 4.1", "opus", "Claude Opus 4.1"),
            ];
            vec![Update::Menu {
                menu: MenuId::Profiles,
                rows: Ok(rows),
            }]
        }
        Intent::ReadSetup => vec![Update::Setup(Ok(setup_catalog()))],
        Intent::SignIn { .. } => vec![
            Update::SignInUrl {
                url: "https://claude.ai/oauth/authorize?sample".to_string(),
            },
            Update::SignedIn(Ok(SavedAccount {
                label: "Claude 2".to_string(),
                account_ref: "sample-ref".to_string(),
            })),
        ],
        Intent::Discover(connection) => vec![Update::Models {
            connection: connection.clone(),
            found: Ok(Discovered {
                models: vec![
                    sample_model("claude-sonnet-4-5", "Claude Sonnet 4.5"),
                    sample_model("claude-opus-4-1", "Claude Opus 4.1"),
                ],
                failure: None,
                manual: false,
            }),
        }],
        Intent::Recommend { connection, model } => vec![Update::Recommended {
            connection: connection.clone(),
            model: Ok(sample_model(model, model)),
        }],
        Intent::SaveBackend { model, .. } => {
            vec![Update::Saved(Ok(format!("saved anthropic-2: {model}")))]
        }
        Intent::Act { .. } => vec![Update::Notice(NOT_WIRED.to_string())],
        Intent::ChangeQueued { .. } => Vec::new(),
        Intent::OpenForm { form, opening } => vec![Update::Form {
            form: form.clone(),
            opening: *opening,
            result: Ok(sample_form(form)),
        }],
        Intent::SaveForm { form, opening, .. } => vec![Update::FormSaved {
            form: form.clone(),
            opening: *opening,
            result: Ok("Saved".to_string()),
        }],
        Intent::FormAct { form, opening, .. } => vec![Update::FormNote {
            form: form.clone(),
            opening: *opening,
            text: NOT_WIRED.to_string(),
            tone: Tone::Warn,
        }],
        Intent::ReadApprovalDiff { item } => vec![Update::ApprovalDiff {
            item: item.clone(),
            diff: Err(NOT_WIRED.to_string()),
        }],
        Intent::ReadImage { tab, .. } => vec![Update::ImageRead {
            tab: *tab,
            image: Err(NOT_WIRED.to_string()),
        }],
        Intent::ReadSentImages { tab, request, .. } => vec![Update::SentImages {
            tab: *tab,
            request: request.clone(),
            images: Err(NOT_WIRED.to_string()),
        }],
        Intent::ReadSkills { .. }
        | Intent::Watch { .. }
        | Intent::Interrupt { .. }
        | Intent::Refresh
        | Intent::CancelSignIn
        | Intent::SavePrefs(_)
        | Intent::StopShell { .. }
        | Intent::Voice { .. } => Vec::new(),
    }
}

/// A schedule's form shows only its cadence's fields; any other is a name and a description.
fn sample_form(form: &FormRef) -> Form {
    let field = |key: &str, label: &str, kind, value: &str, when: Option<&str>| FormField {
        key: key.to_string(),
        label: label.to_string(),
        kind,
        value: value.to_string(),
        placeholder: String::new(),
        help: None,
        when: when.map(|value| ("cadence".to_string(), vec![value.to_string()])),
    };
    let action = |label: &str, act| FormAction {
        label: label.to_string(),
        act,
    };
    let (title, fields, actions) = match form {
        FormRef::Edit(Doc::Schedule, id) => {
            let cadence = ["interval", "cron"].map(|value| {
                let label = if value == "cron" { "Cron" } else { "Interval" };
                (value.to_string(), label.to_string())
            });
            let interval = field(
                "interval_secs",
                "Interval seconds",
                FieldKind::Text,
                "",
                Some("interval"),
            );
            let delete = FormAct::Delete {
                label: "nightly eval".to_string(),
                name: "nightly eval".to_string(),
            };
            (
                "nightly eval",
                vec![
                    field("schedule_id", "Schedule ID", FieldKind::Fixed, id, None),
                    field(
                        "display_name",
                        "Display name",
                        FieldKind::Text,
                        "nightly eval",
                        None,
                    ),
                    field(
                        "cadence",
                        "Cadence",
                        FieldKind::Choice(cadence.into()),
                        "cron",
                        None,
                    ),
                    FormField {
                        help: Some("Positive whole number.".to_string()),
                        ..interval
                    },
                    field(
                        "expression",
                        "Cron",
                        FieldKind::Text,
                        "0 2 * * *",
                        Some("cron"),
                    ),
                    field("timezone", "Timezone", FieldKind::Text, "UTC", Some("cron")),
                ],
                vec![
                    action("Run schedule now", FormAct::RunSchedule),
                    action("Delete this schedule", delete),
                ],
            )
        }
        _ => (
            "Sample",
            vec![
                field("name", "Name", FieldKind::Text, "sample", None),
                field("description", "Description", FieldKind::Lines, "", None),
            ],
            Vec::new(),
        ),
    };
    Form {
        form: form.clone(),
        title: title.to_string(),
        note: Vec::new(),
        fields,
        actions,
    }
}

fn sample_model(id: &str, name: &str) -> SetupModel {
    let number = |key, value: &str, min: &str, max: &str| SetupSetting {
        key,
        value: value.to_string(),
        min: Some(min.to_string()),
        max: Some(max.to_string()),
        choices: Vec::new(),
    };
    SetupModel {
        id: id.to_string(),
        name: name.to_string(),
        settings: vec![
            number(SettingKey::ContextWindow, "200000", "1024", "200000"),
            number(SettingKey::MaxOutputTokens, "64000", "1", "64000"),
            SetupSetting {
                key: SettingKey::ReasoningEffort,
                value: "medium".to_string(),
                min: None,
                max: None,
                choices: ["low", "medium", "high"].map(str::to_string).to_vec(),
            },
            number(SettingKey::MaxConcurrent, "4", "1", "64"),
        ],
    }
}

/// The desktop's providers, with one Claude account saved.
fn setup_catalog() -> Vec<SetupProvider> {
    use SetupAuth::{Key, OptionalKey, SignIn};
    let method = |id: &str, name: &str, endpoint: &str, auth| SetupMethod {
        id: id.to_string(),
        name: name.to_string(),
        endpoint: endpoint.to_string(),
        endpoint_fixed: false,
        auth,
        accounts: Vec::new(),
    };
    let provider = |id: &str, name: &str, about: &str, methods| SetupProvider {
        id: id.to_string(),
        name: name.to_string(),
        about: about.to_string(),
        methods,
    };
    let claude = SavedAccount {
        label: "Claude".to_string(),
        account_ref: "sample-ref-0".to_string(),
    };
    vec![
        provider(
            "openai",
            "OpenAI",
            "Sign in with ChatGPT or use an OpenAI API key.",
            vec![
                method(
                    "chat_gpt_oauth",
                    "ChatGPT sign-in",
                    "https://chatgpt.com/backend-api/codex",
                    SignIn,
                ),
                method(
                    "api_key",
                    "OpenAI API key",
                    "https://api.openai.com/v1",
                    Key,
                ),
            ],
        ),
        provider(
            "anthropic",
            "Anthropic",
            "Use a Claude Pro or Max subscription, or an Anthropic API key.",
            vec![
                SetupMethod {
                    accounts: vec![claude],
                    ..method(
                        "claude_oauth",
                        "Claude sign-in",
                        "claude-cli://subscription",
                        SignIn,
                    )
                },
                SetupMethod {
                    endpoint_fixed: true,
                    ..method(
                        "api_key",
                        "Anthropic API key",
                        "https://api.anthropic.com/v1",
                        Key,
                    )
                },
            ],
        ),
        provider(
            "grok",
            "Grok",
            "Use SuperGrok, an eligible X Premium+ subscription, or an xAI API key.",
            vec![
                method(
                    "grok_oauth",
                    "Grok sign-in",
                    "https://cli-chat-proxy.grok.com/v1",
                    SignIn,
                ),
                method("api_key", "xAI API key", "https://api.x.ai/v1", Key),
            ],
        ),
        provider(
            "local",
            "Local",
            "Ollama, llama.cpp, vLLM, or another OpenAI-compatible server.",
            vec![method(
                "optional_api_key",
                "Endpoint + optional key",
                "http://127.0.0.1:11434/v1",
                OptionalKey,
            )],
        ),
        provider(
            "openrouter",
            "OpenRouter",
            "Use one API key for OpenRouter's advertised models.",
            vec![method(
                "api_key",
                "OpenRouter API key",
                "https://openrouter.ai/api/v1",
                Key,
            )],
        ),
    ]
}

/// Each section's document: its kind, "+ New" row, id and title.
const SECTIONS: [(Doc, &str, &str, &str); 5] = [
    (Doc::Skill, " + New skill", "code-review", "Code review"),
    (Doc::Trigger, " + New trigger", "nightly", "Nightly eval"),
    (
        Doc::Schedule,
        " + New schedule",
        "nightly-eval",
        "nightly eval",
    ),
    (
        Doc::EventSource,
        " + New event source",
        "github-push",
        "GitHub push",
    ),
    (Doc::RemoteTool, " + New remote tools", "linear", "linear"),
];

/// A section's "+ New" row and its document, with the acts a source gives them.
fn section_rows(doc: Doc, new: &str, id: &str, title: &str) -> Vec<MenuRow> {
    let open = MenuAct::Open(FormRef::Edit(doc, id.to_string()));
    let duplicate = MenuAct::Duplicate(doc, id.to_string());
    let delete = MenuAct::ConfirmDelete {
        doc,
        id: id.to_string(),
        label: title.to_string(),
        name: title.to_string(),
    };
    let mut more = vec![("Open".to_string(), open.clone())];
    if doc != Doc::RemoteTool {
        more.push(("Duplicate".to_string(), duplicate));
    }
    more.push((format!("Delete {}…", doc.noun()), delete));
    let on_off = matches!(doc, Doc::Skill | Doc::Trigger).then(|| MenuAct::SetEnabled {
        doc,
        id: id.to_string(),
        label: title.to_string(),
        enabled: false,
    });
    vec![
        MenuRow {
            text: new.to_string(),
            tone: Tone::Plain,
            enter: Some(MenuAct::Open(FormRef::New(doc))),
            d: None,
            more: Vec::new(),
        },
        MenuRow {
            text: format!(" {title}"),
            tone: Tone::Plain,
            enter: Some(open),
            d: on_off,
            more,
        },
    ]
}

/// Today's static rows, which take no act but adding a provider and choosing an agent's
/// profile, one document per section, and two installed workflows.
fn menu_rows(id: MenuId) -> Vec<MenuRow> {
    let row = |text: &str, tone, enter| MenuRow {
        text: text.to_string(),
        tone,
        enter,
        d: None,
        more: Vec::new(),
    };
    if let Some(&(doc, new, doc_id, title)) = SECTIONS.iter().find(|(doc, ..)| doc.menu() == id) {
        return section_rows(doc, new, doc_id, title);
    }
    match id {
        MenuId::AllowedFolders => {
            let path = "~/Repos".to_string();
            let read = MenuAct::SetFolderAccess {
                path: path.clone(),
                access: "read".to_string(),
            };
            let add = Some(MenuAct::Open(FormRef::AddFolder));
            vec![
                row(" + Add a folder", Tone::Plain, add),
                MenuRow {
                    d: Some(read),
                    more: vec![("Remove".to_string(), MenuAct::RemoveFolder(path))],
                    ..row(" ~/Repos   Read and write", Tone::Plain, None)
                },
            ]
        }
        MenuId::UxPlugins => vec![row(" review panel   code review pack", Tone::Plain, None)],
        MenuId::Nodes => sample_nodes(),
        MenuId::Sharing => sample_sharing(),
        MenuId::Packs => {
            let search = Some(MenuAct::Open(FormRef::PackSearch));
            vec![
                row(" INSTALLED", Tone::Label, None),
                row(" acme/git   1.0.0, 1.1.0 available", Tone::Plain, None),
                row("   Adds 2 agents · 1 skill", Tone::Label, None),
                row(" REGISTRY", Tone::Label, None),
                row(" Search   Packs and plugins", Tone::Plain, search),
                row(" acme/git   Git tools · Installed", Tone::Label, None),
                row(" acme/ocr   Reads the text in an image", Tone::Plain, None),
                row(" ACCOUNT", Tone::Label, None),
                row(
                    " Sign in   A token from your registry dashboard",
                    Tone::Plain,
                    None,
                ),
            ]
        }
        MenuId::Workflows => [
            (
                " review_changes   Review a diff with three readers",
                "review_changes",
            ),
            (" release_notes   promoted", "release_notes"),
        ]
        .map(|(text, name)| {
            let prompt = format!("use the {name} workflow: ");
            row(text, Tone::Plain, Some(MenuAct::Insert { text: prompt }))
        })
        .into(),
        _ => menu(id)
            .0
            .iter()
            .map(|shown| {
                let add = (shown.text == ADD_PROVIDER).then_some(MenuAct::OpenSetup);
                let mut row = row(&shown.text, shown.tone, add);
                if id == MenuId::Agents && shown.selectable() && shown.tone == Tone::Plain {
                    let name = shown.text.trim().to_string();
                    let choose = MenuAct::ChooseProfile {
                        agent: name.clone(),
                        name,
                    };
                    row.more = vec![("Inference profile…".to_string(), choose)];
                }
                row
            })
            .collect(),
    }
}

fn sample_node(did: &str, name: &str, local: bool) -> NodeRef {
    NodeRef {
        did: did.to_string(),
        name: name.to_string(),
        local,
    }
}

/// This computer, current; an approved remote; a remote waiting to be accepted; then Add node.
fn sample_nodes() -> Vec<MenuRow> {
    let studio = sample_node("did:key:z6MkStudio0001", "studio", true);
    let rack = sample_node("did:key:z6MkRack70002", "rack-7", false);
    let lab = sample_node("did:key:z6MkLabBox003", "lab-box", false);
    let saved = |node: &NodeRef| {
        vec![
            (
                "Rename".to_string(),
                MenuAct::Open(FormRef::RenameNode(node.did.clone())),
            ),
            (
                "Check connection".to_string(),
                MenuAct::Node(NodeAct::Check { node: node.clone() }),
            ),
            (
                "Remove connection".to_string(),
                MenuAct::Node(NodeAct::Remove {
                    node: node.clone(),
                    confirmed: false,
                }),
            ),
        ]
    };
    let use_node = |node: &NodeRef| {
        Some(MenuAct::Node(NodeAct::Use {
            node: node.clone(),
            confirmed: false,
        }))
    };
    vec![
        MenuRow {
            text: " ● studio           On this device                   Studio0001".to_string(),
            tone: Tone::Plain,
            enter: use_node(&studio),
            d: None,
            more: Vec::new(),
        },
        MenuRow {
            text: "   rack-7           Remote                           Rack70002".to_string(),
            tone: Tone::Plain,
            enter: use_node(&rack),
            d: None,
            more: saved(&rack),
        },
        MenuRow {
            text: " ○ lab-box          Waiting for lab-box to accept    LabBox003".to_string(),
            tone: Tone::Label,
            enter: Some(MenuAct::Node(NodeAct::Status { node: lab.clone() })),
            d: None,
            more: saved(&lab),
        },
        MenuRow {
            text: " + Add node".to_string(),
            tone: Tone::Plain,
            enter: Some(MenuAct::Open(FormRef::AddNode)),
            d: None,
            more: Vec::new(),
        },
    ]
}

/// The desktop's three groups: a device waiting, this app and one device with access, and one
/// past device.
fn sample_sharing() -> Vec<MenuRow> {
    let row = |text: &str, tone| MenuRow {
        text: text.to_string(),
        tone,
        enter: None,
        d: None,
        more: Vec::new(),
    };
    let phone = "did:key:z6MkPhone0004".to_string();
    vec![
        row(" Who can use studio, and how they got in.", Tone::Label),
        row(" Devices waiting", Tone::Label),
        MenuRow {
            enter: Some(MenuAct::Sharing(SharingAct::Approve {
                device: phone.clone(),
            })),
            d: Some(MenuAct::Sharing(SharingAct::Deny { device: phone })),
            ..row(" Request from Phone0004 · waiting", Tone::Plain)
        },
        row(" Devices with access", Tone::Label),
        row(" This app: has access", Tone::Plain),
        MenuRow {
            more: vec![(
                "Revoke".to_string(),
                MenuAct::Sharing(SharingAct::Revoke {
                    device: "did:key:z6MkLaptop005".to_string(),
                    confirmed: false,
                }),
            )],
            ..row(" Laptop005: has access", Tone::Plain)
        },
        row(" Past devices", Tone::Label),
        row(" Tablet006: revoked", Tone::Label),
    ]
}

pub const PICKER_FOOTER: &str = " enter open · esc back";

pub const MENUS: [MenuId; 5] = [
    MenuId::Accounts,
    MenuId::Agents,
    MenuId::Tools,
    MenuId::Tasks,
    MenuId::Status,
];

/// A row of the Tools menu the jump bar also lists, with its detail.
pub const TOOLS_PACK: (&str, &str) = ("Tools > code review pack", "3 tools");

const ADD_PROVIDER: &str = " + Add a provider";

const ACCOUNTS: &[SidebarRow] = &[
    item(ADD_PROVIDER, Tone::Plain),
    item(" ● Claude    subscription    signed in", Tone::Plain),
    item(" ● Codex     subscription    signed in", Tone::Plain),
    item(" ○ Grok      not signed in", Tone::Label),
    item(" ○ Cloud     not signed in", Tone::Label),
];

/// The sections of the desktop app's Node page, in its order.
const NODE_SETTINGS: &[SidebarRow] = &[
    note(" CONFIGURE", Tone::Label),
    row(" Node", Tone::Plain, RowAction::NodeForm),
    opens(" Agents", MenuId::Agents),
    opens(" Skills", MenuId::Skills),
    opens(" Providers", MenuId::Accounts),
    opens(" Sharing", MenuId::Sharing),
    note(" AUTOMATION", Tone::Label),
    opens(" Tasks", MenuId::Tasks),
    opens(" Triggers", MenuId::Triggers),
    opens(" Schedules", MenuId::Schedules),
    opens(" Event sources", MenuId::EventSources),
    opens(" Workflows", MenuId::Workflows),
    note(" TOOLS", Tone::Label),
    opens(" Tools", MenuId::Tools),
    opens(" Remote Tools", MenuId::RemoteTools),
    opens(" Allowed folders", MenuId::AllowedFolders),
    note(" PACKS", Tone::Label),
    opens(" Packs", MenuId::Packs),
    opens(" UX Plugins", MenuId::UxPlugins),
];

/// The sections of the desktop app's Settings page.
const APP_SETTINGS: &[SidebarRow] = &[
    opens(" General", MenuId::General),
    opens(" Developer", MenuId::Developer),
    opens(" Experimental features", MenuId::Experimental),
];

const AGENTS_MENU: &[SidebarRow] = &[
    item(" Engineer", Tone::Plain),
    item(" Reviewer", Tone::Plain),
    item(" Researcher", Tone::Plain),
    BLANK,
    item(" + New agent", Tone::Plain),
];

const TOOLS: &[SidebarRow] = &[
    item(" filesystem    12 tools", Tone::Plain),
    item(" git pack       8 tools", Tone::Plain),
    item(" web pack       3 tools", Tone::Plain),
    item(" mcp: linear    off", Tone::Label),
    item(" code review pack   3 tools", Tone::Plain),
];

const TASKS: &[SidebarRow] = &[
    item(" nightly eval     02:00", Tone::Plain),
    item(" triage inbox    hourly", Tone::Plain),
    item(" pack sync         idle", Tone::Label),
];

const STATUS: &[SidebarRow] = &[
    item(" ○ runtime    not connected", Tone::Label),
    item(" ○ DefraDB    not connected", Tone::Label),
];

pub fn menu(id: MenuId) -> (&'static [SidebarRow], &'static str) {
    match id {
        MenuId::Accounts => (ACCOUNTS, " gents accounts login signs in · esc back"),
        MenuId::Agents => (AGENTS_MENU, " enter make default · . more · esc back"),
        MenuId::Tools => (TOOLS, " esc back"),
        MenuId::Tasks => (TASKS, " enter run now · d on/off · esc back"),
        MenuId::Status => (STATUS, " esc back"),
        MenuId::NodeSettings => (NODE_SETTINGS, " enter open · esc back"),
        MenuId::AppSettings => (APP_SETTINGS, " enter open · esc back"),
        MenuId::Workflows => (&[], " enter use it · esc back"),
        MenuId::Skills | MenuId::Triggers => (&[], " enter open · d on/off · . more · esc back"),
        MenuId::Schedules | MenuId::EventSources | MenuId::RemoteTools => {
            (&[], " enter open · . more · esc back")
        }
        MenuId::AllowedFolders => (&[], " d read only or read and write · . more · esc back"),
        MenuId::Packs => (&[], " enter open or install · . more · esc back"),
        MenuId::UxPlugins | MenuId::Developer | MenuId::Experimental => (&[], " esc back"),
        MenuId::Profiles => (&[], " enter use · esc back"),
        MenuId::Usage => (&[], " enter refresh · esc back"),
        MenuId::Nodes => (&[], " enter switch · . more · esc back"),
        MenuId::Sharing => (&[], " enter approve · d deny · . more · esc back"),
        MenuId::More => (&[], " enter choose · esc back"),
        MenuId::Ask => (&[], " enter choose · esc cancel"),
        MenuId::General => (&[], " enter change · esc back"),
        MenuId::KeySets | MenuId::Themes => (&[], " enter use · esc back"),
    }
}

/// What a menu read with no rows says, one row per sentence, as the desktop says it.
pub fn empty(id: MenuId) -> &'static [&'static str] {
    match id {
        MenuId::Skills => &[
            " No skills yet.",
            " A skill is instructions and tool references an agent can load by name.",
        ],
        MenuId::Triggers => &[
            " No triggers.",
            " A trigger runs a task on a schedule or when something happens.",
        ],
        MenuId::Schedules => &[" No schedules.", " A trigger binds a task to a schedule."],
        MenuId::EventSources => &[
            " No event sources.",
            " A trigger binds a task to a reusable source.",
        ],
        MenuId::RemoteTools => &[
            " No remote tools.",
            " Add an MCP connection, then select its tools in a Tools document.",
        ],
        MenuId::AllowedFolders => &[
            " None added.",
            " The working folder is always readable. Other paths are asked about.",
        ],
        MenuId::UxPlugins => &[" None loaded."],
        MenuId::Developer | MenuId::Experimental => &[" Nothing to set up here on this computer."],
        _ => &[" none"],
    }
}

/// The keys overlay's rows for `set`: what each does, then its keys.
pub fn key_rows(set: KeySet) -> &'static [(&'static str, &'static str)] {
    match set {
        KeySet::Regular => REGULAR_KEYS,
        KeySet::Vim => VIM_KEYS,
        KeySet::Emacs => EMACS_KEYS,
    }
}

const REGULAR_KEYS: &[(&str, &str)] = &[
    ("Send, or stop the turn", "enter · esc · ctrl-c"),
    ("New line", "shift-enter · alt-enter · ctrl-j"),
    (
        "Text editing",
        "opt/ctrl-arrows word · cmd-arrows line · opt-bs word",
    ),
    ("Paste an image", "ctrl-v, or paste its file's path"),
    ("Back one layer", "esc"),
    ("Quick-jump bar", "ctrl-p · F1"),
    ("Slash commands", "/"),
    (
        "Run a shell command",
        "! on an empty box, enter run, esc or bs leave",
    ),
    ("Keys overlay", "? on an empty box · /help"),
    (
        "Search the focused pane",
        "ctrl-f, enter / shift-enter for matches",
    ),
    ("Move between panes", "F6 / shift-F6"),
    ("The running rows", "ctrl-↑ · alt-↑"),
    ("Switch session", "ctrl-o"),
    ("Mailbox", "ctrl-y"),
    ("New session", "ctrl-t"),
    ("Next or previous session", "ctrl-pgdn / ctrl-pgup"),
    ("Switch node", "ctrl-p, then Nodes"),
    ("Toggle the sessions sidebar", "ctrl-b"),
    ("Toggle the right sidebar", "ctrl-r"),
    (
        "Right sidebar: expand, width",
        "z · < > · = resets · drag its edge",
    ),
    ("Scroll a diff sideways", "← → · home/end · shift-wheel"),
    ("Scroll the focused pane", "up/down · pgup/pgdn"),
    ("Open or close the last run", "ctrl-l, or click a run line"),
    ("Quit", "ctrl-q · ctrl-c twice"),
    (
        "ctrl-c",
        "stops a command, then clears, then stops the turn",
    ),
];

const VIM_KEYS: &[(&str, &str)] = &[
    ("Normal and input modes", "i / esc"),
    (
        "Move between panes",
        "h / l, ctrl-w h/j/k/l · ctrl-w w · F6 / shift-F6",
    ),
    ("The running rows", "ctrl-↑ · alt-↑"),
    ("Switch session", "g s"),
    ("Mailbox", "g m"),
    ("Next or previous session", "gt / gT"),
    ("New session", ":tabnew"),
    ("Close the pane", "ctrl-w q"),
    ("Switch node", ": then Nodes"),
    ("Toggle the sessions sidebar", "[ or ctrl-w ["),
    ("Toggle the right sidebar", "] or ctrl-w ]"),
    (
        "Right sidebar: expand, width",
        "z · < > · = resets · drag its edge",
    ),
    (
        "Scroll a diff sideways",
        "← →, h/l once expanded · home/end · shift-wheel",
    ),
    ("Quick-jump bar", ": / ctrl-p · F1"),
    ("Slash commands", "/ while writing"),
    (
        "Run a shell command",
        "! on an empty box, enter run, esc or bs leave",
    ),
    ("Paste an image", "ctrl-v, or paste its file's path"),
    ("Search the focused pane", "/ in normal mode"),
    ("Back one layer", "esc"),
    ("Keys overlay", "?"),
    ("Scroll the focused pane", "j/k · pgup/pgdn · gg / G"),
    ("Open or close the last run", "ctrl-l, or click a run line"),
    ("Send, or stop the turn", "enter · s · esc"),
    ("New line", "shift-enter · alt-enter · ctrl-j"),
    (
        "Text editing",
        "opt/ctrl-arrows word · cmd-arrows line · opt-bs word",
    ),
    ("Quit", ":q then enter · ctrl-c twice"),
    (
        "ctrl-c",
        "stops a command, then clears, then stops the turn",
    ),
];

const EMACS_KEYS: &[(&str, &str)] = &[
    ("Move between panes", "ctrl-x o · F6 / shift-F6"),
    ("The running rows", "ctrl-↑ · alt-↑"),
    ("Switch session", "ctrl-x b"),
    ("Mailbox", "ctrl-x m"),
    ("Next or previous session", "ctrl-x n / ctrl-x p"),
    ("New session", "ctrl-x t"),
    ("Close the pane", "ctrl-x 0"),
    ("Switch node", "alt-x, then Nodes"),
    ("Toggle the sessions sidebar", "ctrl-x ["),
    ("Toggle the right sidebar", "ctrl-x ]"),
    (
        "Right sidebar: expand, width",
        "z · < > · = resets · drag its edge",
    ),
    (
        "Scroll a diff sideways",
        "← → · ctrl-x < / > · home/end · shift-wheel",
    ),
    ("Quick-jump bar", "alt-x / ctrl-x x · F1"),
    ("Slash commands", "/"),
    (
        "Run a shell command",
        "! on an empty box, enter run, ctrl-g or bs leave",
    ),
    ("Search the focused pane", "ctrl-s"),
    ("Back one layer", "ctrl-g"),
    ("Keys overlay", "ctrl-x ?"),
    (
        "Scroll the focused pane",
        "ctrl-n/p · pgup/pgdn · alt-< / alt->",
    ),
    ("Open or close the last run", "ctrl-l, or click a run line"),
    ("Send, or stop the turn", "enter · ctrl-g · ctrl-c"),
    ("New line", "shift-enter · alt-enter · ctrl-j"),
    (
        "Text editing",
        "opt/ctrl-arrows word · cmd-arrows line · opt-bs word",
    ),
    ("Paste an image", "ctrl-v, or paste its file's path"),
    ("Quit", "ctrl-x ctrl-c · ctrl-c twice"),
    (
        "ctrl-c",
        "stops a command, then clears, then stops the turn",
    ),
];

pub const DIFF_BACK_ROW: &str = " esc back to files";

#[cfg(test)]
mod tests {
    use super::*;

    fn read(intent: Intent) -> Vec<MenuRow> {
        match answer(&intent).as_slice() {
            [Update::Menu { rows: Ok(rows), .. }] => rows.clone(),
            other => panic!("{intent:?}: {other:?}"),
        }
    }

    #[test]
    fn sample_menus_have_rows_for_every_section() {
        for doc in [
            Doc::Skill,
            Doc::Trigger,
            Doc::Schedule,
            Doc::EventSource,
            Doc::RemoteTool,
        ] {
            let rows = read(Intent::ReadMenu(doc.menu()));
            assert_eq!(rows[0].enter, Some(MenuAct::Open(FormRef::New(doc))));
            assert!(
                rows[1].enter.is_some() && !rows[1].more.is_empty(),
                "{doc:?}"
            );
        }
        let folders = read(Intent::ReadMenu(MenuId::AllowedFolders));
        assert_eq!(folders[0].enter, Some(MenuAct::Open(FormRef::AddFolder)));
        assert!(folders[1].d.is_some() && !folders[1].more.is_empty());
        assert!(!read(Intent::ReadMenu(MenuId::UxPlugins)).is_empty());
        let search = Some(MenuAct::Open(FormRef::PackSearch));
        let packs = read(Intent::ReadMenu(MenuId::Packs));
        assert!(packs.iter().any(|row| row.enter == search));

        let engineer = &read(Intent::ReadMenu(MenuId::Agents))[0];
        let choose = MenuAct::ChooseProfile {
            agent: "Engineer".to_string(),
            name: "Engineer".to_string(),
        };
        assert_eq!(engineer.more, [("Inference profile…".to_string(), choose)]);
        let agent = "Engineer".to_string();
        let profiles = read(Intent::ReadProfiles { agent });
        assert!(profiles
            .iter()
            .all(|row| matches!(row.enter, Some(MenuAct::SetAgentProfile { .. }))));
    }

    #[test]
    fn sample_nodes_and_sharing_menus_carry_the_sources_acts() {
        let nodes = read(Intent::ReadMenu(MenuId::Nodes));
        let studio = sample_node("did:key:z6MkStudio0001", "studio", true);
        let use_studio = MenuAct::Node(NodeAct::Use {
            node: studio,
            confirmed: false,
        });
        assert_eq!(nodes[0].enter, Some(use_studio));

        let remote = nodes
            .iter()
            .find(|row| row.text.contains("rack-7"))
            .expect("rack-7");
        let Some(MenuAct::Node(NodeAct::Use { node: rack, .. })) = &remote.enter else {
            panic!("{remote:?}");
        };
        let labels: Vec<_> = remote
            .more
            .iter()
            .map(|(label, _)| label.as_str())
            .collect();
        assert_eq!(labels, ["Rename", "Check connection", "Remove connection"]);
        let acts: Vec<_> = remote.more.iter().map(|(_, act)| act.clone()).collect();
        assert_eq!(
            acts,
            [
                MenuAct::Open(FormRef::RenameNode(rack.did.clone())),
                MenuAct::Node(NodeAct::Check { node: rack.clone() }),
                MenuAct::Node(NodeAct::Remove {
                    node: rack.clone(),
                    confirmed: false,
                }),
            ]
        );

        let waiting = nodes
            .iter()
            .find(|row| row.text.contains("Waiting for"))
            .expect("a waiting node");
        assert!(matches!(
            waiting.enter,
            Some(MenuAct::Node(NodeAct::Status { .. }))
        ));
        let add = nodes.last().expect("rows");
        assert_eq!(add.text, " + Add node");
        assert_eq!(add.enter, Some(MenuAct::Open(FormRef::AddNode)));

        let sharing = read(Intent::ReadMenu(MenuId::Sharing));
        let waiting = sharing
            .iter()
            .find_map(|row| match &row.enter {
                Some(MenuAct::Sharing(SharingAct::Approve { device })) => Some((row, device)),
                _ => None,
            })
            .expect("a waiting device");
        let deny = MenuAct::Sharing(SharingAct::Deny {
            device: waiting.1.clone(),
        });
        assert_eq!(waiting.0.d, Some(deny));
        let revocable = sharing
            .iter()
            .find(|row| !row.more.is_empty())
            .expect("a revocable device");
        let [(label, MenuAct::Sharing(SharingAct::Revoke { confirmed, .. }))] =
            revocable.more.as_slice()
        else {
            panic!("{revocable:?}");
        };
        assert_eq!((label.as_str(), *confirmed), ("Revoke", false));
    }

    #[test]
    fn every_key_set_says_how_to_switch_nodes() {
        for (set, keys) in [
            (KeySet::Regular, "ctrl-p, then Nodes"),
            (KeySet::Vim, ": then Nodes"),
            (KeySet::Emacs, "alt-x, then Nodes"),
        ] {
            assert!(key_rows(set).contains(&("Switch node", keys)), "{set:?}");
        }
    }
}
