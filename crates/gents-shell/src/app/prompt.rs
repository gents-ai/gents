use std::time::{Duration, Instant};

use ratatui::layout::Rect;

use super::bang::SHELL_PLACEHOLDER;
use super::changes::diff_rows;
use super::markdown::Look;
use super::picks::DiffRead;
use super::transcript::{clip, elapsed, ChatLine, MarkedRows, Tab, ToolState};
use super::{App, Mode, Pane};
use crate::draw::panel::{self, Panel};
use crate::draw::spinner::{self, ELAPSED_AFTER, FILL_EVERY, SPIN_EVERY};
use crate::keys::KeySet;
use crate::layout::NARROW_W;
use crate::sample::{RunState, Running, Tone};
use crate::source::{Answer, ApprovalChoice, Connection, Intent, MailboxEntry, Prompt};

/// The second choice of an approval whose answer is never remembered: it keeps its place, so 3
/// always denies.
const NO_ALWAYS: &str = "always: not offered, each file change is approved on its own";
const NO_ALWAYS_NOTICE: &str = "each file change is approved on its own: allow it or deny it";
const MUST_ANSWER: &str = "this question needs an answer; it cannot be dismissed";
/// The message box while no agent can run: enter opens Setup.
const NO_AGENT: &str = "No agent can answer yet. Press enter to connect a model.";
/// The message box on a new tab.
const WELCOME: &str = "What should we work on?";

/// What picking a choice does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Choice {
    /// The prompt's one answer: it is acknowledged, a gate allowed once. There is no "always".
    Acknowledge,
    /// The prompt's one answer: its document's key is copied.
    CopyKey,
    /// A tool approval's answer.
    Approve(ApprovalChoice),
    Option(usize),
    /// The message box takes the answer.
    Words,
    Skip,
}

/// `prompt`'s choices in order, each with what the status row calls it. An option shows as its
/// own text.
pub(crate) fn choices(prompt: &Prompt) -> Vec<(Choice, &'static str)> {
    let (options, free_text, skip) = match &prompt.answer {
        Answer::Ack if prompt.kind == "gate" => return vec![(Choice::Acknowledge, "allow")],
        Answer::Ack => return vec![(Choice::Acknowledge, "ok")],
        Answer::Document { .. } => return vec![(Choice::CopyKey, "copy the key")],
        Answer::Reply => return vec![(Choice::Words, "type your answer")],
        Answer::Approve { .. } => {
            return vec![
                (Choice::Approve(ApprovalChoice::Allow), "allow"),
                (Choice::Approve(ApprovalChoice::Always), "always"),
                (Choice::Approve(ApprovalChoice::Deny), "deny"),
            ]
        }
        Answer::Choose {
            options,
            free_text,
            skip,
            ..
        } => (options.len(), *free_text, *skip),
    };
    let words = match (options, free_text) {
        (0, _) => Some("type your answer"),
        (_, true) => Some("type your own answer"),
        (_, false) => None,
    };
    (0..options)
        .map(|at| (Choice::Option(at), "choose"))
        .chain(words.map(|words| (Choice::Words, words)))
        .chain(skip.then_some((Choice::Skip, "skip")))
        .collect()
}

/// Whether several of `prompt`'s options are ticked and then sent together.
pub(crate) fn several(prompt: &Prompt) -> bool {
    matches!(
        prompt.answer,
        Answer::Choose {
            multi_select: true,
            ..
        }
    )
}

/// Whether `line` is a tool that runs.
fn runs(line: &ChatLine) -> bool {
    let tool = line.tool.as_ref();
    tool.is_some_and(|tool| tool.state == ToolState::Running)
}

/// The last line of the newest reasoning since your last message: a note of the agent's own, not
/// a tool's, its output or a host notice. A line with an item is reasoning when its id ends
/// `/reasoning`.
fn reasoning(tab: &Tab) -> Option<&str> {
    let after = tab.lines.iter().rposition(|line| line.tone == Tone::You);
    let lines = tab.lines[after.map_or(0, |at| at + 1)..].iter().rev();
    let own = |line: &&ChatLine| {
        line.item
            .as_deref()
            .is_none_or(|id| id.ends_with("/reasoning"))
    };
    let notes = lines.filter(|line| line.tone == Tone::Label && line.tool.is_none());
    let notes = notes.filter(own);
    let notes = notes.filter(|line| line.under.is_none());
    notes
        .flat_map(|line| line.text.lines().rev())
        .find(|text| !text.trim().is_empty())
}

/// Whether the box's text answers `prompt`.
pub(super) fn typed(prompt: &Prompt) -> bool {
    matches!(prompt.answer, Answer::Reply | Answer::Choose { .. })
}

/// What an approval's "always" covers, where it is offered.
fn always(prompt: &Prompt) -> Option<&str> {
    match &prompt.answer {
        Answer::Approve { always, .. } => always.as_deref(),
        _ => None,
    }
}

fn has_diff(prompt: &Prompt) -> bool {
    matches!(prompt.answer, Answer::Approve { diff: true, .. })
}

/// Whether `prompt` has nothing to pick, so it is answered in words: a reply, or a question with
/// no options and no skip. Its own words and a skip are choices like its options.
fn takes_words(prompt: &Prompt) -> bool {
    match &prompt.answer {
        Answer::Reply => true,
        Answer::Choose { options, skip, .. } => options.is_empty() && !skip,
        Answer::Ack | Answer::Document { .. } | Answer::Approve { .. } => false,
    }
}

impl App {
    /// Whether the conversation shows a panel, which `Pane::Panel` focuses.
    pub(crate) fn panel_shown(&self) -> bool {
        self.shown_entry().is_some() || !self.tabs[self.active].prompts.is_empty()
    }

    /// The panel the conversation shows: the opened mailbox item, else the tab's first prompt.
    pub(crate) fn shown_panel(&self) -> Option<Panel> {
        if let Some(entry) = self.shown_entry() {
            return Some(self.panel(&entry.prompt, Some(entry)));
        }
        let prompts = &self.tabs[self.active].prompts;
        Some(waiting(self.panel(prompts.first()?, None), prompts.len()))
    }

    /// `prompt` as a panel: its summary, then its choices, each option ticked or not where
    /// several are sent together. A mailbox `entry` says who asked, where and when. A narrow
    /// window drops the choices' descriptions.
    pub(super) fn panel(&self, prompt: &Prompt, entry: Option<&MailboxEntry>) -> Panel {
        let picks = self.picks_of(&prompt.item);
        let summary = prompt.summary.iter().flat_map(|summary| summary.lines());
        let mut body: Vec<(String, Tone)> = summary
            .map(|line| (line.to_string(), Tone::Plain))
            .collect();
        let (options, key) = match &prompt.answer {
            Answer::Choose { options, .. } => (options.as_slice(), ""),
            Answer::Document { collection, key } => {
                let document = match collection.as_str() {
                    "" => "a document".to_string(),
                    collection => format!("a {collection} document"),
                };
                body.push((format!("answer with {document}"), Tone::Secondary));
                (&[][..], key.as_str())
            }
            Answer::Ack | Answer::Reply | Answer::Approve { .. } => (&[][..], ""),
        };
        match &picks.diff {
            DiffRead::Hidden => {}
            DiffRead::Reading => body.push(("reading the diff".to_string(), Tone::Label)),
            DiffRead::Read(Ok(diff)) => body.extend(diff_rows(diff)),
            DiffRead::Read(Err(why)) => body.push((why.clone(), Tone::Warn)),
        }
        let key = if self.size.0 < NARROW_W { "" } else { key };
        let several = several(prompt);
        if several {
            body.push(("choose any that apply".to_string(), Tone::Secondary));
        }
        let choices = choices(prompt)
            .into_iter()
            .map(|(choice, word)| match choice {
                Choice::Option(at) if several => {
                    let tick = if picks.ticks.contains(&at) { 'x' } else { ' ' };
                    (format!("[{tick}] {}", options[at]), String::new())
                }
                Choice::Option(at) => (options[at].clone(), String::new()),
                Choice::Approve(ApprovalChoice::Always) => {
                    let covers = always(prompt).unwrap_or(NO_ALWAYS);
                    (covers.to_string(), String::new())
                }
                Choice::Approve(_) => (word.to_string(), String::new()),
                Choice::Acknowledge | Choice::CopyKey => (word.to_string(), key.to_string()),
                Choice::Words | Choice::Skip => (word.to_string(), String::new()),
            });
        let (meta, right) = entry.map_or_else(Default::default, |entry| {
            (self.asked_by(entry), format!("asked {}", entry.when))
        });
        Panel {
            title: prompt.title.clone(),
            meta,
            right,
            body,
            choices: choices.collect(),
            selected: picks.selected,
            scroll: picks.scroll,
        }
    }

