pub mod bang;
pub mod changes;
pub mod fields;
pub mod form;
mod history;
pub mod input;
pub mod layers;
mod mailbox;
pub(crate) mod markdown;
mod mouse;
mod picks;
pub(crate) mod pin;
pub(crate) mod prompt;
pub mod search;
pub(crate) mod selection;
pub(crate) mod sent;
pub mod setup;
mod side;
pub(crate) mod strip;
mod table;
pub mod transcript;
mod welcome;
pub mod work;

use std::sync::mpsc::Sender;
use std::time::Instant;

use rapidhash::{HashMapExt, RapidHashMap};
use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;

use crate::app::input::LINES_SHOWN;
use crate::commands::{Effect, COMMANDS};
use crate::draw::agent::{slash_area, slash_rows, text_room};
use crate::draw::panel::{self, Panel};
use crate::draw::theme::Theme;
use crate::filter::{rank, subsequence};
use crate::keys::{in_line, Action, Dir, KeyCtx, KeySet, Keymap};
use crate::layout::{
    conversation_area, layout, running_area, sessions_can_dock, sidebar_can_dock,
    sidebar_rows_area, Panes, Right, Screen, Wanted, PAD_Y, SHORT_H,
};
use crate::sample::{
    answer, note, MenuId, RowAction, Scope, SidebarRow, Tone, View, START_SESSION,
};
use crate::source::{
    Agent, BackgroundCall, Change, Connection, Day, Image, Intent, Job, MailboxEntry, MenuRow,
    NodeRef, Prefs, Readiness, Session, Skill, Update, NOT_SENT,
};
use fields::Field;
use form::FormState;
use layers::{Layer, LayerKind};
use picks::Picks;

pub const UNAVAILABLE_REASON_COLUMNS: usize = 44;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackAction {
    CloseLayer,
    ClearTransient,
    LeavePanel,
    Search,
    Diff,
    Subagent,
    Listed,
    Shell,
    Note,
    VimNormal,
    Edit,
    Walk,
    Answering,
    Stop,
    None,
}
use pin::PIN_MIN_ROWS;
use search::Search;
use setup::Setup;
use transcript::{ChatLine, Tab};

pub(crate) const NOT_WIRED: &str = "not wired yet";
const SOURCE_GONE: &str = "the runtime source stopped: reopen the shell";
const CONNECTING: &str = "still connecting to the runtime";
const STOPPING: &str = "stopping the turn";
const NOTHING_RUNNING: &str = "nothing is running";
const CTRL_C_AGAIN: &str = "ctrl-c again to quit";
const STARTING: &str = "starting the session, try again in a moment";
const READING_IMAGE: &str = "Reading the image.";
const IMAGES_ONLY_IN_MESSAGES: &str = "Only a message carries images: remove them first.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Sessions,
    /// The prompt the conversation shows above the message box.
    Panel,
    Agent,
    Sidebar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Input,
}

