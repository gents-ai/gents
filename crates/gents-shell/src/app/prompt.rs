use std::time::{Duration, Instant};

use ratatui::layout::Rect;

use super::bang::SHELL_PLACEHOLDER;
use super::changes::diff_rows;
use super::links;
use super::markdown::Look;
use super::picks::DiffRead;
use super::transcript::{clip, elapsed, ChatLine, MarkedRows, Tab, ToolState};
use super::{App, Mode, Pane};
use crate::draw::panel::{self, Panel};
use crate::draw::spinner::{self, ELAPSED_AFTER, FILL_EVERY, SPIN_EVERY};
use crate::keys::KeySet;
use crate::sample::{RunState, Running, Tone};
use crate::source::{Answer, ApprovalChoice, Connection, Intent, Prompt};

/// The second choice of an approval whose answer is never remembered: it keeps its place, so 3
/// always denies.
const NO_ALWAYS: &str = "always: not offered, each file change is approved on its own";
const NO_ALWAYS_NOTICE: &str = "each file change is approved on its own: allow it or deny it";
/// The message box while no agent can run: enter opens Setup.
const NO_AGENT: &str = "No agent can answer yet. Press enter to connect a model.";
/// The message box on a new tab.
const WELCOME: &str = "What should we work on?";

/// Lean `ClientShell.ApprovalKeyGuard.PromptRenderMatch`: relationship between
/// the approval prompt last rendered on screen and the currently active prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptRenderMatch {
    NoActivePrompt,
    Unrendered,
    SamePrompt,
    DifferentPrompt,
}

/// Lean `ClientShell.ApprovalKeyGuard.KeyDecision`: pure decision for an
/// approval shortcut keypress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyDecision {
    Authorize,
    DropUntilRedraw,
}

/// Lean `ClientShell.ApprovalKeyGuard.decideApprovalKey`.
pub const fn decide_approval_key(render_match: PromptRenderMatch) -> KeyDecision {
    match render_match {
        PromptRenderMatch::SamePrompt => KeyDecision::Authorize,
        PromptRenderMatch::NoActivePrompt
        | PromptRenderMatch::Unrendered
        | PromptRenderMatch::DifferentPrompt => KeyDecision::DropUntilRedraw,
    }
}

/// What picking a choice does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Choice {
    /// A tool approval's answer.
    Approve(ApprovalChoice),
    Option(usize),
    /// The message box takes the answer.
    Words,
    Skip,
}