    /// Who asked `entry`, and in which session where it names one. A narrow window names only
    /// the session.
    fn asked_by(&self, entry: &MailboxEntry) -> String {
        let asker = (self.size.0 >= NARROW_W).then(|| self.agent_name(&entry.agent));
        let session = entry.opens.as_ref().map(|opens| {
            let listed = self
                .sessions
                .iter()
                .find(|session| session.id == opens.root);
            listed.map_or(&opens.root, |session| &session.name).clone()
        });
        let named: Vec<String> = [asker, session].into_iter().flatten().collect();
        named.join(" · ")
    }

    /// What joins each of `conversation_rows` to the row before in a copy.
    pub fn conversation_joins(&self, width: u16) -> Vec<&'static str> {
        let lead = vec!["\n"; self.welcome_rows().len()];
        [lead, self.tabs[self.active].row_joins(width)].concat()
    }

    /// The active tab's conversation, or Thinking while a turn it sent runs no tool.
    pub fn conversation_rows(&self, width: u16) -> Vec<(String, Tone)> {
        self.conversation(width).0
    }

    /// The text of `conversation_rows`, each closed run's row with its whole first line.
    pub fn conversation_text(&self, width: u16) -> Vec<String> {
        let welcome = self.welcome_rows();
        let mut rows: Vec<String> = welcome.iter().map(|((row, _), _)| row.clone()).collect();
        rows.extend(self.tabs[self.active].whole_rows(width));
        let after = self.conversation_rows(width).into_iter().skip(rows.len());
        rows.extend(after.map(|(row, _)| row));
        rows
    }

    /// `conversation_rows`, the marks of the conversation's own rows and Thinking's, and the tool
    /// each row shows. Thinking is the spinner, how long the turn has run and, under it, the
    /// newest line of the agent's reasoning.
    pub(crate) fn conversation(&self, width: u16) -> MarkedRows<'_> {
        let tab = &self.tabs[self.active];
        let (mut rows, mut marks, mut tools) = (Vec::new(), Vec::new(), Vec::new());
        for (row, look) in self.welcome_rows() {
            rows.push(row);
            marks.push(look);
            tools.push(None);
        }
        let (own, looks, used) = tab.marked_rows(width);
        rows.extend(own);
        marks.extend(looks);
        tools.extend(used);
        if self.thinking() && !tab.lines.iter().any(runs) {
            let head = format!("{} Thinking", self.spin(tab.since));
            marks.push(vec![(0..10, Look::toned(Tone::Accent))]);
            let spent = self.spent(tab.since).map(|spent| format!("  {spent}"));
            rows.push((head + &spent.unwrap_or_default(), Tone::Label));
            if let Some(reasoning) = reasoning(tab) {
                let shown = clip(&format!("  {reasoning}"), usize::from(width));
                rows.push((shown, Tone::Label));
            }
        }
        (rows, marks, tools)
    }

    /// A spinner's frame now, for what started `since`, else since the shell started.
    pub(crate) fn spin(&self, since: Option<Instant>) -> char {
        let since = since.unwrap_or(self.epoch);
        spinner::spin(since, self.now.unwrap_or(since), self.motion)
    }

    /// How long since `since`, once that is `ELAPSED_AFTER` or more.
    pub(crate) fn spent(&self, since: Option<Instant>) -> Option<String> {
        let spent = self.now?.saturating_duration_since(since?);
        (spent >= ELAPSED_AFTER).then(|| elapsed(spent))
    }

    /// The sidebar's subagent's first prompt as a panel at the top of `rows`, and the rows below
    /// it and a blank, which its conversation fills. The tab's own prompt is answered first, and
    /// a layer too narrow for the box answers no typed prompt, so meanwhile it offers no choices.
    pub(crate) fn subagent_panel(&self, rows: Rect) -> (Option<Panel>, Rect) {
        let tab = &self.tabs[self.active];
        let shown = self.subagent.as_ref();
        let Some((prompt, asked)) = shown.and_then(|shown| Some((shown.prompts.first()?, shown)))
        else {
            return (None, rows);
        };
        let mut panel = waiting(self.panel(prompt, None), asked.prompts.len());
        let note = match tab.prompts.is_empty() {
            false => Some(format!("answer {}'s prompt first", tab.agent)),
            true if self.sidebar_layer_open() && typed(prompt) => {
                Some("too narrow to answer here".to_string())
            }
            true => None,
        };
        if let Some(note) = note {
            panel.choices.clear();
            panel.body.push((note, Tone::Label));
        }
        let top = (panel::height(&panel, rows.width) + 1).min(rows.height);
        let below = Rect {
            y: rows.y + top,
            height: rows.height - top,
            ..rows
        };
        (Some(panel), below)
    }

    /// The tab whose first prompt the box answers: the active tab, unless a mailbox item's panel
    /// shows over its own, else the subagent the sidebar shows on screen.
    pub(super) fn prompted(&self) -> Option<&Tab> {
        let tab = self
            .shown_entry()
            .is_none()
            .then(|| &self.tabs[self.active]);
        let shown = self.subagent_shown();
        [tab, shown]
            .into_iter()
            .flatten()
            .find(|asking| !asking.prompts.is_empty())
    }

    /// What the empty box sends, within `room`: an answer to its item or to a prompt that takes
    /// typed text, else a message.
    pub fn placeholder(&self, room: usize) -> String {
        if let Some(answering) = self.answering(room) {
            return answering;
        }
        let tab = &self.tabs[self.active];
        if tab.shell.is_some() {
            return SHELL_PLACEHOLDER.to_string();
        }
        let answers = self
            .prompted()
            .filter(|asking| asking.prompts.first().is_some_and(typed));
        match answers {
            Some(_) if !tab.prompts.is_empty() => "answer the prompt above".to_string(),
            Some(shown) => format!("answer {}'s question", shown.agent),
            None if self.no_agent().is_some() => NO_AGENT.to_string(),
            None if tab.welcome && tab.lines.is_empty() => WELCOME.to_string(),
            None => format!("Message {}", tab.agent),
        }
    }

    /// Why no agent can run, while the source says none can.
    pub fn no_agent(&self) -> Option<&str> {
        match &self.connection {
            Connection::NoAgent(why) => Some(why),
            _ => None,
        }
    }

    /// The time the next draw shows.
    pub fn tick(&mut self, now: Instant) {
        self.now = Some(now);
        self.send_deadlines(now);
    }

    /// A turn the active tab follows counts up while it asks nothing.
    fn thinking(&self) -> bool {
        let tab = &self.tabs[self.active];
        tab.following && tab.prompts.is_empty() && !matches!(self.connection, Connection::Lost(_))
    }

    /// How often the screen changes with time alone: the fill while the active tab opens, the
    /// spinner while a tool, a turn or a subagent runs; once a second without motion.
    pub fn tick_every(&self) -> Option<Duration> {
        let tab = &self.tabs[self.active];
        let working = |row: &Running| row.state == RunState::Working;
        if tab.opening.is_some() {
            return Some(if self.motion {
                FILL_EVERY
            } else {
                Duration::from_secs(1)
            });
        }
        let spins = self.thinking()
            || tab.lines.iter().any(runs)
            || tab.running.iter().any(working)
            || tab.shell_running();
        spins.then_some(if self.motion {
            SPIN_EVERY
        } else {
            Duration::from_secs(1)
        })
    }

    /// What the shell should copy to the terminal's clipboard, once.
    pub fn take_clipboard(&mut self) -> Option<String> {
        self.clipboard.take()
    }

    /// The prompt the keys answer: the shown mailbox item's, while its view has them; the box's
    /// item's or first prompt's, while the agent pane has them; or the subagent's, while the view
    /// that shows it has them and the tab asks nothing first.
    pub(super) fn shown_prompt(&self) -> Option<&Prompt> {
        if let Some(entry) = self.keyed_entry() {
            return Some(&entry.prompt);
        }
        let keys = match self.subagent_has_keys() {
            true => self.tabs[self.active].prompts.is_empty(),
            false => self.box_has_keys() || (self.layers.is_empty() && self.focus == Pane::Panel),
        };
        let first = self.prompted()?.prompts.first();
        first.filter(|_| keys && !self.box_is_held())
    }

    /// Whether a Sidebar layer's keys answer the shown prompt: one that takes no typed text.
    pub(crate) fn layer_answers(&self) -> bool {
        self.shown_prompt().is_some_and(|prompt| !typed(prompt))
    }

    /// Whether `d` dismisses: on the focused panel's prompt or the right pane's subagent
    /// question, where it may be dismissed. A gate's dismissal is its `allow`.
    pub(crate) fn d_dismisses(&self) -> bool {
        let may = |prompt: &Prompt| prompt.dismissable && prompt.kind != "gate";
        match self.focus {
            Pane::Sidebar => self.shown_prompt().is_some_and(may),
            Pane::Panel => !self.item_has_keys() && self.answered().is_some_and(may),
            _ => false,
        }
    }

    /// Whether `d` shows or hides the whole diff of the approval the keys answer.
    pub(crate) fn d_reads_diff(&self) -> bool {
        let keys = match self.layers.is_empty() {
            true => self.choices_have_keys(),
            false => self.layer_answers(),
        };
        keys && self.answered().is_some_and(has_diff)
    }

    /// The approval's diff shows in its panel, read when first asked for, or hides again.
    pub(super) fn toggle_approval_diff(&mut self) {
        let Some(item) = self.answered().map(|prompt| prompt.item.clone()) else {
            return;
        };
        let picks = self.picks_for(&item);
        picks.scroll = 0;
        if picks.diff != DiffRead::Hidden {
            picks.diff = DiffRead::Hidden;
        } else if !self.says_lost() {
            self.picks_for(&item).diff = DiffRead::Reading;
            self.emit(Intent::ReadApprovalDiff { item });
        }
    }

    /// Whether a panel's choices have the keys: the focused panel's, or the right pane's subagent
    /// question's while the pane has them and the tab asks nothing first.
    pub(crate) fn choices_have_keys(&self) -> bool {
        let subagent = self.subagent_has_keys() && self.shown_prompt().is_some();
        self.layers.is_empty() && (self.focus == Pane::Panel || subagent)
    }

    /// Whether the keys are the panel's own, which no box takes as typing: in vim always, and
    /// elsewhere where there are options to pick, else every key types the answer.
    pub(crate) fn panel_has_keys(&self) -> bool {
        let words = self.answered().is_some_and(takes_words);
        self.choices_have_keys() && (self.keymap.set() == KeySet::Vim || !words)
    }

    /// The prompt an answer goes to: the mailbox item the keys answer, else the first prompt
    /// unless the box holds text for an item.
    pub(crate) fn answered(&self) -> Option<&Prompt> {
        let item = self.keyed_entry().map(|entry| &entry.prompt);
        let first = || self.prompted()?.prompts.first();
        item.or_else(|| first().filter(|_| !self.box_is_held()))
    }

    /// Focus moves to a panel that appears while the agent pane has the keys with nothing typed,
    /// searched or selected, so a half-typed message never sends stray keys to it; it goes back
    /// once the panel is gone.
    pub(super) fn follow_panel(&mut self, had: bool) {
        let shown = self.panel_shown();
        let tab = &self.tabs[self.active];
        let idle = tab.input.is_empty()
            && tab.shell.is_none()
            && tab.running_sel.is_none()
            && tab.editing.is_none()
            && self.search.is_none();
        if shown && !had && self.focus == Pane::Agent && idle {
            self.focus_pane(Pane::Panel);
        } else if !shown && self.focus == Pane::Panel {
            self.focus_pane(Pane::Agent);
        }
    }

    /// The opened item closes; else the message box takes the keys back.
    pub(super) fn leave_panel(&mut self) {
        if self.item_has_keys() {
            return self.close_item();
        }
        self.focus_pane(Pane::Agent);
    }

    /// Choice `n`, counted from 1, becomes the selected one and is picked: an option is sent, or
    /// ticked where several are sent together, and a choice in words starts the answer.
    pub(super) fn choose(&mut self, n: usize) {
        let Some(prompt) = self.answered() else {
            return;
        };
        let picked = n
            .checked_sub(1)
            .and_then(|at| choices(prompt).get(at).copied());
        let Some((choice, _)) = picked else {
            return;
        };
        let (item, several) = (prompt.item.clone(), several(prompt));
        let answer = prompt.answer.clone();
        let picks = self.picks_for(&item);
        picks.selected = n - 1;
        picks.number.clear();
        match choice {
            Choice::Acknowledge => {
                self.notice = Some("acknowledged".to_string());
                self.send_dismiss(item);
            }
            Choice::CopyKey => {
                if let Answer::Document { key, .. } = answer {
                    self.notice = Some(format!("copied the item key {key}"));
                    self.clipboard = Some(key);
                }
            }
            Choice::Approve(ApprovalChoice::Always)
                if matches!(answer, Answer::Approve { always: None, .. }) =>
            {
                self.notice = Some(NO_ALWAYS_NOTICE.to_string());
            }
            Choice::Approve(choice) => {
                if !self.says_lost() {
                    self.emit(Intent::Approve { item, choice });
                }
            }
            Choice::Option(at) if several => self.toggle_tick(&item, at),
            Choice::Option(at) => self.send_picks(vec![at]),
            Choice::Words => self.write_answer(),
            Choice::Skip if !self.says_lost() => {
                let text = "skip".to_string();
                self.emit(Intent::Reply {
                    item,
                    text,
                    picks: Vec::new(),
                });
            }
            Choice::Skip => {}
        }
    }

    /// A digit starts or extends a question's number when it has more than nine choices. Shorter
    /// questions keep picking on the first digit, as their status row names.
    pub(super) fn choose_digit(&mut self, digit: u8) {
        let Some(prompt) = self.answered() else {
            return;
        };
        let count = choices(prompt).len();
        if count <= 9 {
            if digit != 0 {
                self.choose(usize::from(digit));
            }
            return;
        }
        let item = prompt.item.clone();
        let picks = self.picks_for(&item);
        picks.number.push(char::from(b'0' + digit));
        if picks
            .number
            .parse::<usize>()
            .ok()
            .is_none_or(|number| !(1..=count).contains(&number))
        {
            picks.number = match digit {
                0 => String::new(),
                digit => char::from(b'0' + digit).to_string(),
            };
        }
        if let Some(number) = picks
            .number
            .parse::<usize>()
            .ok()
            .filter(|number| (1..=count).contains(number))
        {
            picks.selected = number - 1;
        }
    }

    pub(super) fn clear_question_number(&mut self) {
        let Some(item) = self.answered().map(|prompt| prompt.item.clone()) else {
            return;
        };
        if !self.picks_of(&item).number.is_empty() {
            self.picks_for(&item).number.clear();
        }
    }

    fn numbered_choice(&self) -> Option<usize> {
        let prompt = self.answered()?;
        self.picks_of(&prompt.item).number.parse().ok()
    }

    /// Enter on the focused panel picks its selected choice; on an option where several are sent
    /// together it sends the ticked ones.
    pub(super) fn enter_panel(&mut self) {
        if let Some(number) = self.numbered_choice() {
            self.choose(number);
            return;
        }
        let Some(prompt) = self.answered() else {
            return;
        };
        let selected = self.picks_of(&prompt.item).selected;
        let option = matches!(choices(prompt).get(selected), Some((Choice::Option(_), _)));
        match option && several(prompt) {
            true => self.send_ticks(),
            false => self.choose(selected + 1),
        }
    }

    /// The answered prompt's ticked options are sent, where any are.
    fn send_ticks(&mut self) {
        let Some(prompt) = self.answered() else {
            return;
        };
        let ticks = self.picks_of(&prompt.item).ticks.clone();
        match ticks.is_empty() {
            true => self.notice = Some("pick at least one option".to_string()),
            false => self.send_picks(ticks),
        }
    }

    /// Enter on the right pane's question sends the ticks where several are sent together, as
    /// its status row says, and does nothing else there.
    pub(super) fn enter_subagent(&mut self) {
        if let Some(number) = self.numbered_choice() {
            self.choose(number);
            return;
        }
        let Some(prompt) = self.answered() else {
            return;
        };
        let selected = self.picks_of(&prompt.item).selected;
        if several(prompt) {
            self.send_ticks();
        } else if choices(prompt).len() > 9 {
            self.choose(selected + 1);
        }
    }

    /// The message box takes the answer: bound to the opened item, else to the first prompt.
    fn write_answer(&mut self) {
        if self.item_has_keys() {
            return self.start_answer();
        }
        self.focus_pane(Pane::Agent);
        match self.keymap.set() {
            KeySet::Vim => self.mode = Mode::Input,
            KeySet::Regular | KeySet::Emacs => {
                self.notice = Some("type your reply".to_string());
            }
        }
    }

    pub(super) fn dismiss(&mut self) {
        let Some(prompt) = self.answered() else {
            self.notice = Some("nothing to dismiss".to_string());
            return;
        };
        if !prompt.dismissable {
            self.notice = Some(MUST_ANSWER.to_string());
            return;
        }
        let item = prompt.item.clone();
        self.send_dismiss(item);
    }

    fn send_dismiss(&mut self, item: String) {
        if !self.says_lost() {
            self.emit(Intent::Dismiss { item });
        }
    }

    /// The box's text answers what `answered` names, where that takes typed text, unless the text
    /// is a command, with the options ticked on its panel.
    pub(super) fn prompt_reply(&self) -> Option<Intent> {
        let prompt = self.answered()?;
        let input = &self.tabs[self.active].input;
        if !typed(prompt) || input.text().starts_with('/') {
            return None;
        }
        Some(Intent::Reply {
            item: prompt.item.clone(),
            text: input.sent(),
            picks: self.picks_of(&prompt.item).ticks.clone(),
        })
    }
}