/// What a row of the slash list runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashRun {
    Effect(Effect),
    Skill(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashRow {
    pub name: String,
    pub about: String,
    pub run: SlashRun,
}

/// What `send_as` sends the box's text as.
enum Sending {
    Text,
    Steer,
    Skill(String),
    Goal,
}

/// Each day's sessions under its header, in list order, marked `•` for the `open` session, `!`
/// for one in `waiting`, and `◦` for the rest.
pub fn session_rows(sessions: &[Session], open: Option<&str>, waiting: &[&str]) -> Vec<SidebarRow> {
    let mut rows = Vec::new();
    for day in [Day::Today, Day::Yesterday, Day::Older] {
        let mut listed = sessions
            .iter()
            .enumerate()
            .filter(|(_, session)| session.day == day)
            .peekable();
        if listed.peek().is_none() {
            continue;
        }
        if !rows.is_empty() {
            rows.push(note("", Tone::Plain));
        }
        let header = format!(" {}", day.label().to_uppercase());
        rows.push(SidebarRow {
            text: header.into(),
            ..note("", Tone::Label)
        });
        let tone = if day == Day::Older {
            Tone::Secondary
        } else {
            Tone::Plain
        };
        rows.extend(listed.map(|(index, session)| {
            let id = session.id.as_str();
            let mark = match () {
                _ if open == Some(id) => '•',
                _ if waiting.contains(&id) => '!',
                _ => '◦',
            };
            SidebarRow {
                text: format!(" {mark} {}", session.name).into(),
                tone,
                action: RowAction::OpenSession(index),
                name: session.name.clone().into(),
                date: day.label(),
            }
        }));
    }
    rows
}

/// An image read asked for `tab`, with the paste its box takes if the read fails.
struct PendingImage {
    tab: u64,
    pasted: String,
    path: Option<String>,
}

pub struct App {
    pub size: (u16, u16),
    pub keymap: Keymap,
    pub focus: Pane,
    pub theme: Theme,
    pub motion: bool,
    pub mode: Mode,
    pub sessions_wanted: bool,
    pub view: View,
    pub scope: Scope,
    pub sessions_sel: usize,
    /// The selected row of the left pane's Mailbox box, while the selection is there and not on
    /// a session.
    pub mailbox_sel: Option<usize>,
    pub view_sel: [usize; 4],
    pub notice: Option<String>,
    pub tabs: Vec<Tab>,
    pub active: usize,
    /// The subagent the Subagent view shows, from the active tab's running rows. Held only
    /// while that view is the sidebar's.
    pub subagent: Option<Tab>,
    /// Whether the right pane was wanted, and its view, as the shown subagent opened, for esc
    /// to put back.
    before_subagent: (bool, View),
    pub diff: Option<usize>,
    pub diff_scroll: usize,
    /// Columns the open diff's rows are scrolled sideways, past their pinned sign.
    pub diff_x: usize,
    /// The docked right panel's share of the window in thousandths, once resized.
    pub side: Option<u16>,
    /// Whether the right pane's layer takes the whole window, as `z` opens it.
    pub expanded: bool,
    /// While a drag on the gap before the docked right panel resizes it: the columns from the
    /// pointer to the panel.
    pub(super) resizing: Option<u16>,
    pub layers: Vec<Layer>,
    /// The selected row of the open slash list, as a position in `slash_matches`.
    pub slash: Option<usize>,
    pub search: Option<Search>,
    pub sessions: Vec<Session>,
    pub agents: Vec<Agent>,
    /// The agent they are for, and its skills.
    pub skills: (String, Vec<Skill>),
    pub jobs: Vec<Job>,
    pub jobs_as_of: String,
    /// The address of the job whose detail the Workflows view shows.
    pub job_open: Option<String>,
    pub background: Vec<BackgroundCall>,
    pub background_as_of: String,
    /// The open mailbox items asked of this node, as last told.
    pub mailbox: Vec<MailboxEntry>,
    /// The doc id of the mailbox item the conversation shows as its panel.
    pub shown_item: Option<String>,
    picks: Picks,
    /// Every tab's tools share one root, so its working tree is the app's. `None` until read.
    pub working_tree: Option<Result<Vec<Change>, String>>,
    /// Each menu's rows as last read; a menu not read yet has none.
    pub menus: RapidHashMap<MenuId, Result<Vec<MenuRow>, String>>,
    /// The menu `MenuId::More` acts on, and the row it was opened for as its title.
    more: Option<(MenuId, String)>,
    /// The title of the question `MenuId::Ask` shows.
    asked: String,
    /// The agent `MenuId::Profiles` lists for.
    profiles_of: Option<String>,
    /// The Setup layer's state, from when it last opened.
    pub setup: Option<Setup>,
    /// The Form layer's state, from when it last opened.
    pub form: Option<FormState>,
    /// The number the last form opening took.
    openings: u64,
    /// The openings whose save is out, so its answer shows once its form is closed.
    saving: Vec<u64>,
    /// Without a source, the sample answers each intent at once.
    intents: Option<Sender<Intent>>,
    source_closed: bool,
    switching_node: bool,
    pub connection: Connection,
    pub branch: Option<String>,
    /// The shell's folder, with the home folder as `~`.
    pub folder: Option<String>,
    /// The hands-free conversation's state, while one runs.
    pub voice: Option<crate::source::VoiceState>,
    /// The words of the turn the user is speaking, shown in the empty message box.
    pub voice_heard: String,
    /// The node the shell is on, as the source last told it.
    pub node: Option<NodeRef>,
    /// The node before the last switch, for Switch to last node.
    pub last_node: Option<NodeRef>,
    /// Each node left this process, by DID: its tabs, the active one and their sends.
    stashed: RapidHashMap<String, (Vec<Tab>, usize, Vec<sent::Sent>)>,
    /// The conversation text a left drag covers; kept after the release until the next press.
    pub(crate) selection: Option<selection::Selection>,
    /// The time the shell last drew at, for spinners and how long things have run. Set by the
    /// input loop only.
    pub(crate) now: Option<Instant>,
    /// When the shell started: the phase of spinners with no start of their own.
    pub(crate) epoch: Instant,
    /// Text the terminal copies after this input.
    clipboard: Option<String>,
    /// The image read that is out.
    reading: Option<PendingImage>,
    /// Image reads asked for while another was out, in order.
    queued_images: Vec<PendingImage>,
    /// The messages this shell sent whose own line shows, while they may still fail.
    pub(crate) sent: Vec<sent::Sent>,
    /// The request of each send the source has not answered, once per send (Lean `State.wire`).
    unanswered: Vec<String>,
    /// The request of each send answered `Accepted` whose turn has not started.
    accepted: Vec<String>,
    next_tab: u64,
    /// The id the next `!` command runs as, unique for the process.
    next_run: u64,
    quit: bool,
}

/// The box's first word after `/`, and the rest trimmed.
fn slash_words(text: &str) -> (&str, &str) {
    let text = text.strip_prefix('/').unwrap_or(text);
    let (name, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (name, rest.trim())
}

fn first_selectable(rows: &[SidebarRow]) -> usize {
    rows.iter().position(SidebarRow::selectable).unwrap_or(0)
}

fn default_agent(agents: &[Agent]) -> Option<&Agent> {
    agents.iter().find(|agent| agent.ready == Readiness::Ready)
}

/// Why `agent` cannot run, in a notice's words; none when it can.
fn cannot_run(agent: &Agent) -> Option<String> {
    match &agent.ready {
        Readiness::Ready => None,
        Readiness::SignedOut => Some(format!("{} is signed out", agent.name)),
        Readiness::Unavailable(why) => Some(format!("{} cannot run: {why}", agent.name)),
    }
}

/// One step within `0..=max`. A value left past `max` by a resize comes back to `max` first,
/// so the step moves at once.
fn stepped(value: usize, increase: bool, max: usize) -> usize {
    let value = value.min(max);
    if increase {
        (value + 1).min(max)
    } else {
        value.saturating_sub(1)
    }
}

/// How far a scroll moves: a row, a screenful, or to the first or last row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum By {
    Row,
    Page,
    End,
}

/// `scroll`, counted up from the bottom of `total` rows, moved `by` within `height`, a page
/// being `page` rows, and kept where the top row still fills the screen.
fn scrolled(scroll: usize, up: bool, by: By, total: usize, height: u16, page: u16) -> usize {
    let height = usize::from(height);
    let max = total.saturating_sub(height);
    let by = match by {
        By::Row => 1,
        By::Page => usize::from(page),
        By::End => max,
    };
    let scroll = scroll.min(max);
    if up {
        (scroll + by).min(max)
    } else {
        scroll.saturating_sub(by)
    }
}

fn step_row(rows: &[SidebarRow], from: usize, forward: bool) -> usize {
    let found = if forward {
        (from + 1..rows.len()).find(|&index| rows[index].selectable())
    } else {
        (0..from).rev().find(|&index| rows[index].selectable())
    };
    found.unwrap_or(from)
}

impl App {
    pub fn new(set: KeySet, width: u16, height: u16) -> App {
        let mut app = App {
            size: (width, height),
            keymap: Keymap::new(set),
            focus: Pane::Agent,
            theme: Theme::Dark,
            motion: true,
            mode: Mode::Input,
            sessions_wanted: true,
            view: View::Diff,
            scope: Scope::Session,
            sessions_sel: START_SESSION,
            mailbox_sel: None,
            view_sel: [0; 4],
            notice: None,
            tabs: Vec::new(),
            active: 0,
            subagent: None,
            before_subagent: (false, View::Diff),
            diff: None,
            diff_scroll: 0,
            diff_x: 0,
            side: None,
            expanded: false,
            resizing: None,
            layers: Vec::new(),
            slash: None,
            search: None,
            sessions: crate::sample::sessions(),
            agents: crate::sample::agents(),
            skills: (String::new(), Vec::new()),
            jobs: crate::sample::jobs(),
            jobs_as_of: String::new(),
            job_open: None,
            background: crate::sample::background(),
            background_as_of: String::new(),
            mailbox: Vec::new(),
            shown_item: None,
            picks: Picks::default(),
            working_tree: None,
            menus: RapidHashMap::new(),
            more: None,
            asked: String::new(),
            profiles_of: None,
            setup: None,
            form: None,
            openings: 0,
            saving: Vec::new(),
            intents: None,
            source_closed: false,
            switching_node: false,
            connection: Connection::Sample,
            branch: None,
            folder: None,
            voice: None,
            voice_heard: String::new(),
            node: None,
            last_node: None,
            stashed: RapidHashMap::new(),
            selection: None,
            now: None,
            epoch: Instant::now(),
            clipboard: None,
            reading: None,
            queued_images: Vec::new(),
            sent: Vec::new(),
            unanswered: Vec::new(),
            accepted: Vec::new(),
            next_tab: 0,
            next_run: 0,
            quit: false,
        };
        app.push_tab(Tab::new_session());
        app.start_view_rows();
        app
    }

    pub fn connected(set: KeySet, width: u16, height: u16, intents: Sender<Intent>) -> App {
        let mut app = App {
            sessions: Vec::new(),
            agents: Vec::new(),
            jobs: Vec::new(),
            background: Vec::new(),
            sessions_sel: 0,
            intents: Some(intents),
            connection: Connection::Connecting,
            ..App::new(set, width, height)
        };
        app.start_view_rows();
        app
    }

    fn start_view_rows(&mut self) {
        self.view_sel = [View::Diff, View::Workflows, View::Agents, View::Subagent]
            .map(|view| first_selectable(&self.view_rows(view)));
    }

    /// A tab with no picked agent starts on the default one, once the agents are known.
    fn push_tab(&mut self, mut tab: Tab) -> usize {
        tab.id = self.next_tab;
        self.next_tab += 1;
        if let Some(agent) = default_agent(&self.agents).filter(|_| !tab.agent_picked) {
            tab.set_agent(agent);
        }
        self.tabs.push(tab);
        self.tabs.len() - 1
    }

    /// A lost source reads no more intents, so an action that needs one keeps its state.
    fn says_lost(&mut self) -> bool {
        let Connection::Lost(why) = &self.connection else {
            return false;
        };
        self.notice = Some(why.clone());
        true
    }

    fn emit(&mut self, intent: Intent) {
        let Some(intents) = &self.intents else {
            for update in answer(&intent) {
                self.apply(update);
            }
            return;
        };
        if let Err(unsent) = intents.send(intent) {
            self.source_closed = true;
            self.switching_node = false;
            self.connection = Connection::Lost(SOURCE_GONE.to_string());
            if let Some(update) = unsent.0.unsent_submission() {
                self.apply(update);
            }
        }
    }

    pub fn apply(&mut self, update: Update) {
        let had_panel = self.panel_shown();
        self.apply_update(update);
        self.follow_panel(had_panel);
    }

    fn apply_update(&mut self, update: Update) {
        match update {
            Update::DraftReturned { tab, draft, images } => {
                self.start_failed(tab, NOT_SENT.into());
                self.stop_working(tab);
                if let Some(tab) = self.tabs.iter_mut().find(|shown| shown.id == tab) {
                    let input = tab.draft();
                    if !input.is_empty() {
                        while input.step(true) {}
                        input.edit(Action::End);
                        input.edit(Action::NewLine);
                    }
                    let numbers = input.paste_sent(&draft);
                    input.fill(&numbers, images);
                } else {
                    self.notice = Some(format!("Submission was not sent: {draft}"));
                }
            }
            Update::Opened { session, lines } => {
                let file = self.selected_file();
                self.opened(&session, lines);
                if let Some(tab) = self.showing(&session) {
                    tab.mark_waiting();
                }
                self.keep_file_selected(file);
            }
            Update::Running { session, rows } => {
                if let Some(tab) = self.showing(&session) {
                    tab.set_running(rows);
                }
            }
            Update::Queue { session, entries } => self.queued(&session, entries),
            Update::QueueChangeFailed {
                tab,
                change,
                message,
            } => self.queue_change_failed(tab, change, message),
            Update::Started { tab, session } => self.started(tab, session),
            Update::Ended {
                session,
                request,
                ending,
            } => self.ended(&session, &request, ending),
            Update::StartFailed {
                tab,
                message,
                request,
            } => {
                self.start_failed(tab, message);
                if let Some(request) = request {
                    self.replied(&request, false);
                }
                self.stop_working(tab);
            }
            Update::OpenFailed { session, message } => {
                if let Some(tab) = self.showing(&session) {
                    tab.opening = None;
                }
                self.notice = Some(message);
            }
            Update::Item { session, line } => {
                let file = self.selected_file();
                if let Some(tab) = self.showing(&session) {
                    tab.put(line);
                    tab.mark_waiting();
                }
                self.settle();
                self.keep_file_selected(file);
            }
            Update::Delta {
                session,
                item,
                text,
                tone,
            } => self.delta(&session, item, &text, tone),
            Update::Turn { session, turn } => {
                let answered = self.replied(&turn, true);
                let own = sent::follows_turn(answered, self.started_accepted(&turn));
                if let Some(tab) = self.showing(&session) {
                    if own {
                        tab.own_turn = Some(turn.clone());
                    }
                    tab.turn = Some(turn);
                    tab.following |= own;
                }
            }
            Update::Accepted { session, request } => {
                if self.replied(&request, true) {
                    self.accepted.push(request);
                }
                if let Some(id) = self.showing(&session).map(|tab| tab.id) {
                    self.stop_working(id);
                }
            }
            Update::TurnEnded { session, turn } => {
                let ended = self
                    .showing(&session)
                    .filter(|tab| tab.turn.as_ref() == Some(&turn));
                if let Some(tab) = ended {
                    tab.turn = None;
                    let id = tab.id;
                    self.stop_working(id);
                }
                // Any turn can change the folder. A hidden pane reads it as it is shown again.
                if self.right_pane_shown() {
                    self.read_tree();
                }
            }
            Update::Context { session, context } => {
                if let Some(tab) = self.showing(&session) {
                    tab.context = Some(context);
                }
            }
            Update::SessionState { session, state } => {
                if let Some(listed) = self.sessions.iter_mut().find(|listed| listed.id == session) {
                    listed.state = state;
                }
            }
            Update::Sessions(sessions) => self.set_sessions(sessions),
            Update::Agents(agents) => self.set_agents(agents),
            Update::Skills { agent, skills } => self.skills = (agent, skills),
            Update::Connection(connection) => {
                // A shell that opens with no agent to message lands on what connects one.
                let opens_setup = self.connection == Connection::Connecting
                    && matches!(connection, Connection::NoAgent(_))
                    && self.layers.is_empty();
                self.connection = connection;
                self.setup_says_lost();
                self.form_says_lost();
                if opens_setup {
                    self.push_layer(LayerKind::Setup);
                }
            }
            Update::Branch(branch) => self.branch = Some(branch),
            Update::Voice(voice) => {
                if voice.is_none() {
                    self.voice_heard.clear();
                }
                self.voice = voice;
            }
            Update::VoiceHeard(heard) => self.voice_heard = heard,
            Update::Node(node) => self.switch_to(node),
            Update::Notice(notice) => self.notice = Some(notice),
            Update::ImageRead { tab, image } => self.image_read(tab, image),
            Update::SentImages {
                tab,
                request,
                images,
            } => self.sent_images(tab, &request, images),
            Update::Prompts { session, prompts } => {
                if let Some(tab) = self.showing(&session) {
                    tab.prompts = prompts;
                    tab.mark_waiting();
                }
            }
            Update::ApprovalDiff { item, diff } => self.approval_diff(&item, diff),
            Update::Mailbox(entries) => self.set_mailbox(entries),
            Update::Jobs { jobs, as_of } => self.set_jobs(jobs, as_of),
            Update::Background { calls, as_of } => self.set_background(calls, as_of),
            Update::Begin { agent, prompt } => self.begin(agent, prompt),
            Update::Continue { session, agent } => self.continue_session(session, agent),
            Update::WorkingTree(tree) => self.set_working_tree(tree),
            Update::Menu { menu, rows } => self.set_menu(menu, rows),
            Update::Ask { title, rows } => self.ask(title, rows),
            Update::ShellOutput { id, bytes } => self.shell_output(id, &bytes),
            Update::ShellEnded {
                id,
                cwd,
                end,
                duration_ms,
            } => self.shell_ended(id, cwd, end, duration_ms),
            update @ (Update::Setup(_)
            | Update::SignInUrl { .. }
            | Update::SignedIn(_)
            | Update::Models { .. }
            | Update::Recommended { .. }
            | Update::Saved(_)) => self.apply_setup(update),
            update @ (Update::Form { .. } | Update::FormSaved { .. } | Update::FormNote { .. }) => {
                self.apply_form(update)
            }
        }
    }

    fn delta(&mut self, session: &str, item: String, text: &str, tone: Tone) {
        let Some(tab) = self.showing(session) else {
            return;
        };
        match tab.item_line(&item) {
            Some(line) => tab.lines[line].text.push_str(text),
            None => tab.put(ChatLine {
                text: text.to_string(),
                tone,
                item: Some(item),
                change: None,
                under: None,
                tool: None,
                request: None,
            }),
        }
    }

    fn set_sessions(&mut self, sessions: Vec<Session>) {
        for tab in &mut self.tabs {
            let listed = sessions
                .iter()
                .find(|listed| tab.session.as_ref() == Some(&listed.id));
            if let Some(listed) = listed {
                tab.name = listed.tab.clone();
            }
        }
        let selected = match self
            .session_rows()
            .get(self.sessions_sel)
            .map(|row| row.action)
        {
            Some(RowAction::OpenSession(index)) => Some(self.sessions[index].id.clone()),
            _ => None,
        };
        self.sessions = sessions;
        let rows = self.session_rows();
        let kept = rows.iter().position(|row| match row.action {
            RowAction::OpenSession(index) => selected.as_ref() == Some(&self.sessions[index].id),
            _ => false,
        });
        self.sessions_sel = kept.unwrap_or_else(|| work::in_range(&rows, self.sessions_sel));
    }

    /// A first tab with no session and no picked agent is still the starter tab, even with a
    /// draft typed while connecting.
    fn set_agents(&mut self, agents: Vec<Agent>) {
        let first = &mut self.tabs[0];
        let default = default_agent(&agents);
        if let (Some(agent), None, false) = (default, &first.session, first.agent_picked) {
            first.set_agent(agent);
        }
        self.agents = agents;
    }

    /// A starter tab the user has already sent from, opened a session in or picked an agent
    /// for keeps what they did. An agent that is not listed, or cannot run, leaves it on the
    /// default agent, saying why.
    fn begin(&mut self, agent: Option<String>, prompt: Option<String>) {
        let first = &self.tabs[0];
        if first.session.is_some() || first.starting || first.agent_picked {
            return;
        }
        if let Some(id) = agent {
            let known = self.agents.iter().find(|known| known.id == id);
            match known.filter(|known| known.ready == Readiness::Ready) {
                Some(known) => {
                    let first = &mut self.tabs[0];
                    first.set_agent(known);
                    first.agent_picked = true;
                }
                None => {
                    let why = known.and_then(cannot_run);
                    let why =
                        why.unwrap_or_else(|| format!("agent {id} is not open in this shell"));
                    let default = &self.tabs[0].agent;
                    self.notice = Some(format!("{why}; using {default}"));
                }
            }
        }
        if let Some(text) = prompt {
            let first = &mut self.tabs[0];
            first.starting = true;
            first.following = true;
            first.since = Some(Instant::now());
            let intent = self.compose(0, text, Vec::new(), false);
            self.emit(intent);
        }
    }

    pub(crate) fn switch_source(&mut self, node: NodeRef, intents: Sender<Intent>) {
        self.intents = Some(intents);
        self.switch_to(node);
    }

    /// The first node told is kept. Another starts a fresh App: the old node's tabs and sends are
    /// stashed under its DID, and the new node's stash comes back with its sessions opened again
    /// (TLA `ShellOptimisticLine`, RED `DropOnSwitch`).
    fn switch_to(&mut self, node: NodeRef) {
        self.switching_node = false;
        let (Some(old), Some(intents)) = (self.node.clone(), self.intents.clone()) else {
            self.node = Some(node);
            return;
        };
        if old.did == node.did {
            return;
        }
        let mut next = App::connected(self.keymap.set(), self.size.0, self.size.1, intents);
        next.theme = self.theme;
        next.motion = self.motion;
        next.side = self.side;
        next.stashed = std::mem::take(&mut self.stashed);
        let left = (
            std::mem::take(&mut self.tabs),
            self.active,
            std::mem::take(&mut self.sent),
        );
        next.stashed.insert(old.did.clone(), left);
        next.next_tab = self.next_tab;
        next.next_run = self.next_run;
        next.tabs.clear();
        match next.stashed.remove(&node.did) {
            Some((tabs, active, sent)) => {
                next.tabs = tabs;
                next.sent = sent;
                for tab in &mut next.tabs {
                    tab.turn = None;
                    tab.following = false;
                    tab.since = None;
                    tab.opening = None;
                    tab.starting = false;
                }
                let opens: Vec<_> = next
                    .tabs
                    .iter()
                    .filter_map(|tab| {
                        let session = tab.session.clone()?;
                        let agent = tab.agent_id.clone();
                        Some(Intent::Open { session, agent })
                    })
                    .collect();
                opens.into_iter().for_each(|open| next.emit(open));
                let watches: Vec<_> = next
                    .tabs
                    .iter()
                    .filter_map(|tab| {
                        let session = tab.session.clone()?;
                        let own = tab.lines.iter().filter_map(transcript::own_request);
                        let requests: Vec<_> = own.map(str::to_owned).collect();
                        (!requests.is_empty()).then_some(Intent::Watch { session, requests })
                    })
                    .collect();
                watches.into_iter().for_each(|watch| next.emit(watch));
                next.activate_tab(active);
            }
            None => {
                next.push_tab(Tab::new_session());
            }
        }
        next.last_node = Some(old);
        next.node = Some(node);
        *self = next;
    }

    /// Binds the starter tab to `session` as `begin` gives it an agent, so it needs no list; the
    /// first list that holds the session names the tab.
    fn continue_session(&mut self, session: String, agent: Option<String>) {
        let first = &self.tabs[0];
        if first.session.is_some() || first.starting || first.agent_picked {
            return;
        }
        let agent = agent.unwrap_or_else(|| first.agent_id.clone());
        let name = self.agent_name(&agent);
        let first = &mut self.tabs[0];
        first.session = Some(session.clone());
        first.welcome = false;
        first.agent = name;
        first.agent_id = agent.clone();
        first.opening = Some(Instant::now());
        self.emit(Intent::Open { session, agent });
    }

    /// The tab, or the subagent the sidebar shows, whose session is `session`.
    fn showing(&mut self, session: &str) -> Option<&mut Tab> {
        let mut shown = self.tabs.iter_mut().chain(self.subagent.as_mut());
        shown.find(|tab| tab.session.as_deref() == Some(session))
    }

    fn opened(&mut self, session: &str, lines: Vec<ChatLine>) {
        let Some(tab) = self.showing(session) else {
            return;
        };
        tab.reopen(lines);
        tab.opening = None;
        // The source tells the prompts again after each open.
        tab.prompts.clear();
        self.settle();
        // Opening left an empty tab in input mode; a user who has acted since keeps their mode.
        let active = &self.tabs[self.active];
        let untouched = active.session.as_deref() == Some(session)
            && self.mode == Mode::Input
            && active.input.is_empty()
            && active.shell.is_none()
            && self.search.is_none()
            && self.slash.is_none()
            && self.layers.is_empty();
        if untouched {
            self.mode = Mode::Normal;
        }
    }

    fn start_failed(&mut self, tab: u64, message: String) {
        if let Some(tab) = self.tabs.iter_mut().find(|shown| shown.id == tab) {
            tab.starting = false;
            self.notice = Some(message);
        }
    }

    /// A tab binds one session; a late `Started` never rebinds it.
    fn started(&mut self, tab: u64, session: String) {
        let waiting = |shown: &&mut Tab| shown.id == tab && shown.session.is_none();
        if let Some(tab) = self.tabs.iter_mut().find(waiting) {
            tab.session = Some(session);
            tab.starting = false;
        }
    }

    pub fn session_rows(&self) -> Vec<SidebarRow> {
        let open = self.tabs[self.active].session.as_deref();
        let waiting: Vec<&str> = (self.mailbox.iter())
            .filter(|entry| entry.needs_you())
            .filter_map(|entry| entry.opens.as_ref().map(|opens| opens.root.as_str()))
            .collect();
        session_rows(&self.sessions, open, &waiting)
    }

    /// The names of the sessions the sessions list marks `!`, in its order.
    pub(crate) fn needing_you(&self) -> Vec<String> {
        let open = self.tabs[self.active].session.as_deref();
        let marked = self
            .session_rows()
            .into_iter()
            .filter_map(|row| match row.action {
                RowAction::OpenSession(index) => self.sessions.get(index),
                _ => None,
            });
        let waiting = marked.filter(|session| {
            let id = session.id.as_str();
            open != Some(id)
                && (self.mailbox.iter()).any(|entry| {
                    entry.needs_you() && entry.opens.as_ref().is_some_and(|opens| opens.root == id)
                })
        });
        waiting.map(|session| session.name.clone()).collect()
    }

    pub fn wanted(&self) -> Wanted {
        Wanted {
            sessions: self.sessions_wanted
                && !(self.sessions.is_empty() && self.mailbox.is_empty()),
            sidebar: self.tabs[self.active].sidebar,
            side: self.side,
        }
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// The session the center pane's tab shows, if it has one yet. None on a remote node:
    /// `gents --continue` opens on this computer and cannot reopen it.
    pub fn shown_session(&self) -> Option<&str> {
        if self.node.as_ref().is_some_and(|node| !node.local) {
            return None;
        }
        self.tabs[self.active].session.as_deref()
    }

    pub fn ctx(&self) -> KeyCtx {
        match self.layers.last().map(|top| top.kind) {
            Some(LayerKind::Jump | LayerKind::Picker | LayerKind::Setup | LayerKind::Form) => {
                KeyCtx::Filter
            }
            Some(_) => KeyCtx::Menu,
            None if self.search.as_ref().is_some_and(|search| !search.committed) => {
                KeyCtx::SearchLine
            }
            None if self.panel_has_keys() => KeyCtx::Panel,
            None if self.in_running() && self.keymap.set() == KeySet::Vim => KeyCtx::Menu,
            None if self.keymap.set() == KeySet::Vim && self.mode == Mode::Normal => KeyCtx::Normal,
            None => KeyCtx::Input,
        }
    }

    pub fn handle(&mut self, event: Event) {
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                self.selection = None;
                self.handle_key(key);
            }
            Event::Paste(text) => self.paste(&text),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            Event::Resize(width, height) => {
                self.size = (width, height);
                if self.panes().is_some() {
                    let before = self.layers.len();
                    self.layers.retain(|layer| match layer.kind {
                        LayerKind::Sessions => !sessions_can_dock(width),
                        LayerKind::Sidebar => !sidebar_can_dock(width) || self.expanded,
                        _ => true,
                    });
                    // A held chord was meant for that layer; its next key must not reach the tab.
                    if self.layers.len() < before {
                        self.keymap.cancel_pending();
                    }
                }
                self.recheck_focus();
            }
            _ => {}
        }
    }

    pub fn in_running(&self) -> bool {
        self.tabs[self.active].running_sel.is_some()
    }

    pub(crate) fn can_enter_running(&self) -> bool {
        let tab = &self.tabs[self.active];
        self.ctx() == KeyCtx::Input
            && self.focus == Pane::Agent
            && self.slash.is_none()
            && tab.input.is_empty()
            && tab.strip_len() > 0
    }

    /// In vim normal mode the rows sit below the conversation: `j` at its end comes down into
    /// them, and `k` on the top row goes back up.
    pub(crate) fn can_fall_into_running(&self) -> bool {
        let tab = &self.tabs[self.active];
        self.ctx() == KeyCtx::Normal
            && self.focus == Pane::Agent
            && tab.scroll == 0
            && tab.strip_len() > 0
    }

    /// Past the last row is the message box, reached only by someone who came from it. Above the
    /// top row is the conversation, which only vim can move to.
    fn step_running(&mut self, forward: bool) {
        let vim = self.keymap.set() == KeySet::Vim;
        let typing = !vim || self.mode == Mode::Input;
        let tab = &mut self.tabs[self.active];
        let (Some(row), max) = (tab.running_sel, tab.strip_len().saturating_sub(1)) else {
            return;
        };
        if forward && row == max && typing {
            tab.running_sel = None;
        } else if !forward && row == 0 && vim {
            tab.running_sel = None;
            self.mode = Mode::Normal;
        } else {
            tab.running_sel = Some(stepped(row, forward, max));
        }
    }

    /// From the message box to the last running row, then up the rows; past the top row is the
    /// shown panel, else the box again. A layer keeps the keys.
    fn move_up(&mut self) {
        if !self.layers.is_empty() {
            return;
        }
        let tab = &self.tabs[self.active];
        let to = match tab.running_sel {
            Some(row) if row > 0 => Some(row - 1),
            Some(_) if self.panel_shown() => return self.focus_pane(Pane::Panel),
            Some(_) => None,
            None if self.ctx() == KeyCtx::Input => tab.strip_len().checked_sub(1),
            None => None,
        };
        self.tabs[self.active].running_sel = to;
    }

    /// The right pane shows subagent `session` as `name`. A subagent opens on its parent tab's
    /// connection, which serves the whole session tree.
    fn open_subagent(&mut self, session: String, name: String) {
        if self.says_lost() {
            return;
        }
        let tab = &self.tabs[self.active];
        if self.subagent.is_none() {
            self.before_subagent = (tab.sidebar, self.view);
        }
        let shown = Tab {
            id: tab.id,
            session: Some(session.clone()),
            agent: name,
            agent_id: tab.agent_id.clone(),
            ..Tab::new_session()
        };
        let agent = shown.agent_id.clone();
        self.subagent = Some(shown);
        self.show_beside(View::Subagent);
        self.emit(Intent::Open { session, agent });
    }

    /// The sidebar shows what a running row opens, and takes the keys where it docks.
    fn show_beside(&mut self, view: View) {
        self.tabs[self.active].running_sel = None;
        self.run_effect(Effect::ShowSidebar(view));
        if sidebar_can_dock(self.size.0) {
            self.focus_pane(Pane::Sidebar);
        }
    }

    /// Focus stays put, so reading the diff does not cost the place in the conversation. `file`
    /// indexes the session's files, so the session scope shows it.
    pub fn show_file(&mut self, file: usize) {
        self.run_effect(Effect::ShowDiff(Scope::Session));
        self.diff = Some(file);
        self.diff_scroll = 0;
        self.diff_x = 0;
        let rows = self.view_rows(View::Diff);
        if let Some(row) = rows
            .iter()
            .position(|row| row.action == RowAction::OpenDiff(file))
        {
            self.view_sel[View::Diff as usize] = row;
        }
    }

    /// Above the running rows, and the shown panel with a blank row each side of it.
    pub fn conversation_rect(&self, pane: Rect) -> Rect {
        let rows = self.tabs[self.active].strip_len() as u16;
        let above = self.panel_area(pane).filter(|_| !self.panel_takes_box());
        let panel = above.map_or(0, |(_, area)| area.height + 2);
        let pane = self.above_message(pane);
        conversation_area(Rect {
            height: pane.height.saturating_sub(rows + panel),
            ..pane
        })
    }

    /// The shown panel, and where it sits: across the column, a blank row above the running rows
    /// and the message box, as tall as it needs below the header and its blank row. Where that is
    /// too short it covers the running rows, as it asks for an answer and they wait. In the message
    /// box's place, it sits above the blank row over the status row.
    pub(crate) fn panel_area(&self, pane: Rect) -> Option<(Panel, Rect)> {
        let panel = self.shown_panel()?;
        let (highest, height) = (pane.y + 2, panel::height(&panel, pane.width));
        if self.panel_takes_box() {
            let bottom = pane.bottom() - 1;
            let top = bottom.saturating_sub(height).max(highest);
            return Some((panel, Rect::new(pane.x, top, pane.width, bottom - top)));
        }
        let above = self.above_message(pane);
        let rows = self.tabs[self.active].strip_len() as u16;
        let lowest = running_area(above, 0).y.saturating_sub(1);
        let bottom = running_area(above, rows).y.saturating_sub(1);
        let bottom = bottom.max(highest.saturating_add(height).min(lowest));
        let top = bottom.saturating_sub(height).max(highest).min(bottom);
        Some((panel, Rect::new(pane.x, top, pane.width, bottom - top)))
    }

    /// The message box's rows: `box_caption`'s, then one a line, up to six, leaving the
    /// conversation a row, and the open slash list one of its own.
    pub fn message_rows(&self, pane: Rect) -> u16 {
        let tab = &self.tabs[self.active];
        let room = conversation_area(pane)
            .height
            .saturating_sub(tab.strip_len() as u16);
        let caption = u16::from(self.box_caption());
        let wrapped = tab.input.wrap(text_room(pane.width));
        let lines = wrapped.rows.len().min(LINES_SHOWN) as u16 + caption;
        let mut rows = lines.min(room.max(1 + caption));
        let pad = self.box_pad();
        while self.slash.is_some()
            && rows > 1
            && slash_rows(slash_area(pane, rows, pad)).height == 0
        {
            rows -= 1;
        }
        rows
    }

    /// Whether the box's first row says which item its text answers, as `answering` words it.
    pub(crate) fn box_caption(&self) -> bool {
        let tab = &self.tabs[self.active];
        tab.answering.is_some() && !tab.input.is_empty() || tab.editing.is_some()
    }

    /// The pane less the rows the message box grew by, as the rows above the box see it. A box
    /// without padding rows, or a panel in its place, keeps a blank row above it.
    pub fn above_message(&self, pane: Rect) -> Rect {
        let in_box = self.panel_takes_box().then(|| self.panel_area(pane));
        let (rows, pad) = match in_box.flatten() {
            Some((_, area)) => (area.height, 0),
            None => (self.message_rows(pane), self.box_pad()),
        };
        Rect {
            height: (pane.height + 2).saturating_sub(rows + pad),
            ..pane
        }
    }

    /// The message box's padding rows, which a short window drops.
    pub(crate) fn box_pad(&self) -> u16 {
        match self.size.1 < SHORT_H {
            true => 0,
            false => PAD_Y,
        }
    }

    /// Whether the focused panel takes the message box's place, as it does in a short window until
    /// it is answered.
    pub(crate) fn panel_takes_box(&self) -> bool {
        self.size.1 < SHORT_H && self.focus == Pane::Panel && self.panel_has_keys()
    }

    fn handle_key(&mut self, key: KeyEvent) {
        // Esc and the next key in one read reach crossterm as alt-<key>
        // (crossterm-0.29.0/src/event/sys/unix/parse.rs:34-42). In a line, `esc b`, `esc f` and
        // `esc backspace` are also what terminals send for option-left, option-right and
        // option-backspace, so they edit it, as alt-left and alt-right do; alt-enter is a line break.
        // Alt-up arrives as its own sequence (`ESC[1;3A`), never as esc then up.
        let ctx = self.ctx();
        let whole = key.modifiers == KeyModifiers::ALT
            && match key.code {
                KeyCode::Char('b' | 'f') | KeyCode::Left | KeyCode::Right | KeyCode::Backspace => {
                    in_line(ctx)
                }
                KeyCode::Enter => ctx == KeyCtx::Input,
                KeyCode::Up => true,
                _ => false,
            };
        if self.keymap.set() == KeySet::Vim && key.modifiers.contains(KeyModifiers::ALT) && !whole {
            self.press(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            self.press(KeyEvent::new(key.code, key.modifiers - KeyModifiers::ALT));
        } else {
            self.press(key);
        }
    }

    /// A filter or search takes it as one line. Otherwise it goes into the message box, which
    /// a paste in normal mode or on the running rows enters, as typing would after `i`.
    fn paste(&mut self, text: &str) {
        self.notice = None;
        match self.ctx() {
            KeyCtx::Filter
                if matches!(
                    self.layers.last().map(|top| top.kind),
                    Some(LayerKind::Setup | LayerKind::Form)
                ) =>
            {
                if let Some(field) = self.focused_field() {
                    field.paste(text);
                }
            }
            KeyCtx::Filter => {
                if let Some(top) = self.layers.last_mut() {
                    top.filter.paste_inline(text);
                    top.selected = 0;
                }
            }
            KeyCtx::SearchLine => {
                if let Some(search) = &mut self.search {
                    search.query.paste_inline(text);
                    search.current = 0;
                    self.go_to_match();
                }
            }
            KeyCtx::Menu if !self.layers.is_empty() => {}
            KeyCtx::Menu | KeyCtx::Normal | KeyCtx::Input | KeyCtx::Panel => {
                if self.ctx() != KeyCtx::Input || self.item_takes_text() {
                    self.act(Action::EnterInput);
                }
                self.focus = Pane::Agent;
                let path = image_path(text);
                if text.is_empty() || path.is_some() {
                    return self.read_image(text, path);
                }
                let tab = &mut self.tabs[self.active];
                tab.input.paste_message(text);
                let starts_with_slash = tab.shell.is_none() && tab.input.text().starts_with('/');
                let agent = tab.agent_id.clone();
                if !starts_with_slash {
                    self.slash = None;
                } else if self.slash.is_none() {
                    self.open_slash(agent);
                } else {
                    self.slash = Some(0);
                }
            }
        }
    }

    /// An empty paste, which terminals send for a clipboard holding only an image, reads the
    /// clipboard's image; a pasted or typed image path reads that file. One read is out at a
    /// time, and paths wait their turn.
    fn read_image(&mut self, pasted: &str, path: Option<String>) {
        self.notice = Some(READING_IMAGE.to_string());
        let request = PendingImage {
            tab: self.tabs[self.active].id,
            pasted: pasted.to_string(),
            path,
        };
        if self.reading.is_none() {
            return self.start_image_read(request);
        }
        if request.path.is_some() {
            self.queued_images.push(request);
        } else {
            let tab = &mut self.tabs[self.active];
            tab.input.paste_message(&request.pasted);
        }
    }

    fn start_image_read(&mut self, request: PendingImage) {
        let (tab, path) = (request.tab, request.path.clone());
        self.notice = Some(READING_IMAGE.to_string());
        self.reading = Some(request);
        self.emit(Intent::ReadImage { tab, path });
    }

    /// A failed read types in the paste that asked for it, so no text is lost. Only the read
    /// out is answered: one a node switch left behind is not.
    fn image_read(&mut self, id: u64, image: Result<Image, String>) {
        let Some(read) = self.reading.take_if(|read| read.tab == id) else {
            return;
        };
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) {
            match image {
                Ok(image) => {
                    tab.input.attach(image);
                    self.notice = None;
                }
                Err(why) => {
                    tab.input.paste_message(&read.pasted);
                    self.notice = Some(why);
                }
            }
        }
        if !self.queued_images.is_empty() {
            let next = self.queued_images.remove(0);
            self.start_image_read(next);
        }
    }

    fn focused_field(&mut self) -> Option<&mut Field> {
        match self.layers.last()?.kind {
            LayerKind::Setup => self.setup.as_mut()?.field_mut(),
            LayerKind::Form => self.form.as_mut()?.field_mut(),
            _ => None,
        }
    }

    /// A ctrl-c quits only while the previous one's hint still shows, so any key or paste
    /// between them starts over.
    fn press(&mut self, key: KeyEvent) {
        let armed = self
            .notice
            .take()
            .is_some_and(|notice| notice == CTRL_C_AGAIN);
        let action = self.keymap.map(self.ctx(), key);
        if armed && action == Action::Interrupt {
            self.quit = true;
        } else if self.layers.is_empty() {
            self.act(action);
        } else {
            self.act_on_layer(action);
        }
        self.release_emptied_boxes();
    }

    /// Regular has no key for the keys overlay but `?` before anything is typed, as chat apps do.
    fn question_opens_keys(&self) -> bool {
        self.keymap.set() == KeySet::Regular
            && self.ctx() == KeyCtx::Input
            && self.tabs[self.active].input.is_empty()
            && !self.in_shell()
    }

    fn act(&mut self, action: Action) {
        if let Some(own) = self.panel_keys(action) {
            return self.act(own);
        }
        if !matches!(action, Action::None | Action::Choose(_) | Action::Submit) {
            self.clear_question_number();
        }
        match action {
            Action::Sideways(right) if self.sidebar_has_keys() => {
                self.shift_diff(side::Shift::Step(right));
            }
            Action::SidewaysEdge(end) if self.sidebar_has_keys() => {
                self.shift_diff(side::Shift::Edge(end));
            }
            Action::Expand if self.sidebar_has_keys() => self.toggle_expand(),
            Action::Widen(wider) => self.widen(wider),
            Action::ResetWidth => self.reset_width(),
            Action::Insert('?') if self.question_opens_keys() => self.push_layer(LayerKind::Keys),
            Action::Insert(c @ ('[' | ']')) if self.item_has_keys() && self.mailbox.len() > 1 => {
                self.step_item(c == ']');
            }
            Action::Insert('o') | Action::OpenSession if self.listed_entry().is_some() => {
                self.open_item_session();
            }
            Action::Insert('o') if self.ctx() == KeyCtx::Panel && self.item_opens() => {
                self.open_item_session();
            }
            Action::Insert('d') if self.ctx() == KeyCtx::Panel && self.d_reads_diff() => {
                self.toggle_approval_diff();
            }
            Action::SecondAct if self.d_reads_diff() => self.toggle_approval_diff(),
            Action::Insert('d') if self.ctx() == KeyCtx::Panel && self.d_dismisses() => {
                self.dismiss();
            }
            Action::Insert(_) if self.item_takes_text() => {
                self.start_answer();
                self.edit(action);
            }
            Action::Insert('!') if self.enters_shell() => self.enter_shell(),
            Action::Backspace if self.leaves_shell() => self.leave_shell(),
            Action::Insert(_)
            | Action::Backspace
            | Action::Delete
            | Action::DeleteWord
            | Action::DeleteToStart
            | Action::CursorLeft
            | Action::CursorRight
            | Action::WordLeft
            | Action::WordRight
            | Action::Home
            | Action::End
            | Action::NewLine => self.edit(action),
            Action::Submit if self.ctx() == KeyCtx::SearchLine => self.submit_search(),
            Action::Submit if self.in_running() => self.activate_running(),
            Action::Submit if self.saves_edit() => self.save_edit(),
            Action::Submit if self.runs_shell() => self.run_shell(),
            Action::Next if self.in_running() => self.step_running(true),
            Action::Prev if self.in_running() => self.step_running(false),
            Action::Next if self.can_step_line(true) => {
                let room = self.box_room();
                self.tabs[self.active].input.step_row(true, room);
            }
            Action::Prev if self.can_step_line(false) => {
                let room = self.box_room();
                self.tabs[self.active].input.step_row(false, room);
            }
            Action::Prev | Action::Next if self.walks() => self.walk(action == Action::Prev),
            Action::Next if self.can_fall_into_running() => {
                self.tabs[self.active].running_sel = Some(0);
            }
            Action::Submit if self.slash.is_some() => self.run_slash(),
            Action::Next if self.slash.is_some() => self.step_slash(true),
            Action::Prev if self.slash.is_some() => self.step_slash(false),
            Action::Complete if self.slash.is_none() && self.switches_agent() => self.next_agent(),
            Action::Complete => self.complete_slash(),
            Action::Submit if self.focus == Pane::Panel => self.enter_panel(),
            Action::Submit if self.choices_have_keys() => self.enter_subagent(),
            Action::Submit => self.submit(),
            Action::Back => self.back(),
            Action::Interrupt => self.interrupt(),
            Action::Stop => {
                if !self.stop() {
                    self.notice = Some(NOTHING_RUNNING.to_string());
                }
            }
            Action::EnterInput if self.item_takes_text() => self.start_answer(),
            Action::EnterInput => self.enter_input(),
            Action::PasteImage => self.paste(""),
            Action::MoveFocus(dir) => self.move_focus(dir),
            Action::NextPane => self.step_pane(true),
            Action::PrevPane => self.step_pane(false),
            Action::NewSession => self.push_layer(LayerKind::Picker),
            Action::OpenKeys => self.push_layer(LayerKind::Keys),
            Action::OpenBar if self.ctx() != KeyCtx::SearchLine => {
                self.push_layer(LayerKind::Jump);
            }
            Action::Palette if self.slash.is_some() => self.step_slash(false),
            Action::Palette => self.push_layer(LayerKind::Jump),
            Action::SwitchSession => self.switch_session(),
            Action::OpenMailbox => self.focus_mailbox(),
            Action::OpenSearch => self.open_search(),
            Action::SearchNext if self.search.is_some() => self.step_match(true),
            Action::SearchPrev if self.search.is_some() => self.step_match(false),
            Action::Choose(n) if self.choices_have_keys() => self.choose_digit(n),
            Action::SecondAct
                if self.focus == Pane::Sidebar && self.shown_prompt().is_some()
                    || self.ctx() == KeyCtx::Panel && self.d_dismisses() =>
            {
                self.dismiss();
            }
            Action::OpenSession if self.item_has_keys() => self.open_item_session(),
            Action::NextSession => self.cycle_session(true),
            Action::PrevSession => self.cycle_session(false),
            Action::ClosePane => self.close_pane(),
            Action::Bracket(forward) if self.item_has_keys() => self.step_item(forward),
            Action::ToggleSessions | Action::Bracket(false) => self.toggle_sessions(),
            Action::ToggleSidebar | Action::Bracket(true) => self.toggle_sidebar(),
            Action::PageUp | Action::PageDown if self.focus == Pane::Panel => {
                self.scroll_panel(action == Action::PageUp);
            }
            Action::PageUp if self.focus == Pane::Agent => self.scroll_agent(true, By::Page),
            Action::PageDown if self.focus == Pane::Agent => self.scroll_agent(false, By::Page),
            Action::PageUp if self.focus == Pane::Sidebar => self.scroll_subagent(true, By::Page),
            Action::PageDown if self.focus == Pane::Sidebar => {
                self.scroll_subagent(false, By::Page);
            }
            Action::Top => self.jump_to_edge(true),
            Action::Bottom => self.jump_to_edge(false),
            Action::ToggleNewest => self.tabs[self.active].toggle_newest(),
            Action::Next => self.step(true),
            Action::Prev => self.step(false),
            Action::Quit => self.quit = true,
            _ => {}
        }
    }

    /// Up and Down move between the message box's rows as drawn; from its first or last they do
    /// what they do from a box of one.
    fn can_step_line(&self, down: bool) -> bool {
        let wrapped = self.tabs[self.active].input.wrap(self.box_room());
        let edge = if down { wrapped.rows.len() - 1 } else { 0 };
        self.ctx() == KeyCtx::Input && self.focus == Pane::Agent && wrapped.cursor.0 != edge
    }

    /// The columns the message box's text wraps at.
    fn box_room(&self) -> u16 {
        self.panes().map_or(0, |panes| text_room(panes.agent.width))
    }

    /// The message box takes the keys, typing.
    fn enter_input(&mut self) {
        self.search = None;
        self.tabs[self.active].running_sel = None;
        self.focus = Pane::Agent;
        self.mode = Mode::Input;
    }

    fn edit(&mut self, action: Action) {
        if self.ctx() == KeyCtx::SearchLine {
            self.edit_search(action);
            return;
        }
        if matches!(action, Action::Insert(_) | Action::NewLine) {
            self.focus = Pane::Agent;
        }
        if self.focus == Pane::Agent {
            self.tabs[self.active].running_sel = None;
            self.edit_message(action);
        }
    }

    fn edit_message(&mut self, action: Action) {
        let tab = &mut self.tabs[self.active];
        tab.input.edit(action);
        let input = &tab.input;
        if tab.shell.is_some() {
            self.slash = None;
        } else if matches!(action, Action::Insert(_)) && input.text() == "/" {
            let agent = tab.agent_id.clone();
            self.open_slash(agent);
        } else if !input.text().starts_with('/') {
            self.slash = None;
        } else if matches!(
            action,
            Action::Insert(_)
                | Action::Backspace
                | Action::Delete
                | Action::DeleteWord
                | Action::DeleteToStart
                | Action::NewLine
        ) {
            self.slash = self.slash.map(|_| 0);
        }
        if matches!(action, Action::Insert(c) if c.is_whitespace()) {
            let before = self.tabs[self.active].input.before_cursor();
            if let Some((pasted, path)) = typed_image_suffix(before) {
                self.tabs[self.active]
                    .input
                    .take_before_cursor(pasted.len());
                if !self.tabs[self.active].input.text().starts_with('/') {
                    self.slash = None;
                }
                self.read_image(&pasted, Some(path));
            }
        }
    }

    fn open_slash(&mut self, agent: String) {
        self.slash = Some(0);
        if !matches!(self.connection, Connection::Lost(_)) {
            self.emit(Intent::ReadSkills { agent });
        }
    }

    /// The commands, then the tab agent's skills, that match the box's first word, with an exact
    /// name or full id first. A skill goes by its short name unless a command or another skill
    /// has it; then it goes by its full id, which it alone matches by prefix, so the shared name
    /// never picks one.
    pub fn slash_matches(&self) -> Vec<SlashRow> {
        let tab = &self.tabs[self.active];
        let text = tab.input.text();
        let (query, _) = slash_words(&text);
        let commands = COMMANDS.iter().filter_map(|command| {
            Some(SlashRow {
                name: command.slash?.to_string(),
                about: command.about.to_string(),
                run: SlashRun::Effect(command.effect),
            })
        });
        let commands = commands.filter(|row| subsequence(query, &row.name));
        let (agent, skills) = &self.skills;
        let offered = skills.iter().filter(|_| *agent == tab.agent_id);
        let names = COMMANDS.iter().filter_map(|command| command.slash);
        let names = names.chain(offered.clone().map(|skill| skill.name.as_str()));
        let taken = |name: &str| {
            let same = |other: &&str| other.eq_ignore_ascii_case(name);
            names.clone().filter(same).count() > 1
        };
        let lowered = query.to_lowercase();
        let skills = offered.filter_map(|skill| {
            let shared = taken(&skill.name);
            let by_id = skill.id.to_lowercase().starts_with(&lowered);
            let by_name = !shared && subsequence(query, &skill.name);
            (by_id || by_name).then(|| SlashRow {
                name: if shared { &skill.id } else { &skill.name }.clone(),
                about: skill.about.clone(),
                run: SlashRun::Skill(skill.id.clone()),
            })
        });
        let mut rows: Vec<_> = commands.chain(skills).collect();
        rows.sort_by_key(|row| match &row.run {
            SlashRun::Skill(id) => rank(query, &row.name, &[id.as_str()]),
            SlashRun::Effect(_) => rank(query, &row.name, &[]),
        });
        rows
    }

    fn selected_slash(&self) -> Option<SlashRow> {
        self.slash_matches().into_iter().nth(self.slash?)
    }

    /// A command ignores the text after its name.
    fn run_slash(&mut self) {
        let text = self.tabs[self.active].input.text();
        let Some(row) = self.selected_slash() else {
            self.notice = Some(format!("unknown command: {text}"));
            return;
        };
        let sent = self.tabs[self.active].input.sent();
        let argument = slash_words(&sent).1.to_string();
        match row.run {
            SlashRun::Skill(skill) => self.send_as(Sending::Skill(skill), argument),
            SlashRun::Effect(Effect::Goal) if !argument.is_empty() => {
                self.send_as(Sending::Goal, argument)
            }
            SlashRun::Effect(Effect::Steer) if !argument.is_empty() => {
                self.send_as(Sending::Steer, argument)
            }
            SlashRun::Effect(effect) => {
                self.tabs[self.active].input.clear();
                self.slash = None;
                self.run_effect(effect);
            }
        }
    }

    fn step_slash(&mut self, forward: bool) {
        let max = self.slash_matches().len().saturating_sub(1);
        self.slash = self.slash.map(|selected| stepped(selected, forward, max));
    }

    /// The tab still shows the welcome and no session, so its agent can be picked.
    fn on_welcome(&self) -> bool {
        let tab = &self.tabs[self.active];
        tab.welcome && tab.session.is_none()
    }

    /// Tab on the welcome's empty box.
    pub(crate) fn switches_agent(&self) -> bool {
        let input = self.focus == Pane::Agent && self.ctx() == KeyCtx::Input;
        input && self.on_welcome() && self.tabs[self.active].input.is_empty() && !self.in_shell()
    }

    /// The tab's agent becomes the next one that can run.
    fn next_agent(&mut self) {
        let tab = &self.tabs[self.active];
        let at = self
            .agents
            .iter()
            .position(|agent| agent.id == tab.agent_id);
        let after = self
            .agents
            .iter()
            .chain(&self.agents)
            .skip(at.map_or(0, |at| at + 1));
        let next = after
            .take(self.agents.len())
            .find(|agent| agent.ready == Readiness::Ready);
        if let Some(next) = next.cloned() {
            let tab = &mut self.tabs[self.active];
            tab.set_agent(&next);
            tab.agent_picked = true;
        }
    }

    fn complete_slash(&mut self) {
        if let Some(row) = self.selected_slash() {
            self.tabs[self.active].input.set(&format!("/{}", row.name));
            self.slash = Some(0);
        }
    }

    pub fn run_effect(&mut self, effect: Effect) {
        if !matches!(effect, Effect::OpenPicker | Effect::OpenKeys) {
            self.layers.clear();
        }
        match effect {
            Effect::OpenPicker => self.push_layer(LayerKind::Picker),
            Effect::OpenKeys => self.push_layer(LayerKind::Keys),
            Effect::OpenMenu(id) => self.push_layer(LayerKind::Menu(id)),
            Effect::ClearTab => {
                let tab = &self.tabs[self.active];
                if tab.starting {
                    self.notice = Some(STARTING.to_string());
                } else {
                    self.drop_runs(tab.id);
                    let tab = &self.tabs[self.active];
                    self.tabs[self.active] = Tab {
                        id: tab.id,
                        agent: tab.agent.clone(),
                        agent_id: tab.agent_id.clone(),
                        agent_picked: tab.agent_picked,
                        sidebar: tab.sidebar,
                        ..Tab::new_session()
                    };
                    if self.subagent.is_some() {
                        self.set_view(View::Diff);
                    }
                    self.shown_item = None;
                    self.activate_tab(self.active);
                }
            }
            Effect::ShowSidebar(view) => {
                self.set_view(view);
                self.open_sidebar();
            }
            Effect::ShowDiff(scope) => {
                self.set_scope(scope);
                self.open_sidebar();
            }
            // The next enter on the list sends what follows as the objective.
            Effect::Goal => {
                self.tabs[self.active].input.set("/goal ");
                self.slash = Some(0);
            }
            Effect::Steer => {
                self.tabs[self.active].input.set("/steer ");
                self.slash = Some(0);
            }
            Effect::RetrySend => self.retry_send(),
            Effect::DiscardSend => self.discard_send(),
            Effect::Voice => {
                let tab = &self.tabs[self.active];
                let intent = Intent::Voice {
                    tab: tab.id,
                    session: tab.session.clone(),
                    agent: tab.agent_id.clone(),
                };
                self.emit(intent);
            }
            Effect::Quit => self.quit = true,
        }
    }

    fn use_keys(&mut self, set: KeySet) {
        self.keymap = Keymap::new(set);
        self.activate_tab(self.active);
        self.save_prefs();
    }

    pub(super) fn save_prefs(&mut self) {
        self.emit(Intent::SavePrefs(self.prefs()));
    }

    pub fn prefs(&self) -> Prefs {
        Prefs {
            keys: self.keymap.set(),
            theme: self.theme,
            motion: self.motion,
            side: self.side,
        }
    }

    fn open_sidebar(&mut self) {
        if sidebar_can_dock(self.size.0) {
            self.tabs[self.active].sidebar = true;
        } else {
            self.push_layer(LayerKind::Sidebar);
        }
    }

    fn submit(&mut self) {
        match self.focus {
            Pane::Agent if self.ctx() == KeyCtx::Input => {
                self.send();
                if self.tabs[self.active].input.is_empty() {
                    self.end_walk();
                }
            }
            Pane::Agent | Pane::Panel => {}
            Pane::Sessions => self.activate_session_row(),
            Pane::Sidebar => self.activate_view_row(),
        }
    }

    fn back(&mut self) {
        match self.back_action() {
            BackAction::CloseLayer => {
                self.layers.pop();
            }
            BackAction::ClearTransient => {
                self.slash = None;
                self.tabs[self.active].running_sel = None;
            }
            BackAction::LeavePanel => self.leave_panel(),
            BackAction::Search => self.back_from_search(),
            BackAction::Diff => self.diff = None,
            BackAction::Subagent => self.close_subagent(),
            BackAction::Listed => self.focus_pane(Pane::Agent),
            BackAction::Shell => self.leave_shell(),
            BackAction::Note => self.focus_pane(Pane::Panel),
            BackAction::VimNormal => {
                self.mode = Mode::Normal;
                if self.focus == Pane::Agent {
                    self.tabs[self.active].answering = None;
                }
            }
            BackAction::Edit => self.drop_edit(),
            BackAction::Walk => self.end_walk(),
            BackAction::Answering => self.tabs[self.active].answering = None,
            BackAction::Stop => {
                self.stop();
            }
            BackAction::None => {}
        }
    }

    fn back_action(&self) -> BackAction {
        if self
            .layers
            .last()
            .is_some_and(|top| top.kind == LayerKind::Sidebar && self.diff.is_some())
        {
            return BackAction::Diff;
        }
        if !self.layers.is_empty() {
            return BackAction::CloseLayer;
        }
        if self.slash.is_some() || self.tabs[self.active].running_sel.is_some() {
            return BackAction::ClearTransient;
        }
        if self.focus == Pane::Panel {
            return BackAction::LeavePanel;
        }
        if self.search.is_some() {
            return BackAction::Search;
        }
        if self.diff.is_some() && self.focus == Pane::Sidebar {
            return BackAction::Diff;
        }
        if self.focus == Pane::Sidebar && self.subagent.is_some() {
            return BackAction::Subagent;
        }
        if self.listed_entry().is_some() {
            return BackAction::Listed;
        }
        if self.leaves_shell() {
            return BackAction::Shell;
        }
        if self.focus == Pane::Agent && self.note_held() {
            return BackAction::Note;
        }
        if self.keymap.set() == KeySet::Vim && self.mode == Mode::Input {
            return BackAction::VimNormal;
        }
        if self.focus == Pane::Agent && self.tabs[self.active].editing.is_some() {
            return BackAction::Edit;
        }
        if self.focus == Pane::Agent && self.tabs[self.active].walk.is_some() {
            return BackAction::Walk;
        }
        if self.focus == Pane::Agent && self.tabs[self.active].answering.is_some() {
            return BackAction::Answering;
        }
        if self.turn_runs() {
            return BackAction::Stop;
        }
        BackAction::None
    }

    /// Whether esc stops the running turn: nothing is open that `back` undoes first.
    pub(crate) fn esc_stops(&self) -> bool {
        self.back_action() == BackAction::Stop
    }

    /// The right pane goes back to how it was before the subagent opened, and the conversation
    /// has the keys.
    fn close_subagent(&mut self) {
        let (wanted, view) = self.before_subagent;
        self.tabs[self.active].sidebar = wanted;
        self.set_view(view);
        self.focus_pane(Pane::Agent);
    }

    fn send(&mut self) {
        let text = self.tabs[self.active].input.sent();
        self.send_as(Sending::Text, text);
    }

    /// A refusal leaves the box as typed. A box bound to a mailbox item sends only its answer.
    fn send_as(&mut self, sending: Sending, text: String) {
        if self.switching_node {
            self.notice = Some("Switching nodes. Your draft stays on this node.".into());
            return;
        }
        let id = self.tabs[self.active].id;
        let reading = self.reading.as_ref().is_some_and(|read| read.tab == id)
            || self.queued_images.iter().any(|read| read.tab == id);
        if reading || self.reads_recalled() {
            self.notice = Some(READING_IMAGE.to_string());
            return;
        }
        if let Some(n) = self.tabs[self.active].input.missing_image() {
            self.notice = Some(format!(
                "Image #{n} is no longer held: paste it again or delete it."
            ));
            return;
        }
        let images = self.tabs[self.active].input.images();
        let message = matches!(sending, Sending::Text | Sending::Steer);
        let reply = message && self.prompt_reply().is_some();
        if !images.is_empty() && (matches!(sending, Sending::Goal) || reply) {
            self.notice = Some(IMAGES_ONLY_IN_MESSAGES.to_string());
            return;
        }
        let typed = !self.tabs[self.active].input.text().trim().is_empty();
        let typed = typed || !self.bound_ticks().is_empty();
        // A reply to a prompt is a mailbox request, not a turn, so it may answer a subagent's,
        // whose thread the runtime refuses turns on.
        if let Some(reply) = self.prompt_reply().filter(|_| message && typed) {
            if self.says_lost() {
                return;
            }
            if !self.bound_ticks().is_empty() {
                self.clear_picks();
            }
            let tab = &mut self.tabs[self.active];
            tab.input.clear();
            tab.scroll = 0;
            tab.answering = None;
            return self.emit(reply);
        }
        if self.tabs[self.active].answering.is_some() {
            if !message || typed {
                self.notice = match self.bound_entry() {
                    Some(entry) => Some(format!(
                        "the box answers \"{}\": {} to message the agent",
                        entry.prompt.title,
                        if self.note_held() {
                            "empty it and esc"
                        } else {
                            "esc"
                        }
                    )),
                    None => self.answering(usize::MAX),
                };
            }
            return;
        }
        // A message has no agent to go to, so enter opens what connects one. The box keeps
        // what was typed.
        if let Connection::NoAgent(why) = &self.connection {
            self.notice = Some(why.clone());
            return self.push_layer(LayerKind::Setup);
        }
        if (message && !typed) || self.says_lost() {
            return;
        }
        if self.agents.is_empty() {
            self.notice = Some(CONNECTING.to_string());
            return;
        }
        let tab = &mut self.tabs[self.active];
        if tab.starting {
            self.notice = Some(STARTING.to_string());
            return;
        }
        let (id, session, agent) = (tab.id, tab.session.clone(), tab.agent_id.clone());
        // A goal's first request is the runtime's, not a turn this connection started.
        tab.following = !matches!(sending, Sending::Goal);
        tab.since = tab.following.then(Instant::now);
        tab.starting = tab.session.is_none();
        tab.input.clear();
        tab.scroll = 0;
        let intent = match sending {
            Sending::Text => self.compose(self.active, text, images, false),
            Sending::Steer => self.compose(self.active, text, images, true),
            Sending::Skill(skill) => Intent::SendSkill {
                tab: id,
                session,
                agent,
                skill,
                text,
                images,
            },
            Sending::Goal => Intent::SetGoal {
                tab: id,
                session,
                agent,
                objective: text,
            },
        };
        self.slash = None;
        self.emit(intent);
    }

    fn interrupt(&mut self) {
        let searching = self.ctx() == KeyCtx::SearchLine;
        // A running `!` command stops before the box clears: the box may hold another's badge.
        if self.layers.is_empty() && !searching && self.stop_shells() {
            return;
        }
        let was_empty = match (self.layers.last_mut(), self.search.as_mut()) {
            (Some(top), _) => std::mem::take(&mut top.filter).is_empty(),
            (None, Some(search)) if searching => std::mem::take(&mut search.query).is_empty(),
            _ => std::mem::take(&mut self.tabs[self.active].input).is_empty(),
        };
        if !was_empty {
            if self.layers.is_empty() {
                self.slash = None;
            }
            if searching {
                self.go_to_match();
            }
            return;
        }
        if !self.stop() {
            self.notice = Some(CTRL_C_AGAIN.to_string());
        }
    }

    /// What stops the running turn of the subagent the sidebar shows while it has the keys, else
    /// the active tab's.
    fn interrupt_intent(&self) -> Option<Intent> {
        let shown = self.subagent.as_ref().filter(|_| self.subagent_has_keys());
        let tab = shown.unwrap_or(&self.tabs[self.active]);
        Some(Intent::Interrupt {
            session: tab.session.clone()?,
            agent: tab.agent_id.clone(),
            turn: tab.turn.clone()?,
        })
    }

    /// Whether a turn runs that `stop` would stop.
    pub(crate) fn turn_runs(&self) -> bool {
        self.interrupt_intent().is_some()
    }

    fn stop(&mut self) -> bool {
        let Some(intent) = self.interrupt_intent() else {
            return false;
        };
        if !self.says_lost() {
            self.emit(intent);
            self.notice = Some(STOPPING.to_string());
        }
        true
    }

    fn not_wired(&mut self) {
        self.notice = Some(NOT_WIRED.to_string());
    }

    pub(crate) fn panes(&self) -> Option<Panes> {
        match layout(self.size.0, self.size.1, self.wanted()) {
            Screen::Shell(panes) => Some(panes),
            Screen::TooSmall => None,
        }
    }

    fn focus_pane(&mut self, pane: Pane) {
        if self.focus == pane {
            return;
        }
        self.focus = pane;
        self.search = None;
        self.tabs[self.active].running_sel = None;
        if pane != Pane::Agent {
            self.mode = Mode::Normal;
            self.slash = None;
        }
    }

    /// The too-small screen shows no panes but keeps the focus, for when the window grows back.
    fn recheck_focus(&mut self) {
        let Some(panes) = self.panes() else {
            return;
        };
        let visible = match self.focus {
            Pane::Sessions => panes.sessions.is_some(),
            Pane::Panel => self.panel_shown(),
            Pane::Agent => true,
            Pane::Sidebar => matches!(panes.right, Right::Sidebar(_)),
        };
        if !visible {
            self.focus_pane(Pane::Agent);
        }
    }

    fn move_focus(&mut self, dir: Dir) {
        let Some(panes) = self.panes() else {
            return;
        };
        match (self.focus, dir) {
            (Pane::Agent, Dir::Down) if self.tabs[self.active].strip_len() > 0 => {
                self.tabs[self.active].running_sel = Some(0);
            }
            (Pane::Agent, Dir::Up) => self.move_up(),
            (Pane::Agent | Pane::Panel, Dir::Left) if panes.sessions.is_some() => {
                self.focus_pane(Pane::Sessions);
            }
            (Pane::Agent | Pane::Panel, Dir::Right) if matches!(panes.right, Right::Sidebar(_)) => {
                self.focus_pane(Pane::Sidebar);
            }
            (Pane::Agent | Pane::Panel, Dir::Left) if !sessions_can_dock(self.size.0) => {
                self.push_layer(LayerKind::Sessions);
            }
            (Pane::Agent | Pane::Panel, Dir::Right) if !sidebar_can_dock(self.size.0) => {
                self.showing_right_pane(|app| app.push_layer(LayerKind::Sidebar));
            }
            (Pane::Sessions, Dir::Right) | (Pane::Sidebar, Dir::Left) => {
                self.focus_pane(Pane::Agent);
            }
            _ => {}
        }
    }

    /// The sessions list, the conversation, its panel and the sidebar in turn, forward or back,
    /// each while it is wanted at any width. One that cannot dock opens as its popup, as
    /// `move_focus` opens it, and the key goes on from that popup.
    pub(super) fn step_pane(&mut self, forward: bool) {
        const PANES: [Pane; 4] = [Pane::Sessions, Pane::Agent, Pane::Panel, Pane::Sidebar];
        if self.panes().is_none() {
            return;
        }
        let popup = (self.layers)
            .pop_if(|top| matches!(top.kind, LayerKind::Sessions | LayerKind::Sidebar));
        let from = match popup.map(|top| top.kind) {
            Some(LayerKind::Sidebar) => Pane::Sidebar,
            Some(LayerKind::Sessions) => Pane::Sessions,
            _ => self.focus,
        };
        let wanted = self.wanted();
        let stops = |pane: &Pane| match pane {
            Pane::Sessions => wanted.sessions,
            Pane::Agent => true,
            Pane::Panel => self.panel_shown(),
            Pane::Sidebar => wanted.sidebar,
        };
        let at = PANES.iter().position(|&pane| pane == from).unwrap_or(1);
        let len = PANES.len();
        let after = |step| match forward {
            true => PANES[(at + step) % len],
            false => PANES[(at + len - step) % len],
        };
        let next = (1..len).map(after).find(stops).unwrap_or(from);
        let width = self.size.0;
        match next {
            Pane::Sessions if !sessions_can_dock(width) => self.push_layer(LayerKind::Sessions),
            Pane::Sidebar if !sidebar_can_dock(width) => {
                self.showing_right_pane(|app| app.push_layer(LayerKind::Sidebar));
            }
            pane => self.focus_pane(pane),
        }
    }

    fn cycle_session(&mut self, forward: bool) {
        let rows = self.session_rows();
        let listed: Vec<(usize, usize)> = (rows.iter().enumerate())
            .filter_map(|(row, shown)| match shown.action {
                RowAction::OpenSession(index) => Some((row, index)),
                _ => None,
            })
            .collect();
        let active = self.tabs[self.active].session.as_ref();
        let at = listed
            .iter()
            .position(|&(_, index)| Some(&self.sessions[index].id) == active);
        let next = match (at, forward) {
            (None, _) => 0,
            (Some(at), true) => (at + 1) % listed.len(),
            (Some(at), false) => (at + listed.len() - 1) % listed.len(),
        };
        if let Some(&(row, _)) = listed.get(next) {
            self.open_session(row);
        }
    }

    /// A subagent shows only beside the tab it was opened from, and an opened mailbox item over
    /// the session it was opened on.
    pub fn activate_tab(&mut self, index: usize) {
        if index != self.active {
            self.diff = None;
            self.shown_item = None;
        }
        self.active = index;
        let left = self.subagent.as_ref().map(|shown| shown.id);
        if left.is_some_and(|parent| parent != self.tabs[index].id) {
            self.set_view(View::Diff);
        }
        self.slash = None;
        self.search = None;
        self.focus = Pane::Agent;
        self.mode = if self.tabs[index].lines.is_empty() {
            Mode::Input
        } else {
            Mode::Normal
        };
        self.follow_panel(false);
        self.keep_file_selected(None);
        for view in [View::Workflows, View::Agents] {
            let rows = self.view_rows(view);
            self.view_sel[view as usize] = work::in_range(&rows, self.view_sel[view as usize]);
        }
    }

    /// An agent that cannot run opens no session: a signed-out one opens where it signs in,
    /// any other says why.
    pub fn open_tab_with_agent(&mut self, agent: usize) {
        self.layers.clear();
        let picked = &self.agents[agent];
        if picked.ready == Readiness::SignedOut {
            return self.push_layer(LayerKind::Menu(MenuId::Accounts));
        }
        if let Some(why) = cannot_run(picked) {
            self.notice = Some(why);
            return;
        }
        let mut tab = Tab::new_session();
        tab.set_agent(&self.agents[agent]);
        tab.agent_picked = true;
        let index = self.push_tab(tab);
        self.activate_tab(index);
    }

    fn close_pane(&mut self) {
        match self.focus {
            Pane::Agent | Pane::Panel => {}
            Pane::Sessions => self.sessions_wanted = false,
            Pane::Sidebar => self.tabs[self.active].sidebar = false,
        }
        self.recheck_focus();
    }

    /// The session on `row` of the session rows, under its tab name.
    pub fn open_session(&mut self, row: usize) {
        let RowAction::OpenSession(index) = self.session_rows()[row].action else {
            return;
        };
        let session = self.sessions[index].clone();
        self.open_tab_on(session.id, Some(session.tab), session.agent);
    }

    /// `session`, of `agent`, shows in the tab that has it, else in a tab, named `name` where one
    /// is given. The untouched starter tab may become the session's. Any other keeps its draft
    /// and its picked agent, because a tab cannot switch agent.
    fn open_tab_on(&mut self, session: String, name: Option<String>, agent: String) {
        self.layers.clear();
        let shown = self
            .tabs
            .iter()
            .position(|tab| tab.session.as_ref() == Some(&session));
        if let Some(index) = shown {
            self.activate_tab(index);
            // Picking it again reads it again, for what other clients added. A resume under a
            // turn this tab streams could repeat or drop that turn's text, and the sample keeps
            // nothing to reread.
            let tab = &self.tabs[index];
            let (streaming, agent) = (tab.following, tab.agent_id.clone());
            if self.intents.is_some() && !streaming && !self.says_lost() {
                self.emit(Intent::Open { session, agent });
            }
            return;
        }
        if self.says_lost() {
            return;
        }
        self.shown_item = None;
        let current = &self.tabs[self.active];
        let untouched = current.session.is_none()
            && !current.starting
            && current.lines.is_empty()
            && current.input.is_empty()
            && !current.agent_picked;
        if !untouched {
            self.active = self.push_tab(Tab::new_session());
            self.diff = None;
        }
        let agent_name = self.agent_name(&agent);
        let tab = &mut self.tabs[self.active];
        tab.session = Some(session.clone());
        tab.welcome = false;
        if let Some(name) = name {
            tab.name = name;
        }
        tab.agent = agent_name;
        tab.agent_id = agent.clone();
        tab.opening = Some(Instant::now());
        self.activate_tab(self.active);
        self.emit(Intent::Open { session, agent });
    }

    /// An agent the list does not hold shows by its id.
    fn agent_name(&self, id: &str) -> String {
        let found = self.agents.iter().find(|agent| agent.id == id);
        found.map_or(id, |agent| &agent.name).to_string()
    }

    fn toggle_sessions(&mut self) {
        if sessions_can_dock(self.size.0) {
            self.sessions_wanted = !self.sessions_wanted;
            self.recheck_focus();
        } else {
            self.toggle_layer(LayerKind::Sessions);
        }
    }

    fn toggle_sidebar(&mut self) {
        self.showing_right_pane(|app| {
            if sidebar_can_dock(app.size.0) {
                let tab = &mut app.tabs[app.active];
                tab.sidebar = !tab.sidebar;
                app.recheck_focus();
            } else {
                app.toggle_layer(LayerKind::Sidebar);
            }
        });
    }

    /// A hidden pane skipped the turn ends' rereads, so the working tree it comes back on is
    /// read again.
    fn showing_right_pane<F>(&mut self, show: F)
    where
        F: FnOnce(&mut App),
    {
        let hidden = !self.right_pane_shown();
        show(self);
        if hidden && self.right_pane_shown() {
            self.read_tree();
        }
    }

    /// A diff belongs to the Diff view, and a subagent to the Subagent view, so each closes when
    /// the view changes. The source rereads a work view, or the working tree, as it is shown.
    pub fn set_view(&mut self, view: View) {
        self.view = view;
        self.diff = None;
        if view != View::Subagent {
            self.subagent = None;
        }
        self.search.take_if(|search| search.pane == Pane::Sidebar);
        let lost = matches!(self.connection, Connection::Lost(_));
        match view {
            View::Diff => self.read_tree(),
            View::Workflows | View::Agents if !lost => self.emit(Intent::Refresh),
            _ => {}
        }
    }

    /// The subagent, while the right pane shows it on screen.
    pub(super) fn subagent_shown(&self) -> Option<&Tab> {
        self.subagent.as_ref().filter(|_| self.right_pane_shown())
    }

    /// Whether the right pane has the keys: docked and focused with no layers open, or the top
    /// layer.
    pub(super) fn sidebar_has_keys(&self) -> bool {
        match self.layers.last() {
            Some(top) => top.kind == LayerKind::Sidebar,
            None => self.focus == Pane::Sidebar,
        }
    }

    /// Whether the message box has the keys: no layer is open and the agent pane is focused.
    pub(super) fn box_has_keys(&self) -> bool {
        self.layers.is_empty() && self.focus == Pane::Agent
    }

    /// Whether the shown subagent's view has the keys.
    pub(super) fn subagent_has_keys(&self) -> bool {
        self.sidebar_has_keys() && self.subagent_shown().is_some()
    }

    /// Whether the right pane is open as a layer, on top or under another.
    pub(super) fn sidebar_layer_open(&self) -> bool {
        self.layers
            .iter()
            .any(|layer| layer.kind == LayerKind::Sidebar)
    }

    /// Docked or as a layer: the rail shows only the session's totals.
    fn right_pane_shown(&self) -> bool {
        let docked = self.panes().map(|panes| panes.right);
        matches!(docked, Some(Right::Sidebar(_))) || self.sidebar_layer_open()
    }

    /// While the Diff view lists the working tree, unless the source is lost.
    fn read_tree(&mut self) {
        let lost = matches!(self.connection, Connection::Lost(_));
        if self.view == View::Diff && self.scope == Scope::Tree && !lost {
            let agent = self.tabs[self.active].agent_id.clone();
            self.emit(Intent::WorkingTree { agent });
        }
    }

    fn step(&mut self, forward: bool) {
        match self.focus {
            Pane::Panel if self.ctx() == KeyCtx::Panel => self.step_choice(forward),
            Pane::Agent | Pane::Panel => self.scroll_agent(!forward, By::Row),
            Pane::Sessions => self.step_session(forward),
            Pane::Sidebar => self.step_sidebar(forward),
        }
    }

    /// The mailbox lists below the sessions: a step on from the last session enters it, and a
    /// step back from its first row returns to the session left.
    fn step_session(&mut self, forward: bool) {
        let last = self.mailbox.len().checked_sub(1);
        match (self.mailbox_sel, last) {
            (Some(0), _) if !forward => self.mailbox_sel = None,
            (Some(row), Some(last)) => self.mailbox_sel = Some(stepped(row, forward, last)),
            _ => {
                let next = step_row(&self.session_rows(), self.sessions_sel, forward);
                if forward && next == self.sessions_sel && last.is_some() {
                    self.mailbox_sel = Some(0);
                }
                self.sessions_sel = next;
            }
        }
    }

    fn step_sidebar(&mut self, forward: bool) {
        if self.view == View::Subagent {
            return self.scroll_subagent(!forward, By::Row);
        }
        let Some(file) = self.diff else {
            let rows = self.view_rows(self.view);
            let selected = &mut self.view_sel[self.view as usize];
            *selected = step_row(&rows, *selected, forward);
            return;
        };
        if let Some(pane) = self.sidebar_pane() {
            let rows = self.visible_rows(Pane::Sidebar, sidebar_rows_area(pane, self.view));
            let height = usize::from(rows.height);
            let max = self.diff_rows(file).len().saturating_sub(height);
            self.diff_scroll = stepped(self.diff_scroll, forward, max);
        }
    }

    /// With a layer open, the only sidebar taking keys is that layer.
    fn sidebar_pane(&self) -> Option<Rect> {
        if !self.layers.is_empty() {
            return self.top_layer_rect();
        }
        match self.panes()?.right {
            Right::Sidebar(pane) => Some(pane),
            _ => None,
        }
    }

    /// One row, or with `page` a screenful.
    /// `gg` and `G`, `alt-<` and `alt->`: the focused pane's first or last row. A diff past its
    /// end is drawn and stepped from its last screenful, as after a resize.
    fn jump_to_edge(&mut self, top: bool) {
        let edge = |rows: &[SidebarRow]| match top {
            true => rows.iter().position(SidebarRow::selectable),
            false => rows.iter().rposition(SidebarRow::selectable),
        };
        match self.focus {
            Pane::Agent | Pane::Panel => self.scroll_agent(top, By::End),
            Pane::Sessions => match self.mailbox.len().checked_sub(1) {
                Some(last) if !top => self.mailbox_sel = Some(last),
                _ => {
                    self.mailbox_sel = None;
                    if let Some(row) = edge(&self.session_rows()) {
                        self.sessions_sel = row;
                    }
                }
            },
            Pane::Sidebar if self.view == View::Subagent => self.scroll_subagent(top, By::End),
            Pane::Sidebar if self.diff.is_some() => {
                self.diff_scroll = if top { 0 } else { usize::MAX };
            }
            Pane::Sidebar => {
                if let Some(row) = edge(&self.view_rows(self.view)) {
                    self.view_sel[self.view as usize] = row;
                }
            }
        }
    }

    fn scroll_agent(&mut self, up: bool, by: By) {
        let Some(panes) = self.panes() else {
            return;
        };
        let area = self.visible_rows(Pane::Agent, self.conversation_rect(panes.agent));
        let lines = self.conversation_rows(area.width).len();
        let tab = &mut self.tabs[self.active];
        let page = area.height - u16::from(area.height >= PIN_MIN_ROWS);
        tab.scroll = scrolled(tab.scroll, up, by, lines, area.height, page);
    }

    /// The panel's body a page, less the row that says how much more is cut; a body that fits
    /// leaves the page to the conversation.
    fn scroll_panel(&mut self, up: bool) {
        let Some(pane) = self.panes().map(|panes| panes.agent) else {
            return;
        };
        let Some((panel, area)) = self.panel_area(pane) else {
            return;
        };
        let Some(item) = self.answered().map(|prompt| prompt.item.clone()) else {
            return;
        };
        let (room, hidden) = panel::body_fit(area, &panel);
        if hidden == 0 {
            return self.scroll_agent(up, By::Page);
        }
        let page = room.saturating_sub(1).max(1);
        let picks = self.picks_for(&item);
        let scroll = picks.scroll.min(hidden);
        picks.scroll = match up {
            true => scroll.saturating_sub(page),
            false => (scroll + page).min(hidden),
        };
    }

    /// The sidebar's subagent, as `scroll_agent` scrolls the tab.
    pub(super) fn scroll_subagent(&mut self, up: bool, by: By) {
        let Some(pane) = self.sidebar_pane() else {
            return;
        };
        let rows = self.visible_rows(Pane::Sidebar, sidebar_rows_area(pane, self.view));
        let (_, area) = self.subagent_panel(rows);
        let Some(shown) = &mut self.subagent else {
            return;
        };
        let lines = shown.wrapped_rows(area.width).len();
        shown.scroll = scrolled(shown.scroll, up, by, lines, area.height, area.height);
    }

    fn activate_session_row(&mut self) {
        if let Some(index) = self.mailbox_sel {
            return self.show_item(index);
        }
        if let Some(RowAction::OpenSession(_)) = self
            .session_rows()
            .get(self.sessions_sel)
            .map(|row| row.action)
        {
            self.open_session(self.sessions_sel);
        }
    }

    fn activate_view_row(&mut self) {
        if self.diff.is_some() {
            return;
        }
        let rows = self.view_rows(self.view);
        match rows
            .get(self.view_sel[self.view as usize])
            .map(|row| row.action)
        {
            Some(RowAction::OpenDiff(file)) => {
                self.diff = Some(file);
                self.diff_scroll = 0;
                self.diff_x = 0;
                self.search = None;
            }
            Some(RowAction::OpenJob(job)) => self.toggle_job(job),
            _ => {}
        }
    }
}