/// `prompt`'s choices in order, each with what the status row calls it.
pub(crate) fn choices(prompt: &Prompt) -> Vec<(Choice, &'static str)> {
    let (options, free_text, skip) = match &prompt.answer {
        Answer::Approve { .. } => {
            return vec![
                (Choice::Approve(ApprovalChoice::Allow), "allow"),
                (Choice::Approve(ApprovalChoice::Always), "always"),
                (Choice::Approve(ApprovalChoice::Deny), "deny"),
            ];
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

/// Whether the box's text answers `prompt`.
pub(super) fn typed(prompt: &Prompt) -> bool {
    matches!(prompt.answer, Answer::Choose { .. })
}

/// Whether `prompt` has nothing to pick, so it is answered in words: a question with no options
/// and no skip.
fn takes_words(prompt: &Prompt) -> bool {
    match &prompt.answer {
        Answer::Choose { options, skip, .. } => options.is_empty() && !skip,
        Answer::Approve { .. } => false,
    }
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

/// What an approval's "always" covers, where it is offered.
fn always(prompt: &Prompt) -> Option<&str> {
    match &prompt.answer {
        Answer::Approve { always, .. } => always.as_deref(),
        Answer::Choose { .. } => None,
    }
}

fn has_diff(prompt: &Prompt) -> bool {
    matches!(prompt.answer, Answer::Approve { diff: true, .. })
}

impl App {
    /// Prompts for the active conversation: the active tab's own approvals,
    /// falling back to unclaimed (unscoped or closed-session) home approvals.
    pub(crate) fn active_prompts(&self) -> &[Prompt] {
        let own = &self.tabs[self.active].prompts;
        if own.is_empty() {
            &self.global_prompts
        } else {
            own
        }
    }

    /// Whether the conversation shows a panel, which `Pane::Panel` focuses.
    pub(crate) fn panel_shown(&self) -> bool {
        !self.active_prompts().is_empty()
    }

    /// The panel the conversation shows: the active tab's first approval prompt,
    /// or the first unclaimed global approval prompt.
    pub(crate) fn shown_panel(&self) -> Option<Panel> {
        let prompts = self.active_prompts();
        Some(waiting(self.panel(prompts.first()?), prompts.len()))
    }

    /// `prompt` as a panel: its summary, any diff, then its choices.
    pub(super) fn panel(&self, prompt: &Prompt) -> Panel {
        let picks = self.picks_of(&prompt.item);
        let summary = prompt.summary.iter().flat_map(|summary| summary.lines());
        let mut body: Vec<(String, Tone)> = summary
            .map(|line| (line.to_string(), Tone::Plain))
            .collect();
        let options = match &prompt.answer {
            Answer::Choose { options, .. } => options.as_slice(),
            Answer::Approve { .. } => &[][..],
        };
        match &picks.diff {
            DiffRead::Hidden => {}
            DiffRead::Reading => body.push(("reading the diff".to_string(), Tone::Label)),
            DiffRead::Read(Ok(diff)) => body.extend(diff_rows(diff)),
            DiffRead::Read(Err(why)) => body.push((why.clone(), Tone::Warn)),
        }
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
                Choice::Approve(_) | Choice::Words | Choice::Skip => {
                    (word.to_string(), String::new())
                }
            });
        Panel {
            title: prompt.title.clone(),
            meta: String::new(),
            right: String::new(),
            body,
            choices: choices.collect(),
            selected: picks.selected,
            scroll: picks.scroll,
        }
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
                marks.push(links::column_marks(&shown).collect());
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
    /// it and a blank, which its conversation fills. The tab's own prompt is answered first.
    pub(crate) fn subagent_panel(&self, rows: Rect) -> (Option<Panel>, Rect) {
        let tab = &self.tabs[self.active];
        let shown = self.subagent.as_ref();
        let Some((prompt, asked)) = shown.and_then(|shown| Some((shown.prompts.first()?, shown)))
        else {
            return (None, rows);
        };
        let mut panel = waiting(self.panel(prompt), asked.prompts.len());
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

    /// What the empty box sends, within `room`.
    pub fn placeholder(&self, _room: usize) -> String {
        let tab = &self.tabs[self.active];
        if tab.shell.is_some() {
            return SHELL_PLACEHOLDER.to_string();
        }
        if self.active_prompts().first().is_some_and(typed) {
            return "answer the prompt above".to_string();
        }
        if let Some(shown) = self
            .subagent_shown()
            .filter(|shown| shown.prompts.first().is_some_and(typed))
        {
            return format!("answer {}'s question", shown.agent);
        }
        if self.no_agent().is_some() {
            return NO_AGENT.to_string();
        }
        if tab.welcome && tab.lines.is_empty() {
            return WELCOME.to_string();
        }
        format!("Message {}", tab.agent)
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

    /// Records the exact approval prompt identities whose choice rows were
    /// rendered on screen (Lean `ClientShell.ApprovalKeyGuard`).
    pub fn set_rendered_prompts(&mut self, prompts: Vec<String>) {
        self.rendered_prompts = prompts;
    }

    /// Renders `self` at `self.size` through `draw::paint_frame` and records
    /// the approval prompt identities whose choice rows were drawn.
    pub fn note_rendered_prompt(&mut self) {
        let drawn = crate::draw::rendered_prompts(self);
        self.set_rendered_prompts(drawn);
    }

    fn prompt_render_match(&self) -> PromptRenderMatch {
        let Some(active) = self.answered() else {
            return PromptRenderMatch::NoActivePrompt;
        };
        if self.rendered_prompts.is_empty() {
            PromptRenderMatch::Unrendered
        } else if self.rendered_prompts.iter().any(|id| id == &active.item) {
            PromptRenderMatch::SamePrompt
        } else {
            PromptRenderMatch::DifferentPrompt
        }
    }

    /// The prompt the keys answer: the focused subagent's own prompt (unless
    /// the active tab itself asks first), else the active panel's first prompt
    /// while the panel or box has the keys.
    pub(super) fn shown_prompt(&self) -> Option<&Prompt> {
        if self.subagent_has_keys() {
            if !self.tabs[self.active].prompts.is_empty() {
                return None;
            }
            return self.subagent_shown()?.prompts.first();
        }
        let keys = self.box_has_keys() || (self.layers.is_empty() && self.focus == Pane::Panel);
        self.active_prompts().first().filter(|_| keys)
    }

    /// Whether a Sidebar layer's keys answer the shown prompt: one that takes no typed text.
    pub(crate) fn layer_answers(&self) -> bool {
        self.shown_prompt().is_some_and(|prompt| !typed(prompt))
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
    /// approval while the pane has them and the tab asks nothing first.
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

    /// The prompt an answer goes to. When the right-pane subagent has focus
    /// and the active tab itself has no prompt, the subagent's own prompt
    /// answers rather than an unrelated global prompt.
    pub(crate) fn answered(&self) -> Option<&Prompt> {
        if self.subagent_has_keys() && self.tabs[self.active].prompts.is_empty() {
            if let Some(prompt) = self
                .subagent_shown()
                .and_then(|shown| shown.prompts.first())
            {
                return Some(prompt);
            }
        }
        self.active_prompts().first().or_else(|| {
            self.subagent_shown()
                .and_then(|shown| shown.prompts.first())
        })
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

    /// The message box takes the keys back.
    pub(super) fn leave_panel(&mut self) {
        self.focus_pane(Pane::Agent);
    }

    /// Choice `n`, counted from 1, becomes the selected one and is picked.
    /// Guarded by Lean `ClientShell.ApprovalKeyGuard.decideApprovalKey` so a
    /// prompt arriving or surfacing before a redraw cannot be authorized by a
    /// stale keypress.
    pub(super) fn choose(&mut self, n: usize) {
        if decide_approval_key(self.prompt_render_match()) != KeyDecision::Authorize {
            return;
        }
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
        match choice {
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
                self.clear_picks();
                self.emit(Intent::Reply {
                    item,
                    text: "skip".to_string(),
                    picks: Vec::new(),
                });
            }
            Choice::Skip => {}
        }
    }

    /// A digit picks one of the prompt's choices.
    pub(super) fn choose_digit(&mut self, digit: u8) {
        if digit != 0 {
            self.choose(usize::from(digit));
        }
    }

    /// Enter on the focused panel picks its selected choice; on an option where several are sent
    /// together it sends the ticked ones.
    pub(super) fn enter_panel(&mut self) {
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

    /// The message box takes the answer to the current question.
    fn write_answer(&mut self) {
        self.focus_pane(Pane::Agent);
        match self.keymap.set() {
            KeySet::Vim => self.mode = Mode::Input,
            KeySet::Regular | KeySet::Emacs => {
                self.notice = Some("type your reply".to_string());
            }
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

    /// Enter on the right pane's prompt sends the ticks where several are sent together, and does
    /// nothing else unless a choice is picked by digit.
    pub(super) fn enter_subagent(&mut self) {
        if self.answered().is_some_and(several) {
            self.send_ticks();
        }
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

    use crate::app::transcript::ToolState;
    use crate::app::{App, Mode, Pane};
    use crate::draw::panel::Panel;
    use crate::keys::KeySet::{self, Emacs, Regular, Vim};
    use crate::sample::{Tone, View};
    use crate::source::{Answer, ApprovalChoice, Intent, Prompt, Update};
    use crate::testing::{connected, find, numbered, press, screen, sent};

    fn prompt(item: &str, answer: Answer) -> Prompt {
        Prompt {
            item: item.to_string(),
            kind: "approval".to_string(),
            title: format!("{item} title"),
            summary: None,
            answer,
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
        app.note_rendered_prompt();
        (app, intended)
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

    #[test]
    fn global_approval_surfaces_and_can_be_answered_without_matching_session() {
        let (mut app, intended) = showing(Regular, Vec::new());
        app.apply(Update::GlobalPrompts(vec![approval(
            "g1",
            Some(COVERS),
            false,
        )]));
        assert!(app.panel_shown());
        assert_eq!(app.focus, Pane::Panel);
        assert_eq!(panel(&app).title, "Edit /srv/notes.txt?");
        // Before redraw, the newly arrived global prompt drops keypresses.
        press(&mut app, "1");
        assert!(sent(&intended).is_empty());
        // Once rendered on screen, the keypress authorizes it.
        app.note_rendered_prompt();
        press(&mut app, "1");
        assert_eq!(sent(&intended), [approve("g1", ApprovalChoice::Allow)]);
        app.apply(Update::GlobalPrompts(Vec::new()));
        assert!(!app.panel_shown());
        assert_eq!(app.focus, Pane::Agent);
    }

    #[test]
    fn global_prompt_preempted_by_session_prompt_before_redraw_drops_keypress() {
        let (mut app, intended) = showing(Regular, Vec::new());
        app.apply(Update::GlobalPrompts(vec![approval(
            "global-a",
            Some(COVERS),
            false,
        )]));
        app.note_rendered_prompt();
        // Session approval B arrives in the same drain before the next redraw.
        app.apply(Update::Prompts {
            session: "s1".to_string(),
            prompts: vec![approval("session-b", Some(COVERS), false)],
        });
        // Keypress intended for global-a must NOT authorize session-b.
        press(&mut app, "1");
        assert!(sent(&intended).is_empty());
        // After redraw shows session-b, pressing 1 authorizes session-b.
        app.note_rendered_prompt();
        press(&mut app, "1");
        assert_eq!(
            sent(&intended),
            [approve("session-b", ApprovalChoice::Allow)]
        );
    }

    #[test]
    fn session_prompt_clearing_to_reveal_global_prompt_before_redraw_drops_keypress() {
        let (mut app, intended) =
            showing(Regular, vec![approval("session-b", Some(COVERS), false)]);
        app.apply(Update::GlobalPrompts(vec![approval(
            "global-a",
            Some(COVERS),
            false,
        )]));
        app.note_rendered_prompt();
        // Session approval B disappears before redraw, revealing global-a behind it.
        app.apply(Update::Prompts {
            session: "s1".to_string(),
            prompts: Vec::new(),
        });
        // Keypress intended for session-b must NOT authorize global-a.
        press(&mut app, "1");
        assert!(sent(&intended).is_empty());
        // After redraw shows global-a, pressing 1 authorizes global-a.
        app.note_rendered_prompt();
        press(&mut app, "1");
        assert_eq!(
            sent(&intended),
            [approve("global-a", ApprovalChoice::Allow)]
        );
    }

    #[test]
    fn unrelated_global_prompt_does_not_clobber_focused_subagent_panel() {
        let (mut app, intended) = showing(Regular, Vec::new());
        app.apply(Update::GlobalPrompts(vec![approval(
            "global-a",
            Some(COVERS),
            false,
        )]));
        let mut sub = crate::app::transcript::Tab::new_session();
        sub.session = Some("sub-1".to_string());
        sub.prompts = vec![approval("sub-p1", Some(COVERS), false)];
        app.subagent = Some(sub);
        app.view = View::Subagent;
        app.tabs[0].sidebar = true;
        app.focus = Pane::Sidebar;
        app.note_rendered_prompt();
        assert_eq!(app.answered().map(|p| p.item.as_str()), Some("sub-p1"));
        assert_eq!(app.shown_prompt().map(|p| p.item.as_str()), Some("sub-p1"));
        let (sub_panel, _) = app.subagent_panel(ratatui::layout::Rect::new(0, 0, 50, 20));
        assert!(
            !sub_panel.expect("subagent panel").choices.is_empty(),
            "unrelated global prompt must not disable subagent choices"
        );
        press(&mut app, "1");
        assert_eq!(sent(&intended), [approve("sub-p1", ApprovalChoice::Allow)]);
    }

    #[test]
    fn too_small_window_draws_no_approval_panel_and_drops_keypress() {
        let (mut app, intended) = showing(Regular, vec![approval("a1", Some(COVERS), false)]);
        app.size = (crate::layout::MIN_W - 1, crate::layout::MIN_H);
        app.note_rendered_prompt();
        press(&mut app, "1");
        assert!(
            sent(&intended).is_empty(),
            "approval not drawn on a too-small window must drop keypresses"
        );
    }

    #[test]
    fn both_drawn_global_and_subagent_panels_authorize_on_focus_switch() {
        let (mut app, intended) = showing(Regular, Vec::new());
        app.apply(Update::GlobalPrompts(vec![approval(
            "global-a",
            Some(COVERS),
            false,
        )]));
        let mut sub = crate::app::transcript::Tab::new_session();
        sub.session = Some("sub-1".to_string());
        sub.prompts = vec![approval("sub-p1", Some(COVERS), false)];
        app.subagent = Some(sub);
        app.view = View::Subagent;
        app.tabs[0].sidebar = true;
        app.focus = Pane::Sidebar;
        app.note_rendered_prompt();
        // Both global-a (main panel) and sub-p1 (docked subagent panel) were drawn.
        app.focus = Pane::Panel;
        press(&mut app, "1");
        assert_eq!(
            sent(&intended),
            [approve("global-a", ApprovalChoice::Allow)]
        );
    }

    #[test]
    fn tiny_height_with_unrendered_choices_drops_keypress_until_redrawn() {
        let (mut app, intended) = connected(Regular, 120, crate::layout::MIN_H);
        app.tabs[0].session = Some("s1".to_string());
        app.tabs[0].lines = numbered(3);
        // Six-line draft keeps the message box tall so the unfocused approval panel
        // above it has no room to draw choice rows.
        app.tabs[0].input.set("1\n2\n3\n4\n5\n6");
        app.focus = Pane::Agent;
        app.apply(Update::Prompts {
            session: "s1".to_string(),
            prompts: vec![approval("a1", Some(COVERS), false)],
        });
        assert_eq!(
            app.focus,
            Pane::Agent,
            "draft keeps focus in the message box"
        );
        app.note_rendered_prompt();
        // Switch focus to the panel without redrawing yet: choices were not drawn,
        // so pressing 1 must drop until the focused panel is redrawn.
        app.focus = Pane::Panel;
        press(&mut app, "1");
        assert!(
            sent(&intended).is_empty(),
            "prompt whose choice rows did not fit on screen must drop keypresses"
        );
        // Focused panel takes the box area, giving choices room to draw.
        app.note_rendered_prompt();
        press(&mut app, "1");
        assert_eq!(sent(&intended), [approve("a1", ApprovalChoice::Allow)]);
    }

    #[test]
    fn slash_list_covering_approval_panel_marks_prompt_unrendered() {
        let (mut app, intended) = connected(Regular, 132, 36);
        app.tabs[0].session = Some("s1".to_string());
        app.tabs[0].input.set("/");
        app.slash = Some(0);
        app.focus = Pane::Agent;
        app.apply(Update::Prompts {
            session: "s1".to_string(),
            prompts: vec![approval("a1", Some(COVERS), false)],
        });
        assert!(
            crate::draw::rendered_prompts(&app).is_empty(),
            "slash list painted over the approval panel must not mark the prompt rendered"
        );
        app.note_rendered_prompt();
        app.slash = None;
        app.focus = Pane::Panel;
        press(&mut app, "1");
        assert!(sent(&intended).is_empty());
        app.note_rendered_prompt();
        press(&mut app, "1");
        assert_eq!(sent(&intended), [approve("a1", ApprovalChoice::Allow)]);
    }

    fn choose(options: &[&str], multi_select: bool, free_text: bool, skip: bool) -> Prompt {
        Prompt {
            item: "q1".to_string(),
            kind: "ask".to_string(),
            title: "Probe".to_string(),
            summary: Some("Which size?".to_string()),
            answer: Answer::Choose {
                options: options.iter().map(|s| s.to_string()).collect(),
                multi_select,
                free_text,
                skip,
            },
        }
    }

    #[test]
    fn a_core_question_can_be_chosen_ticked_typed_or_skipped() {
        let (mut app, intended) = showing(
            Regular,
            vec![choose(&["Small", "Large"], false, false, false)],
        );
        app.focus = Pane::Panel;
        let s = screen(&app);
        assert!(find(&s, "Probe").is_some(), "{s:#?}");
        assert!(find(&s, "1-2 choose").is_some(), "{s:#?}");
        press(&mut app, "2");
        assert_eq!(
            sent(&intended),
            [Intent::Reply {
                item: "q1".to_string(),
                text: String::new(),
                picks: vec![1],
            }]
        );

        let (mut app, intended) = showing(
            Vim,
            vec![choose(&["Small", "Medium", "Large"], true, false, false)],
        );
        app.focus = Pane::Panel;
        press(&mut app, "1 3 enter");
        assert_eq!(
            sent(&intended),
            [Intent::Reply {
                item: "q1".to_string(),
                text: String::new(),
                picks: vec![0, 2],
            }]
        );

        let (mut app, intended) = showing(
            Regular,
            vec![choose(&["Small", "Large"], false, true, true)],
        );
        app.focus = Pane::Panel;
        press(&mut app, "4");
        assert_eq!(
            sent(&intended),
            [Intent::Reply {
                item: "q1".to_string(),
                text: "skip".to_string(),
                picks: Vec::new(),
            }]
        );

        let (mut app, intended) = showing(
            Regular,
            vec![choose(&["Small", "Large"], false, true, false)],
        );
        app.focus = Pane::Panel;
        press(&mut app, "3");
        crate::testing::type_text(&mut app, "custom");
        press(&mut app, "enter");
        assert_eq!(
            sent(&intended),
            [Intent::Reply {
                item: "q1".to_string(),
                text: "custom".to_string(),
                picks: Vec::new(),
            }]
        );
    }
}