/// `panel` with how many of `prompts` wait behind it at its right.
fn waiting(panel: Panel, prompts: usize) -> Panel {
    let right = match prompts.saturating_sub(1) {
        0 => String::new(),
        more => format!("{more} more waiting"),
    };
    Panel { right, ..panel }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Receiver;

    use ratatui::crossterm::event::Event;

    use crate::app::layers::LayerKind;
    use crate::app::transcript::ToolState;
    use crate::app::{App, Mode, Pane};
    use crate::draw::panel::Panel;
    use crate::keys::KeySet::{self, Emacs, Regular, Vim};
    use crate::sample::{Opens, RunState, Running, Tone};
    use crate::source::{Answer, ApprovalChoice, Intent, Prompt, Update};
    use crate::testing::{
        click_text, connected, drain, find, kinds, numbered, press, right_pane, screen, sent,
        shows_words, type_text,
    };

    fn prompt(item: &str, answer: Answer, dismissable: bool) -> Prompt {
        Prompt {
            item: item.to_string(),
            kind: "ask".to_string(),
            title: format!("{item} title"),
            summary: None,
            answer,
            dismissable,
        }
    }

    fn choose(options: &[&str], free_text: bool, skip: bool) -> Answer {
        Answer::Choose {
            options: options.iter().map(|option| option.to_string()).collect(),
            multi_select: false,
            free_text,
            skip,
        }
    }

    fn document() -> Answer {
        Answer::Document {
            collection: "Review".to_string(),
            key: "key:1".to_string(),
        }
    }

    /// A connected tab on session `s1` showing `prompts`, out of input mode.
    fn showing(set: KeySet, prompts: Vec<Prompt>) -> (App, Receiver<Intent>) {
        let (mut app, intended) = connected(set, 132, 36);
        app.tabs[0].session = Some("s1".to_string());
        app.tabs[0].lines = numbered(3);
        app.mode = Mode::Normal;
        app.apply(Update::Prompts {
            session: "s1".to_string(),
            prompts,
        });
        (app, intended)
    }

    fn dismissed(item: &str) -> Intent {
        Intent::Dismiss {
            item: item.to_string(),
        }
    }

    /// The panel the conversation shows.
    fn panel(app: &App) -> Panel {
        app.shown_panel().expect("a panel")
    }

    /// The labels of the shown panel's choices.
    fn labels(app: &App) -> Vec<String> {
        panel(app)
            .choices
            .into_iter()
            .map(|(label, _)| label)
            .collect()
    }

    fn last_row(app: &App) -> Option<(String, Tone)> {
        app.conversation_rows(80).last().cloned()
    }

    fn thinking() -> Option<(String, Tone)> {
        Some(("⣾ Thinking".to_string(), Tone::Label))
    }

    /// The last row of the tab's own lines: nothing shows after them.
    fn lines_end(app: &App) -> Option<(String, Tone)> {
        app.tabs[0].wrapped_rows(80).last().cloned()
    }

    fn sent_hello() -> (App, Receiver<Intent>) {
        let (mut app, intended) = connected(Vim, 132, 36);
        app.agents = crate::sample::agents();
        app.tabs[0].welcome = false;
        type_text(&mut app, "hello");
        press(&mut app, "enter");
        (app, intended)
    }

    #[test]
    fn elapsed_reads_seconds_minutes_and_hours() {
        use crate::app::transcript::elapsed;
        use std::time::Duration;
        let reads = |secs| elapsed(Duration::from_secs(secs));
        assert_eq!([reads(0), reads(8), reads(83)], ["0s", "8s", "1m 23s"]);
        assert_eq!(reads(3_720), "1h 2m");
    }

    /// `sent_hello`, its session started and its turn running.
    fn running_hello() -> App {
        let (mut app, intended) = sent_hello();
        let turn = crate::testing::request_of(&crate::testing::sent(&intended));
        let tab = app.tabs[0].id;
        let session = "s1".to_string();
        app.apply(Update::Started {
            tab,
            session: session.clone(),
        });
        app.apply(Update::Turn { session, turn });
        app
    }

    #[test]
    fn the_thinking_row_counts_up_from_the_send() {
        use std::time::Duration;
        let mut app = running_hello();
        let since = app.tabs[0].since.expect("the send started the clock");
        app.tick(since + Duration::from_secs(83));
        let counted = Some(("⣯ Thinking  1m 23s".to_string(), Tone::Label));
        assert_eq!(last_row(&app), counted);
        assert!(
            app.tick_every().is_some(),
            "a followed turn redraws while it runs"
        );
    }

    #[test]
    fn the_deadline_stops_the_thinking_row_of_a_send_with_no_reply() {
        let (mut app, _intended) = sent_hello();
        app.tick(std::time::Instant::now() + crate::app::sent::SEND_DEADLINE);
        assert_eq!(last_row(&app), lines_end(&app));
        assert!(app.tick_every().is_none());
    }

    #[test]
    fn the_deadline_keeps_a_running_turn_thinking() {
        let mut app = running_hello();
        app.compose(0, "more".to_string(), Vec::new(), false);
        app.tick(std::time::Instant::now() + crate::app::sent::SEND_DEADLINE);
        assert!(app.thinking(), "the first turn still runs");
    }

    #[test]
    fn a_sent_turn_shows_thinking_until_it_ends() {
        let (mut app, intended) = sent_hello();
        let turn = crate::testing::request_of(&crate::testing::sent(&intended));
        assert_eq!(
            last_row(&app),
            thinking(),
            "from enter, before the runtime answers"
        );

        let tab = app.tabs[0].id;
        app.apply(Update::Started {
            tab,
            session: "s1".to_string(),
        });
        app.apply(Update::Turn {
            session: "s1".to_string(),
            turn: turn.clone(),
        });
        assert_eq!(last_row(&app), thinking());

        app.apply(Update::TurnEnded {
            session: "s1".to_string(),
            turn,
        });
        assert_eq!(last_row(&app), lines_end(&app));
    }

    #[test]
    fn a_refused_send_stops_thinking() {
        let (mut app, intended) = sent_hello();
        let request = crate::testing::request_of(&crate::testing::sent(&intended));
        let tab = app.tabs[0].id;
        app.apply(Update::StartFailed {
            tab,
            message: "turn/start: the session is busy".to_string(),
            request: Some(request),
        });
        assert_eq!(last_row(&app), lines_end(&app));
    }

    #[test]
    fn a_prompt_shows_instead_of_thinking() {
        let (mut app, _intended) = sent_hello();
        let tab = app.tabs[0].id;
        app.apply(Update::Started {
            tab,
            session: "s1".to_string(),
        });
        app.apply(Update::Prompts {
            session: "s1".to_string(),
            prompts: vec![prompt("i1", Answer::Ack, true)],
        });
        let rows = app.conversation_rows(80);
        assert!(!rows.contains(&thinking().unwrap()), "{rows:?}");
        assert!(
            app.tick_every().is_none(),
            "nothing on screen counts while a prompt waits"
        );
    }

    #[test]
    fn an_ack_prompt_is_acknowledged_by_1_or_enter() {
        for keys in ["1", "enter"] {
            let (mut app, intended) = showing(Vim, vec![prompt("i1", Answer::Ack, true)]);
            press(&mut app, keys);
            assert_eq!(sent(&intended), [dismissed("i1")], "{keys}");
            assert_eq!(app.notice.as_deref(), Some("acknowledged"), "{keys}");
        }

        let (mut app, intended) = showing(Emacs, vec![prompt("i1", Answer::Ack, true)]);
        press(&mut app, "enter");
        assert_eq!(sent(&intended), [dismissed("i1")]);
        assert_eq!(app.notice.as_deref(), Some("acknowledged"));
        type_text(&mut app, "hi");
        press(&mut app, "enter");
        assert!(
            sent(&intended).is_empty(),
            "enter in the box answers no prompt"
        );
    }

    #[test]
    fn a_typed_reply_goes_to_the_prompt_not_a_turn() {
        for set in [Regular, Vim, Emacs] {
            let question = prompt("q1", choose(&["yes", "no"], true, false), false);
            let (mut app, intended) = showing(set, vec![question]);
            assert!(find(&screen(&app), "answer the prompt above").is_some());
            assert!(find(&screen(&app), "3 type your own answer").is_some());
            press(&mut app, "3");
            match set {
                Vim => assert_eq!(app.mode, Mode::Input),
                Regular | Emacs => assert_eq!(app.notice.as_deref(), Some("type your reply")),
            }
            type_text(&mut app, "1");
            press(&mut app, "enter");
            let reply = Intent::Reply {
                item: "q1".to_string(),
                text: "1".to_string(),
                picks: Vec::new(),
            };
            assert_eq!(sent(&intended), [reply], "{set:?}");
            assert!(app.tabs[0].input.is_empty());
        }
    }

    /// `showing(set, prompts)` with subagent `researcher`, on session `c1`, open in the sidebar.
    fn beside(set: KeySet, prompts: Vec<Prompt>) -> (App, Receiver<Intent>) {
        beside_in(set, (132, 36), prompts)
    }

    /// `beside` in a window of `size`.
    fn beside_in(set: KeySet, size: (u16, u16), prompts: Vec<Prompt>) -> (App, Receiver<Intent>) {
        let (mut app, intended) = showing(set, prompts);
        app.handle(Event::Resize(size.0, size.1));
        let researcher = Running {
            name: "researcher".to_string(),
            job: "look".to_string(),
            status: "working".to_string(),
            state: RunState::Working,
            opens: Opens::Agent("c1".to_string()),
        };
        app.apply(Update::Running {
            session: "s1".to_string(),
            rows: vec![researcher],
        });
        click_text(&mut app, "researcher  look");
        drain(&intended);
        (app, intended)
    }

    fn asked(session: &str, prompts: Vec<Prompt>) -> Update {
        Update::Prompts {
            session: session.to_string(),
            prompts,
        }
    }

    fn reply(item: &str) -> Intent {
        Intent::Reply {
            item: item.to_string(),
            text: "ok".to_string(),
            picks: Vec::new(),
        }
    }

    /// The question sits at the top of the sidebar. A mailbox reply is not a turn, so the box
    /// answers it on the subagent's session, as it answers the tab's own. Enter in the box
    /// answers no prompt; one that needs no words is answered from its panel.
    #[test]
    fn the_box_answers_the_shown_subagents_question() {
        for (set, typing, ack) in [
            (Regular, "", "f6 1"),
            (Vim, "i", "esc ctrl-w l 1"),
            (Emacs, "", "ctrl-x o 1"),
        ] {
            let (mut app, intended) = beside(set, Vec::new());
            app.apply(Update::Opened {
                session: "c1".to_string(),
                lines: numbered(40),
            });
            app.apply(asked("c1", vec![prompt("q1", Answer::Reply, true)]));
            let pane = right_pane(&app);
            let row = |text| find(&pane, text).map(|(row, _)| row);
            assert_eq!(row("q1 title"), Some(4), "{set:?}: {pane:#?}");
            assert!(row("message 39").is_some(), "{set:?}: {pane:#?}");
            let s = screen(&app);
            assert!(
                find(&s, "answer researcher's question").is_some(),
                "{set:?}"
            );

            press(&mut app, typing);
            type_text(&mut app, "ok");
            press(&mut app, "enter");
            assert_eq!(sent(&intended), [reply("q1")], "{set:?}");

            app.apply(asked("c1", vec![prompt("a1", Answer::Ack, true)]));
            press(&mut app, "enter");
            assert!(sent(&intended).is_empty(), "{set:?}: enter in the box");
            press(&mut app, ack);
            assert_eq!(sent(&intended), [dismissed("a1")], "{set:?}");
        }
    }

    /// The sidebar that shows the question takes the keys its status row names: a digit, and
    /// not enter, which it names only to send ticks.
    #[test]
    fn the_sidebar_takes_the_keys_of_its_subagents_question() {
        for set in [Regular, Vim, Emacs] {
            let (mut app, intended) = beside(set, Vec::new());
            app.apply(asked("c1", vec![prompt("a1", Answer::Ack, true)]));
            assert_eq!(app.focus, Pane::Sidebar, "{set:?}");
            let s = screen(&app);
            let status = &s[s.len() - 2];
            assert!(
                status.contains("1 ok") && !status.contains("enter"),
                "{status}"
            );
            press(&mut app, "enter");
            assert!(
                sent(&intended).is_empty(),
                "{set:?}: enter is not on its row"
            );
            press(&mut app, "1");
            assert_eq!(sent(&intended), [dismissed("a1")], "{set:?}");
        }
    }

    /// Vim's running rows have the keys, so a digit there answers no panel.
    #[test]
    fn a_digit_in_the_running_rows_answers_nothing() {
        let gate = Prompt {
            kind: "gate".to_string(),
            ..prompt("g1", Answer::Ack, true)
        };
        let (mut app, intended) = showing(Vim, vec![gate]);
        app.apply(Update::Running {
            session: "s1".to_string(),
            rows: crate::sample::running(),
        });
        press(&mut app, "i esc j");
        assert!(app.in_running() && app.focus == Pane::Agent);
        press(&mut app, "1");
        assert!(sent(&intended).is_empty());
    }

    /// Enter sends what is ticked where several are sent together, and never picks unseen.
    #[test]
    fn enter_sends_the_ticks_of_a_subagents_question() {
        let options = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let several = Answer::Choose {
            options: options.clone(),
            multi_select: true,
            free_text: false,
            skip: false,
        };
        for set in [Regular, Vim, Emacs] {
            let (mut app, intended) = beside(set, Vec::new());
            app.apply(asked("c1", vec![prompt("q1", several.clone(), true)]));
            assert!(find(&screen(&app), "enter send").is_some(), "{set:?}");
            press(&mut app, "enter");
            assert!(sent(&intended).is_empty(), "{set:?}");
            assert_eq!(app.notice.as_deref(), Some("pick at least one option"));
            press(&mut app, "1 3 enter");
            let picked = Intent::Reply {
                item: "q1".to_string(),
                text: String::new(),
                picks: vec![0, 2],
            };
            assert_eq!(sent(&intended), [picked], "{set:?}");

            app.apply(asked(
                "c1",
                vec![prompt("q2", choose(&["a", "b"], false, false), true)],
            ));
            press(&mut app, "enter");
            assert!(
                sent(&intended).is_empty(),
                "{set:?}: no option picked unseen"
            );
        }
    }

    #[test]
    fn a_digit_picks_a_subagents_question_that_takes_its_own_words() {
        let (mut app, intended) = beside(Regular, Vec::new());
        let question = choose(&["a", "b"], true, false);
        app.apply(asked("c1", vec![prompt("q1", question, true)]));
        press(&mut app, "2");
        let picked = Intent::Reply {
            item: "q1".to_string(),
            text: String::new(),
            picks: vec![1],
        };
        assert_eq!(sent(&intended), [picked]);
    }

    #[test]
    fn d_on_a_subagents_question_that_must_be_answered_says_so() {
        let (mut app, intended) = beside(Vim, Vec::new());
        app.apply(asked("c1", vec![prompt("a1", Answer::Ack, false)]));
        press(&mut app, "d");
        assert_eq!(app.notice.as_deref(), Some(super::MUST_ANSWER));
        assert!(sent(&intended).is_empty());
    }

    #[test]
    fn brackets_on_a_subagents_question_toggle_no_pane() {
        for set in [Regular, Emacs] {
            let (mut app, _) = beside(set, Vec::new());
            app.apply(asked("c1", vec![prompt("a1", Answer::Ack, true)]));
            let wanted = (app.tabs[0].sidebar, app.sessions_wanted);
            press(&mut app, "] [");
            assert_eq!(
                (app.tabs[0].sidebar, app.sessions_wanted),
                wanted,
                "{set:?}"
            );
        }
    }

    #[test]
    fn the_tabs_own_prompt_comes_before_its_subagents() {
        let (mut app, intended) = beside(Vim, vec![prompt("q0", Answer::Reply, true)]);
        app.apply(asked("c1", vec![prompt("q1", Answer::Reply, true)]));
        assert!(find(&screen(&app), "answer the prompt above").is_some());
        press(&mut app, "i");
        type_text(&mut app, "ok");
        press(&mut app, "enter");
        assert_eq!(sent(&intended), [reply("q0")]);

        app.apply(asked("s1", Vec::new()));
        assert!(find(&screen(&app), "answer researcher's question").is_some());
        type_text(&mut app, "ok");
        press(&mut app, "enter");
        assert_eq!(sent(&intended), [reply("q1")]);
    }

    /// The turn `text` starts on the tab's own session.
    fn sent_to_the_tab(app: &App, text: &str, sends: &[Intent]) -> Intent {
        Intent::Send {
            tab: app.tabs[0].id,
            session: Some("s1".to_string()),
            agent: "Engineer".to_string(),
            text: text.to_string(),
            request: crate::testing::request_of(sends),
            images: Vec::new(),
            steer: false,
        }
    }

    #[test]
    fn the_box_messages_the_parent_once_the_sidebar_moves_on() {
        let (mut app, intended) = beside(Regular, Vec::new());
        app.agents = crate::sample::agents();
        app.apply(asked("c1", vec![prompt("q1", Answer::Reply, true)]));
        type_text(&mut app, "/diff");
        press(&mut app, "enter");
        assert!(find(&screen(&app), "Message Engineer").is_some());
        type_text(&mut app, "hi");
        press(&mut app, "enter");
        let sends = sent(&intended);
        assert_eq!(sends, [sent_to_the_tab(&app, "hi", &sends)]);
    }

    /// Hidden, the subagent's prompt is answered by nothing; shown again, it is back.
    #[test]
    fn a_hidden_subagent_leaves_the_box_to_the_parent() {
        for (set, hide, show, ok) in [
            (Regular, "ctrl-r", "ctrl-r", "enter"),
            (Emacs, "ctrl-x ]", "ctrl-x ]", "enter"),
            (Vim, "]", "esc ]", "enter"),
            (Vim, "ctrl-w q", "esc ]", "enter"),
        ] {
            let (mut app, intended) = beside(set, Vec::new());
            app.agents = crate::sample::agents();
            app.apply(asked("c1", vec![prompt("g1", Answer::Ack, true)]));
            press(&mut app, hide);
            assert!(right_pane(&app).is_empty(), "{set:?} {hide}");
            assert!(find(&screen(&app), "Message Engineer").is_some(), "{hide}");
            press(&mut app, ok);
            assert!(
                sent(&intended).is_empty(),
                "{set:?} {hide}: not answered blind"
            );
            press(&mut app, if set == Vim { "i" } else { "" });
            type_text(&mut app, "hi");
            press(&mut app, "enter");
            let sends = sent(&intended);
            assert_eq!(sends, [sent_to_the_tab(&app, "hi", &sends)], "{hide}");

            press(&mut app, show);
            let pane = right_pane(&app);
            assert!(
                find(&pane, "g1 title").is_some(),
                "{set:?} {hide}: {pane:#?}"
            );
        }
    }

    /// A resize that takes the subagent off screen leaves the box to the parent.
    #[test]
    fn a_resize_off_screen_leaves_the_box_to_the_parent() {
        let (mut app, intended) = beside(Regular, Vec::new());
        app.apply(asked("c1", vec![prompt("g1", Answer::Ack, true)]));
        app.handle(Event::Resize(70, 24));
        assert!(app.layers.is_empty());
        press(&mut app, "enter");
        assert!(sent(&intended).is_empty(), "narrowed");

        let (mut app, _) = beside_in(Regular, (70, 24), Vec::new());
        app.apply(asked("c1", vec![prompt("q1", Answer::Reply, true)]));
        app.handle(Event::Resize(132, 36));
        assert!(app.layers.is_empty() && right_pane(&app).is_empty());
        assert!(find(&screen(&app), "Message Engineer").is_some(), "widened");
    }

    /// The layer takes only the keys it draws, as its status row names them: digits and enter
    /// for a prompt that needs no text, none for one that does. Closed, it leaves the box to the
    /// parent.
    #[test]
    fn the_narrow_layer_answers_with_the_keys_it_draws() {
        for set in [Regular, Vim, Emacs] {
            let (mut app, intended) = beside_in(set, (70, 24), Vec::new());
            assert_eq!(kinds(&app), [LayerKind::Sidebar], "{set:?}");
            app.apply(asked("c1", vec![prompt("g1", Answer::Ack, true)]));
            let s = screen(&app);
            assert!(find(&s, "1 ok").is_some(), "{set:?}: {s:#?}");
            assert!(find(&s, "1/enter ok").is_some(), "{set:?}: {s:#?}");
            press(&mut app, "d");
            assert!(sent(&intended).is_empty(), "{set:?} d");
            for keys in ["enter", "1"] {
                press(&mut app, keys);
                assert_eq!(sent(&intended), [dismissed("g1")], "{set:?} {keys}");
            }

            app.apply(asked("c1", vec![prompt("d1", document(), true)]));
            press(&mut app, "enter");
            assert_eq!(app.take_clipboard().as_deref(), Some("key:1"), "{set:?}");

            app.apply(asked("c1", vec![prompt("q1", Answer::Reply, true)]));
            let s = screen(&app);
            assert!(find(&s, "too narrow to answer here").is_some(), "{set:?}");
            assert_eq!(find(&s, "type your answer"), None, "{set:?}");
            assert_eq!(find(&s, "dismiss"), None, "{set:?}");
            press(&mut app, "enter d 1");
            assert!(sent(&intended).is_empty(), "{set:?}");

            press(&mut app, if set == Emacs { "ctrl-g" } else { "esc" });
            assert!(app.layers.is_empty(), "{set:?}");
            assert!(find(&screen(&app), "Message Engineer").is_some(), "{set:?}");
            app.apply(asked("c1", vec![prompt("g2", Answer::Ack, true)]));
            press(&mut app, "1 enter");
            assert!(sent(&intended).is_empty(), "{set:?}: not answered blind");
        }
    }

    /// While the tab's own prompt waits, the subagent's draws no keys and none act on it, so
    /// typed text messages the tab as its box says.
    #[test]
    fn the_tabs_own_prompt_silences_the_subagents_keys() {
        for (set, keys) in [(Regular, "enter"), (Vim, "1 enter d"), (Emacs, "enter")] {
            let (mut app, intended) = beside(set, vec![prompt("p0", Answer::Ack, true)]);
            app.agents = crate::sample::agents();
            app.apply(asked("c1", vec![prompt("q1", Answer::Reply, true)]));
            let pane = right_pane(&app);
            let first = "answer Engineer's prompt first";
            assert!(shows_words(&pane, first), "{set:?}: {pane:#?}");
            assert_eq!(find(&pane, "type your answer"), None, "{set:?}");
            assert!(find(&screen(&app), "Message Engineer").is_some(), "{set:?}");
            assert_eq!(app.focus, Pane::Sidebar, "{set:?}");
            press(&mut app, keys);
            assert!(sent(&intended).is_empty(), "{set:?}");
            press(&mut app, if set == Vim { "i" } else { "" });
            type_text(&mut app, "use option b");
            press(&mut app, "enter");
            let sends = sent(&intended);
            let send = sent_to_the_tab(&app, "use option b", &sends);
            assert_eq!(sends, [send], "{set:?}");

            let (mut app, intended) =
                beside_in(set, (70, 24), vec![prompt("p0", Answer::Ack, true)]);
            app.apply(asked("c1", vec![prompt("g1", Answer::Ack, true)]));
            assert!(find(&screen(&app), first).is_some(), "{set:?}");
            press(&mut app, "enter d");
            assert!(sent(&intended).is_empty(), "{set:?}: the layer");
        }
    }

    #[test]
    fn opening_a_tab_again_resets_its_prompts() {
        let (mut app, _) = showing(Vim, vec![prompt("i1", Answer::Ack, true)]);
        app.apply(Update::Opened {
            session: "s1".to_string(),
            lines: numbered(2),
        });
        assert!(
            app.tabs[0].prompts.is_empty(),
            "the source tells them again"
        );
    }

    #[test]
    fn a_documents_key_is_copied() {
        for (set, keys) in [(Vim, "1"), (Vim, "enter"), (Emacs, "enter")] {
            let (mut app, intended) = showing(set, vec![prompt("d1", document(), true)]);
            press(&mut app, keys);
            assert_eq!(app.take_clipboard().as_deref(), Some("key:1"), "{keys}");
            assert_eq!(app.take_clipboard(), None, "once");
            assert_eq!(app.notice.as_deref(), Some("copied the item key key:1"));
            assert!(sent(&intended).is_empty());
        }
    }

    #[test]
    fn a_choice_lists_its_options_then_its_words() {
        let choice = Prompt {
            summary: Some("Which channel ships?\nstable ships today".to_string()),
            ..prompt("q1", choose(&["stable", "beta"], true, true), false)
        };
        let (app, _) = showing(Vim, vec![choice, prompt("q2", Answer::Ack, true)]);
        let row = |text: &str| (text.to_string(), Tone::Plain);
        let choice = |text: &str| (text.to_string(), String::new());
        assert_eq!(
            panel(&app),
            Panel {
                title: "q1 title".to_string(),
                meta: String::new(),
                right: "1 more waiting".to_string(),
                body: vec![row("Which channel ships?"), row("stable ships today")],
                choices: vec![
                    choice("stable"),
                    choice("beta"),
                    choice("type your own answer"),
                    choice("skip"),
                ],
                selected: 0,
                scroll: 0,
            }
        );

        let table = [
            (Answer::Ack, vec!["ok"]),
            (Answer::Reply, vec!["type your answer"]),
            (choose(&["a", "b", "c"], false, false), vec!["a", "b", "c"]),
            (choose(&[], true, false), vec!["type your answer"]),
            (choose(&["a"], false, true), vec!["a", "skip"]),
            (document(), vec!["copy the key"]),
        ];
        for (answer, want) in table {
            let (app, _) = showing(Vim, vec![prompt("p1", answer.clone(), true)]);
            assert_eq!(labels(&app), want, "{answer:?}");
        }
        let (app, _) = showing(Vim, vec![prompt("p1", document(), true)]);
        let shown = panel(&app);
        assert_eq!(shown.choices[0].1, "key:1", "the key it copies");
        let body = ("answer with a Review document".to_string(), Tone::Secondary);
        assert_eq!(shown.body, [body]);
    }

    /// `d`, `o`, `[` and `]` act where the status row names them, and elsewhere type.
    #[test]
    fn panel_letters_the_status_row_does_not_name_type() {
        let question = prompt("q1", choose(&["yes", "no"], true, false), false);
        let (mut app, intended) = showing(Regular, vec![question]);
        assert_eq!(app.focus, Pane::Panel);
        type_text(&mut app, "do both");
        assert_eq!(app.tabs[0].input.text(), "do both");
        press(&mut app, "enter");
        let answer = Intent::Reply {
            item: "q1".to_string(),
            text: "do both".to_string(),
            picks: Vec::new(),
        };
        assert_eq!(sent(&intended), [answer]);
    }

    /// A question that may be skipped and has no options is a choice: its words, or a skip.
    #[test]
    fn a_question_without_options_skips_by_its_digit() {
        for set in [Regular, Emacs] {
            let (mut app, intended) =
                showing(set, vec![prompt("p1", choose(&[], true, true), true)]);
            assert!(find(&screen(&app), "2 skip").is_some(), "{set:?}");
            press(&mut app, "2");
            let skipped = Intent::Reply {
                item: "p1".to_string(),
                text: "skip".to_string(),
                picks: Vec::new(),
            };
            assert_eq!(sent(&intended), [skipped], "{set:?}");
        }
    }

    /// The message box answers no prompt by enter alone; an answer started in it still sends.
    #[test]
    fn enter_in_the_box_answers_no_prompt() {
        for set in [Regular, Vim, Emacs] {
            let gate = Prompt {
                kind: "gate".to_string(),
                ..prompt("g1", Answer::Ack, false)
            };
            let (mut app, intended) = showing(set, vec![gate]);
            press(&mut app, "esc");
            assert_eq!(app.focus, Pane::Agent, "{set:?}");
            press(&mut app, "enter");
            assert!(sent(&intended).is_empty(), "{set:?}: no allow by enter");

            let question = prompt("q1", choose(&["yes", "no"], true, false), false);
            let (mut app, intended) = showing(set, vec![question]);
            press(&mut app, "3");
            type_text(&mut app, "ok");
            press(&mut app, "enter");
            assert_eq!(sent(&intended), [reply("q1")], "{set:?}");
        }
    }

    /// A panel whose body fits leaves the page keys to the conversation.
    #[test]
    fn page_keys_page_the_conversation_past_a_panel_that_fits() {
        for set in [Regular, Vim, Emacs] {
            let (mut app, _) = showing(set, vec![prompt("g1", Answer::Ack, true)]);
            app.tabs[0].lines = numbered(80);
            assert_eq!(app.focus, Pane::Panel, "{set:?}");
            press(&mut app, "pgup");
            assert!(app.tabs[0].scroll > 0, "{set:?}");
        }
    }

    #[test]
    fn a_skip_choice_sends_skip() {
        let (mut app, intended) =
            showing(Vim, vec![prompt("p1", choose(&["a"], false, true), false)]);
        press(&mut app, "2");
        let skipped = Intent::Reply {
            item: "p1".to_string(),
            text: "skip".to_string(),
            picks: Vec::new(),
        };
        assert_eq!(sent(&intended), [skipped]);
    }

    #[test]
    fn a_document_with_no_collection_names_none() {
        let unnamed = Answer::Document {
            collection: String::new(),
            key: "key:1".to_string(),
        };
        let (app, _) = showing(Vim, vec![prompt("d1", unnamed, true)]);
        let body = ("answer with a document".to_string(), Tone::Secondary);
        assert_eq!(panel(&app).body, [body]);
    }

    #[test]
    fn n_still_moves_a_committed_search() {
        let (mut app, intended) = showing(Vim, vec![prompt("r1", Answer::Reply, true)]);
        press(&mut app, "/");
        type_text(&mut app, "message");
        press(&mut app, "enter");
        let current = |app: &App| app.search.as_ref().map(|search| search.current);
        let before = current(&app);
        press(&mut app, "n");
        assert_ne!(current(&app), before);
        assert!(sent(&intended).is_empty());
        assert_eq!(app.notice, None);
    }

    #[test]
    fn there_is_no_always() {
        let (mut app, intended) = showing(Vim, vec![prompt("g1", Answer::Ack, true)]);
        press(&mut app, "a");
        assert!(sent(&intended).is_empty());
        assert_eq!(app.notice, None);
        assert_eq!(app.tabs[0].prompts.len(), 1);
    }

    fn approval(item: &str, always: Option<&str>, diff: bool) -> Prompt {
        Prompt {
            kind: "approval".to_string(),
            title: "Edit /srv/notes.txt?".to_string(),
            ..prompt(
                item,
                Answer::Approve {
                    tool: Some("t1".to_string()),
                    always: always.map(str::to_string),
                    diff,
                },
                false,
            )
        }
    }

    fn approve(item: &str, choice: ApprovalChoice) -> Intent {
        Intent::Approve {
            item: item.to_string(),
            choice,
        }
    }

    const COVERS: &str = "always: this agent may run this exact command for /srv";

    #[test]
    fn an_approval_is_allowed_always_allowed_or_denied_per_key_set() {
        for set in [Regular, Vim, Emacs] {
            for (key, choice) in [
                ("1", ApprovalChoice::Allow),
                ("2", ApprovalChoice::Always),
                ("3", ApprovalChoice::Deny),
            ] {
                let (mut app, intended) = showing(set, vec![approval("a1", Some(COVERS), false)]);
                assert_eq!(labels(&app), ["allow", COVERS, "deny"]);
                app.focus = Pane::Panel;
                press(&mut app, key);
                assert_eq!(sent(&intended), [approve("a1", choice)], "{set:?} {key}");
            }
        }
    }

    /// A file change's answer is never remembered, so 2 says so and 3 still denies.
    #[test]
    fn a_file_changes_always_is_not_offered_and_says_why() {
        for set in [Regular, Vim, Emacs] {
            let (mut app, intended) = showing(set, vec![approval("a1", None, true)]);
            let not_offered = "always: not offered, each file change is approved on its own";
            assert_eq!(labels(&app), ["allow", not_offered, "deny"]);
            app.focus = Pane::Panel;
            press(&mut app, "2");
            assert!(sent(&intended).is_empty(), "{set:?}");
            let said = "each file change is approved on its own: allow it or deny it";
            assert_eq!(app.notice.as_deref(), Some(said));
            press(&mut app, "3");
            assert_eq!(sent(&intended), [approve("a1", ApprovalChoice::Deny)]);
        }
    }

    #[test]
    fn d_shows_and_hides_the_whole_diff_per_key_set() {
        for set in [Regular, Vim, Emacs] {
            let (mut app, intended) = showing(set, vec![approval("a1", None, true)]);
            app.focus = Pane::Panel;
            let s = screen(&app);
            assert!(s[s.len() - 2].contains("d full diff"), "{set:?}: {s:#?}");
            press(&mut app, "d");
            let read = Intent::ReadApprovalDiff {
                item: "a1".to_string(),
            };
            assert_eq!(sent(&intended), [read], "{set:?}");
            app.apply(Update::ApprovalDiff {
                item: "a1".to_string(),
                diff: Ok("@@ line 1\n-    1 | a\n+    1 | b".to_string()),
            });
            let shown = [
                ("@@ line 1".to_string(), Tone::Label),
                ("-    1 | a".to_string(), Tone::Del),
                ("+    1 | b".to_string(), Tone::Add),
            ];
            assert_eq!(panel(&app).body, shown, "{set:?}");
            press(&mut app, "d");
            assert!(panel(&app).body.is_empty(), "{set:?}");
            assert!(sent(&intended).is_empty(), "hiding reads nothing");
        }
    }

    #[test]
    fn a_long_diff_scrolls_in_the_panel_and_an_unread_one_says_why() {
        let (mut app, _intended) = showing(Vim, vec![approval("a1", None, true)]);
        app.focus = Pane::Panel;
        press(&mut app, "d");
        let lines: Vec<String> = (1..=80).map(|n| format!("+{n:>5} | line {n}")).collect();
        app.apply(Update::ApprovalDiff {
            item: "a1".to_string(),
            diff: Ok(lines.join("\n")),
        });
        assert!(find(&screen(&app), "| line 80").is_none());
        for _ in 0..10 {
            press(&mut app, "pgdn");
        }
        let s = screen(&app);
        assert!(find(&s, "| line 80").is_some(), "{s:#?}");
        assert!(find(&s, "3 deny").is_some(), "the choices stay: {s:#?}");

        press(&mut app, "d d");
        app.apply(Update::ApprovalDiff {
            item: "a1".to_string(),
            diff: Err("no diff to show: gone".to_string()),
        });
        let said = [("no diff to show: gone".to_string(), Tone::Warn)];
        assert_eq!(panel(&app).body, said);
    }

    #[test]
    fn a_command_has_no_diff_to_read() {
        let (mut app, intended) = showing(Vim, vec![approval("a1", Some(COVERS), false)]);
        app.focus = Pane::Panel;
        let s = screen(&app);
        assert!(!s[s.len() - 2].contains("full diff"), "{s:#?}");
        press(&mut app, "d");
        assert!(sent(&intended).is_empty());
    }

    #[test]
    fn the_call_an_approval_waits_on_reads_waiting_for_you() {
        let running = |item: &str, verb: &str| {
            crate::app::transcript::Tool {
                verb: verb.to_string(),
                subject: "notes.txt".to_string(),
                state: ToolState::Running,
                since: None,
                reason: None,
            }
            .line(Some(item.to_string()))
        };
        let (mut app, _intended) = showing(Vim, Vec::new());
        for line in [running("t1/0", "edit"), running("t10/0", "edit")] {
            let session = "s1".to_string();
            app.apply(Update::Item { session, line });
        }
        let ends = |app: &App| {
            let rows = app.conversation_rows(60).into_iter();
            let rows = rows.filter(|(row, _)| row.contains("notes.txt"));
            rows.map(|(row, _)| row).collect::<Vec<_>>()
        };
        let ask = |prompts| Update::Prompts {
            session: "s1".to_string(),
            prompts,
        };
        app.apply(ask(vec![approval("a1", None, true)]));
        let waits = "! edit  notes.txt                            waiting for you";
        let runs = "… edit  notes.txt";
        assert_eq!(ends(&app), [waits, runs]);
        app.apply(Update::Item {
            session: "s1".to_string(),
            line: running("t1/0", "edit"),
        });
        assert_eq!(ends(&app), [waits, runs], "a row told again still waits");
        app.apply(ask(Vec::new()));
        assert_eq!(ends(&app), [runs, runs], "answered, it runs");
    }
}