/// How far back from the cursor a typed shell word is looked for.
const TYPED_IMAGE_SCAN: usize = 4096;

/// The file a paste names when it is one absolute path to an image, as terminals paste a
/// dropped or copied file: quoted, or bare with backslash escapes. The read still decides the
/// type and existence.
fn image_path(pasted: &str) -> Option<String> {
    let pasted = pasted.trim();
    match shell_word(pasted) {
        Some(path) => image_file(path),
        None if pasted.starts_with('/') && !pasted.contains('\n') => image_file(pasted.to_string()),
        None => None,
    }
}

/// A typed shell word that ends with the separator at the cursor, and the image path it names.
fn typed_image_suffix(before: &str) -> Option<(String, String)> {
    let last = before.chars().next_back()?;
    if !last.is_whitespace() {
        return None;
    }
    let word_end = before.len() - last.len_utf8();
    let word = &before[..word_end];
    let mut limit = word.len().saturating_sub(TYPED_IMAGE_SCAN);
    while !word.is_char_boundary(limit) {
        limit += 1;
    }
    for (offset, _) in word[limit..].char_indices().rev() {
        let at = limit + offset;
        if at > 0
            && !word[..at]
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace)
        {
            continue;
        }
        if !candidate_start(&word[at..]) {
            continue;
        }
        let pasted = &before[at..];
        if let Some(path) = image_path(&word[at..]) {
            return Some((pasted.to_string(), path));
        }
    }
    None
}

fn candidate_start(word: &str) -> bool {
    word.starts_with('/') || word.starts_with('\'') || word.starts_with('"') || windows_path(word)
}

fn image_file(path: String) -> Option<String> {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(&path);
    let image = name.rsplit_once('.').is_some_and(|(stem, extension)| {
        !stem.is_empty()
            && ["png", "jpg", "jpeg", "gif", "webp"]
                .iter()
                .any(|kind| extension.eq_ignore_ascii_case(kind))
    });
    (image && absolute_path(&path) && !path.contains('\n')).then_some(path)
}

fn absolute_path(path: &str) -> bool {
    if path.starts_with('/') || path.starts_with(r"\\") {
        return true;
    }
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

fn windows_path(text: &str) -> bool {
    let text = text.trim_start();
    let text = text
        .strip_prefix('\'')
        .or_else(|| text.strip_prefix('"'))
        .unwrap_or(text);
    absolute_path(text) && !text.starts_with('/')
}

/// The one shell word `text` holds, with its quotes and escapes resolved: none for several words,
/// an empty word, or an unterminated quote.
fn shell_word(text: &str) -> Option<String> {
    let windows = windows_path(text);
    let mut path = String::new();
    let mut chars = text.chars().peekable();
    let mut quote: Option<char> = None;
    let mut word = false;
    while let Some(c) = chars.next() {
        match quote {
            Some('\'') => match c {
                '\'' => quote = None,
                c => path.push(c),
            },
            Some('"') => match c {
                '"' => quote = None,
                '\\' if !windows => match chars.peek().copied() {
                    Some(next @ ('"' | '\\' | '$' | '`')) => {
                        chars.next();
                        path.push(next);
                    }
                    _ => path.push('\\'),
                },
                c => path.push(c),
            },
            Some(_) => unreachable!(),
            None => match c {
                c if c.is_whitespace() => {
                    if word {
                        return chars
                            .all(char::is_whitespace)
                            .then_some(path)
                            .filter(|path| !path.is_empty());
                    }
                }
                '\'' | '"' => {
                    quote = Some(c);
                    word = true;
                }
                '\\' if windows => {
                    word = true;
                    match chars.peek().copied() {
                        Some(next @ ('\'' | '"')) => {
                            chars.next();
                            path.push(next);
                        }
                        Some(next) if next.is_whitespace() => {
                            chars.next();
                            path.push(next);
                        }
                        _ => path.push('\\'),
                    }
                }
                '\\' => {
                    word = true;
                    match chars.next() {
                        Some(next) => path.push(next),
                        None => path.push('\\'),
                    }
                }
                c => {
                    word = true;
                    path.push(c);
                }
            },
        }
    }
    if quote.is_some() || path.is_empty() || !word {
        return None;
    }
    Some(path)
}

mod queue;
#[cfg(test)]
mod queue_tests;
#[cfg(test)]
mod tests;
