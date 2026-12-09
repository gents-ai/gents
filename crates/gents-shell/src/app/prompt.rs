use std::time::{Duration, Instant};

use ratatui::layout::Rect;

use super::markdown::Look;
use super::picks::{pick_key_row, pickable};
use super::transcript::{clip, elapsed, joined_rows, ChatLine, MarkedRows, Tab, ToolState};
use super::{App, Mode, Pane};
use crate::draw::spinner::{self, ELAPSED_AFTER, FILL_EVERY, SPIN_EVERY};
use crate::keys::{in_key_set, KeyCtx, KeySet};
use crate::sample::{RunState, Running, Tone};
use crate::source::{Answer, Connection, Intent, Prompt};

const MUST_ANSWER: &str = "this question needs an answer; it cannot be dismissed";
/// The message box while no agent can run: enter opens Setup.
const NO_AGENT: &str = "No agent can answer yet. Press enter to connect a model.";

/// How `prompt` is answered with `set`'s keys, or in a Sidebar layer, which takes enter and `d`
/// and no typed text, and dismissed by `dismiss`, a key or none. Where `i_first`, as in vim's
/// Mailbox view, letters stay commands and only option numbers type until `i`.
pub(super) fn key_row(
    prompt: &Prompt,
    set: KeySet,
    layer: bool,
    i_first: bool,
    dismiss: &str,
) -> String {
    if layer && typed(prompt) {
        return "  too narrow to answer here".to_string();
    }
    let mut row = match &prompt.answer {
        Answer::Ack if layer => "  enter ok".to_string(),
        Answer::Ack if prompt.kind == "gate" => "  1 allow".to_string(),
        Answer::Ack => "  1 ok".to_string(),
        Answer::Reply if i_first => "  i to type a reply, enter sends".to_string(),
        Answer::Reply => "  type a reply, enter sends".to_string(),
        Answer::Choose {
            options,
            free_text,
            skip,
            ..
        } if i_first => {
            let words = match (*free_text || options.is_empty(), *skip) {
                (true, true) => Some("i to type a reply or skip"),
                (true, false) => Some("i to type a reply"),
                (false, true) => Some("i to type skip"),
                (false, false) => None,
            };
            let row = match (options.len(), words) {
                (0, words) => format!("  {}", words.unwrap_or_default()),
                (n, Some(words)) => format!("  type 1-{n}, or {words}"),
                (n, None) => format!("  type 1-{n}"),
            };
            row + ", enter sends"
        }
        Answer::Choose {
            options,
            free_text,
            skip,
            ..
        } => {
            let mut row = match options.len() {
                0 => "  type your answer".to_string(),
                n if *free_text => format!("  type 1-{n}, or your own words"),
                n => format!("  type 1-{n}"),
            };
            if *skip {
                row.push_str(", or skip");
            }
            row + ", enter sends"
        }
        Answer::Document { collection, .. } => {
            let document = match collection.as_str() {
                "" => "a document".to_string(),
                collection => format!("a {collection} document"),
            };
            format!("  answer with {document}   enter copies its key")
        }
    };
    if prompt.dismissable && !dismiss.is_empty() {
        row.push_str(&in_key_set(set, &format!("   {dismiss} dismiss")));
    }
    row
}

/// The key that dismisses a subagent's question: `d` where its view takes bare keys, as a layer,
/// a panel and vim's normal mode do; regular and emacs type a typed answer's letters.
fn subagent_dismiss(prompt: &Prompt, set: KeySet, layer: bool) -> &'static str {
    match layer || !typed(prompt) || set == KeySet::Vim {
        true => "d",
        false => "",
    }
}

/// `key_row`, then the Mailbox view's own keys: opening the item's session where it `opens`, and
/// in the docked view stepping to the next or previous item where there are `more`. Regular and
/// emacs type the letters of an answer in words, so its view takes no `d` or `o`.
pub(super) fn item_key_row(
    prompt: &Prompt,
    set: KeySet,
    layer: bool,
    opens: bool,
    more: bool,
) -> String {
    let letters = layer || set == KeySet::Vim || !takes_words(prompt);
    let dismiss = if letters { "d" } else { "" };
    let mut row = match pickable(prompt) {
        true => pick_key_row(prompt, set, layer, dismiss),
        false => key_row(prompt, set, layer, set == KeySet::Vim && !layer, dismiss),
    };
    if opens && letters {
        row.push_str("   o open session");
    }
    if more && !layer {
        row.push_str("   ] [ next, previous");
    }
    row
}

/// The prompt's title and summary.
pub(super) fn asked_rows(prompt: &Prompt) -> Vec<(String, Tone)> {
    let mut rows = vec![(format!("! {}", prompt.title), Tone::Warn)];
    let summary = prompt.summary.iter().flat_map(|summary| summary.lines());
    rows.extend(summary.map(|line| (format!("  {line}"), Tone::Label)));
    rows
}

/// The prompt, its `keys`, and how many more wait behind it.
pub(super) fn prompt_rows(prompt: &Prompt, waiting: usize, keys: String) -> Vec<(String, Tone)> {
    let mut rows = asked_rows(prompt);
    if let Answer::Choose { options, .. } = &prompt.answer {
        let numbered = options.iter().zip(1..);
        rows.extend(numbered.map(|(option, n)| (format!("  {n} {option}"), Tone::Plain)));
    }
    rows.push((keys, Tone::Label));
    if waiting > 0 {
        rows.push((format!("  {waiting} more waiting"), Tone::Label));
    }
    rows
}

/// `tab`'s first prompt's rows, with the keys `keys` gives it, wrapped to `width`, each with what
/// joins it to the row before in a copy.
fn wrapped_prompt<F>(tab: &Tab, width: u16, keys: F) -> Vec<(String, Tone, &'static str)>
where
    F: FnOnce(&Prompt) -> String,
{
    let Some(prompt) = tab.prompts.first() else {
        return Vec::new();
    };
    wrapped(
        prompt_rows(prompt, tab.prompts.len() - 1, keys(prompt)),
        width,
    )
}

/// Each row wrapped to `width`, keeping its tone, with what joins it to the row before in a copy.
pub(super) fn wrapped(rows: Vec<(String, Tone)>, width: u16) -> Vec<(String, Tone, &'static str)> {
    rows.into_iter()
        .flat_map(|(text, tone)| {
            let wrapped = joined_rows(&text, usize::from(width));
            wrapped
                .into_iter()
                .map(move |(row, join)| (row, tone, join))
        })
        .collect()
}

/// Whether `line` is a tool that runs.
fn runs(line: &ChatLine) -> bool {
    let tool = line.tool.as_ref();
    tool.is_some_and(|tool| tool.state == ToolState::Running)
}

/// The last line of the newest reasoning since your last message: a note of the agent's own, not
/// a tool's or its output.
fn reasoning(tab: &Tab) -> Option<&str> {
    let after = tab.lines.iter().rposition(|line| line.tone == Tone::You);
    let lines = tab.lines[after.map_or(0, |at| at + 1)..].iter().rev();
    let notes = lines.filter(|line| line.tone == Tone::Label && line.tool.is_none());
    let notes = notes.filter(|line| line.under.is_none());
    notes
        .flat_map(|line| line.text.lines().rev())
        .find(|text| !text.trim().is_empty())
}

/// Whether the box's text answers `prompt`.
pub(super) fn typed(prompt: &Prompt) -> bool {
    matches!(prompt.answer, Answer::Reply | Answer::Choose { .. })
}

/// Whether `prompt` is answered in words: a reply, or a question with no options, or one that
/// takes its own words or a skip.
fn takes_words(prompt: &Prompt) -> bool {
    match &prompt.answer {
        Answer::Reply => true,
        Answer::Choose {
            options,
            free_text,
            skip,
            ..
        } => options.is_empty() || *free_text || *skip,
        Answer::Ack | Answer::Document { .. } => false,
    }
}

impl App {
    /// Whether the active tab shows a prompt, the panel `Pane::Panel` focuses.
    pub(crate) fn panel_shown(&self) -> bool {
        !self.tabs[self.active].prompts.is_empty()
    }

    /// What joins each of `conversation_rows` to the row before in a copy.
    pub fn conversation_joins(&self, width: u16) -> Vec<&'static str> {
        let mut joins = self.tabs[self.active].row_joins(width);
        joins.extend(self.first_prompt(width).into_iter().map(|(.., join)| join));
        joins
    }

    /// The active tab's first prompt as its conversation shows it.
    fn first_prompt(&self, width: u16) -> Vec<(String, Tone, &'static str)> {
        let set = self.keymap.set();
        let tab = &self.tabs[self.active];
        wrapped_prompt(tab, width, |prompt| {
            key_row(prompt, set, false, false, "esc")
        })
    }

    /// The active tab's conversation, with its first prompt under it, or Thinking while a turn it
    /// sent runs no tool.
    pub fn conversation_rows(&self, width: u16) -> Vec<(String, Tone)> {
        self.conversation(width).0
    }

    /// The text of `conversation_rows`, each closed run's row with its whole first line.
    pub fn conversation_text(&self, width: u16) -> Vec<String> {
        let mut rows = self.tabs[self.active].whole_rows(width);
        let after = self.conversation_rows(width).into_iter().skip(rows.len());
        rows.extend(after.map(|(row, _)| row));
        rows
    }

    /// `conversation_rows`, the marks of the conversation's own rows and Thinking's, and the tool
    /// each row shows. Thinking is the spinner, how long the turn has run and, under it, the
    /// newest line of the agent's reasoning.
    pub(crate) fn conversation(&self, width: u16) -> MarkedRows<'_> {
        let tab = &self.tabs[self.active];
        let (mut rows, mut marks, tools) = tab.marked_rows(width);
        if !tab.prompts.is_empty() {
            let shown = self.first_prompt(width).into_iter();
            rows.extend(shown.map(|(row, tone, _)| (row, tone)));
        } else if self.thinking() && !tab.lines.iter().any(runs) {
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

    /// The sidebar's subagent's first prompt, pinned to the top of `rows`, and the rows below it
    /// and a blank, which its conversation fills. The tab's own prompt is answered first, so
    /// meanwhile it draws no keys.
    pub fn subagent_rows(&self, rows: Rect) -> (Vec<(String, Tone)>, Rect) {
        let tab = &self.tabs[self.active];
        let (layer, set) = (self.sidebar_layer_open(), self.keymap.set());
        let keys = |prompt: &Prompt| match tab.prompts.is_empty() {
            true => key_row(
                prompt,
                set,
                layer,
                false,
                subagent_dismiss(prompt, set, layer),
            ),
            false => format!("  answer {}'s prompt first", tab.agent),
        };
        let prompt = self
            .subagent
            .as_ref()
            .map_or_else(Vec::new, |shown| wrapped_prompt(shown, rows.width, keys));
        let prompt: Vec<(String, Tone)> = prompt
            .into_iter()
            .map(|(row, tone, _)| (row, tone))
            .collect();
        let top = match prompt.len() {
            0 => 0,
            shown => (shown as u16 + 1).min(rows.height),
        };
        let below = Rect {
            y: rows.y + top,
            height: rows.height - top,
            ..rows
        };
        (prompt, below)
    }

    /// The tab whose first prompt the box answers: the active tab, else the subagent the sidebar
    /// shows on screen.
    pub(super) fn prompted(&self) -> Option<&Tab> {
        let tab = &self.tabs[self.active];
        let shown = self.subagent_shown();
        [Some(tab), shown]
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
        let answers = self
            .prompted()
            .filter(|asking| asking.prompts.first().is_some_and(typed));
        match answers {
            Some(_) if !tab.prompts.is_empty() => "answer the prompt above".to_string(),
            Some(shown) => format!("answer {}'s question", shown.agent),
            None if self.no_agent().is_some() => NO_AGENT.to_string(),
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
        let spins =
            self.thinking() || tab.lines.iter().any(runs) || tab.running.iter().any(working);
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

    /// Whether a Sidebar layer's keys answer the shown prompt: one that takes no typed text, or
    /// the shown item's list.
    pub(super) fn layer_answers(&self) -> bool {
        let picks = self.item_has_keys() && self.picks_shown();
        picks || self.shown_prompt().is_some_and(|prompt| !typed(prompt))
    }

    /// `enter` accepts on a panel and the shown item, in vim's normal mode, and elsewhere from an
    /// empty box.
    pub(super) fn enter_accepts(&self) -> bool {
        self.shown_prompt().is_some()
            && match (self.keymap.set(), self.ctx()) {
                (_, KeyCtx::Panel) => true,
                (KeySet::Vim, ctx) => ctx == KeyCtx::Normal,
                (_, ctx) => {
                    self.item_has_keys()
                        || (ctx == KeyCtx::Input && self.tabs[self.active].input.is_empty())
                }
            }
    }

    /// Whether a panel has the keys: the focused prompt in the conversation, the right pane's
    /// shown item, or its subagent's question that takes no typed text, which typing would
    /// otherwise answer. Regular and emacs type an item's answer in words, letters and all.
    pub(crate) fn panel_has_keys(&self) -> bool {
        let untyped = self.subagent_has_keys() && self.shown_prompt().is_some_and(|p| !typed(p));
        let vim = self.keymap.set() == KeySet::Vim;
        let item = (self.shown_entry().filter(|_| self.item_has_keys()))
            .is_some_and(|entry| vim || !takes_words(&entry.prompt));
        self.layers.is_empty() && (self.focus == Pane::Panel || item || untyped)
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
        let idle = tab.input.is_empty() && tab.running_sel.is_none() && self.search.is_none();
        if shown && !had && self.focus == Pane::Agent && idle {
            self.focus_pane(Pane::Panel);
        } else if !shown && self.focus == Pane::Panel {
            self.focus_pane(Pane::Agent);
        }
    }

    /// The message box takes the keys back, dismissing the prompt where it may be.
    pub(super) fn leave_panel(&mut self) {
        if self.answered().is_some_and(|prompt| prompt.dismissable) {
            self.dismiss();
        }
        self.focus_pane(Pane::Agent);
    }

    /// Choice `n`, counted from 1: an acknowledgement's or a document's only one, or a question's
    /// option, picked on the shown item's list as enter picks it there.
    pub(super) fn choose(&mut self, n: usize) {
        let Some(prompt) = self.answered() else {
            return;
        };
        match &prompt.answer {
            Answer::Ack | Answer::Document { .. } if n == 1 => self.accept(),
            Answer::Choose { options, .. } if (1..=options.len()).contains(&n) => {
                if self.item_has_keys() {
                    self.item_cursor = n - 1;
                    return self.pick();
                }
                let item = prompt.item.clone();
                if !self.says_lost() {
                    let picks = vec![n - 1];
                    let text = String::new();
                    self.emit(Intent::Reply { item, text, picks });
                }
            }
            _ => {}
        }
    }

    /// The prompt's main answer. There is no "always".
    pub(super) fn accept(&mut self) {
        let Some(prompt) = self.answered() else {
            return;
        };
        match prompt.answer.clone() {
            Answer::Ack => {
                let item = prompt.item.clone();
                self.notice = Some("acknowledged".to_string());
                self.send_dismiss(item);
            }
            Answer::Document { key, .. } => {
                self.notice = Some(format!("copied the item key {key}"));
                self.clipboard = Some(key);
            }
            Answer::Choose { .. } if self.item_has_keys() && self.picks_shown() => self.pick(),
            Answer::Reply | Answer::Choose { .. } if self.item_has_keys() => self.start_answer(),
            Answer::Reply | Answer::Choose { .. } => {
                self.focus_pane(Pane::Agent);
                match self.keymap.set() {
                    KeySet::Vim => self.mode = Mode::Input,
                    KeySet::Regular | KeySet::Emacs => {
                        self.notice = Some("type your reply".to_string());
                    }
                }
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
    /// is a command.
    pub(super) fn prompt_reply(&self) -> Option<Intent> {
        let prompt = self.answered()?;
        let input = &self.tabs[self.active].input;
        if !typed(prompt) || input.text().starts_with('/') {
            return None;
        }
        Some(Intent::Reply {
            item: prompt.item.clone(),
            text: input.sent(),
            picks: self.bound_ticks().to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Receiver;

    use ratatui::crossterm::event::Event;

    use crate::app::layers::LayerKind;
    use crate::app::{App, Mode, Pane};
    use crate::keys::KeySet::{self, Emacs, Regular, Vim};
    use crate::sample::{Opens, RunState, Running, Tone};
    use crate::source::{Answer, Intent, Prompt, Update};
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

    #[test]
    fn a_wrapped_prompt_line_copies_whole() {
        use crate::app::selection::Selection;
        let long = vec!["word"; 30].join(" ");
        let mut asked = prompt("p1", Answer::Ack, true);
        asked.summary = Some(long.clone());
        let (app, _) = showing(Vim, vec![asked]);
        let shown = app.tabs[app.active].wrapped_rows(80).len();
        let rows = app.conversation_rows(80);
        assert!(rows.len() > shown + 3, "the summary wraps");
        let all = Selection {
            anchor: (shown, 0),
            end: (rows.len() - 1, 200),
        };
        let copied = all.text(&rows, &app.conversation_joins(80));
        assert!(copied.contains(&format!("  {long}\n")), "{copied}");
    }

    fn prompt_rows(app: &App) -> Vec<(String, Tone)> {
        let shown = app.tabs[app.active].wrapped_rows(80).len();
        app.conversation_rows(80)[shown..].to_vec()
    }

    fn last_row(app: &App) -> Option<(String, Tone)> {
        app.conversation_rows(80).last().cloned()
    }

    fn thinking() -> Option<(String, Tone)> {
        Some(("⣾ Thinking".to_string(), Tone::Label))
    }

    fn sent_hello() -> (App, Receiver<Intent>) {
        let (mut app, intended) = connected(Vim, 132, 36);
        app.agents = crate::sample::agents();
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

    #[test]
    fn the_thinking_row_counts_up_from_the_send() {
        use std::time::Duration;
        let (mut app, _intended) = sent_hello();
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
    fn a_sent_turn_shows_thinking_until_it_ends() {
        let (mut app, _intended) = sent_hello();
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
            turn: "t1".to_string(),
        });
        assert_eq!(last_row(&app), thinking());

        app.apply(Update::TurnEnded {
            session: "s1".to_string(),
            turn: "t1".to_string(),
        });
        assert_eq!(last_row(&app), None);
    }

    #[test]
    fn a_refused_send_stops_thinking() {
        let (mut app, _intended) = sent_hello();
        let tab = app.tabs[0].id;
        app.apply(Update::StartFailed {
            tab,
            message: "turn/start: the session is busy".to_string(),
        });
        assert_eq!(last_row(&app), None);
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
        assert!(sent(&intended).is_empty(), "only an empty box accepts");
    }

    #[test]
    fn a_typed_reply_goes_to_the_prompt_not_a_turn() {
        for set in [Regular, Vim, Emacs] {
            let question = prompt("q1", choose(&["yes", "no"], true, false), false);
            let (mut app, intended) = showing(set, vec![question]);
            assert!(find(&screen(&app), "answer the prompt above").is_some());
            press(&mut app, "enter");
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
    /// answers it on the subagent's session, as it answers the tab's own.
    #[test]
    fn the_box_answers_the_shown_subagents_question() {
        for (set, typing, ack) in [
            (Regular, "", "enter"),
            (Vim, "i", "esc enter"),
            (Emacs, "", "enter"),
        ] {
            let (mut app, intended) = beside(set, Vec::new());
            app.apply(Update::Opened {
                session: "c1".to_string(),
                lines: numbered(40),
            });
            app.apply(asked("c1", vec![prompt("q1", Answer::Reply, true)]));
            let pane = right_pane(&app);
            let row = |text| find(&pane, text).map(|(row, _)| row);
            assert_eq!(row("! q1 title"), Some(3), "{set:?}: {pane:#?}");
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
            press(&mut app, ack);
            assert_eq!(sent(&intended), [dismissed("a1")], "{set:?}");
        }
    }

    /// The sidebar that shows the question takes its keys too.
    #[test]
    fn the_sidebar_takes_the_keys_of_its_subagents_question() {
        for (set, keys) in [(Regular, "enter"), (Vim, "1"), (Emacs, "1")] {
            let (mut app, intended) = beside(set, Vec::new());
            app.apply(asked("c1", vec![prompt("a1", Answer::Ack, true)]));
            assert_eq!(app.focus, Pane::Sidebar, "{set:?}");
            press(&mut app, keys);
            assert_eq!(sent(&intended), [dismissed("a1")], "{set:?}");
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
    fn sent_to_the_tab(app: &App, text: &str) -> Intent {
        Intent::Send {
            tab: app.tabs[0].id,
            session: Some("s1".to_string()),
            agent: "Engineer".to_string(),
            text: text.to_string(),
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
        assert_eq!(sent(&intended), [sent_to_the_tab(&app, "hi")]);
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
            assert_eq!(sent(&intended), [sent_to_the_tab(&app, "hi")], "{hide}");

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

    /// The layer takes only the keys it draws: enter and `d` for a prompt that needs no text,
    /// none for one that does. Closed, it leaves the box to the parent.
    #[test]
    fn the_narrow_layer_answers_with_the_keys_it_draws() {
        for set in [Regular, Vim, Emacs] {
            let (mut app, intended) = beside_in(set, (70, 24), Vec::new());
            assert_eq!(kinds(&app), [LayerKind::Sidebar], "{set:?}");
            app.apply(asked("c1", vec![prompt("g1", Answer::Ack, true)]));
            let s = screen(&app);
            assert!(
                find(&s, "enter ok   d dismiss").is_some(),
                "{set:?}: {s:#?}"
            );
            press(&mut app, "enter");
            assert_eq!(sent(&intended), [dismissed("g1")], "{set:?}");
            press(&mut app, "d");
            assert_eq!(sent(&intended), [dismissed("g1")], "{set:?}");

            app.apply(asked("c1", vec![prompt("d1", document(), true)]));
            press(&mut app, "enter");
            assert_eq!(app.take_clipboard().as_deref(), Some("key:1"), "{set:?}");

            app.apply(asked("c1", vec![prompt("q1", Answer::Reply, true)]));
            let s = screen(&app);
            assert!(find(&s, "too narrow to answer here").is_some(), "{set:?}");
            assert_eq!(find(&s, "type a reply"), None, "{set:?}");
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
            assert_eq!(find(&pane, "type a reply"), None, "{set:?}");
            assert!(find(&screen(&app), "Message Engineer").is_some(), "{set:?}");
            assert_eq!(app.focus, Pane::Sidebar, "{set:?}");
            press(&mut app, keys);
            assert!(sent(&intended).is_empty(), "{set:?}");
            press(&mut app, if set == Vim { "i" } else { "" });
            type_text(&mut app, "use option b");
            press(&mut app, "enter");
            let send = sent_to_the_tab(&app, "use option b");
            assert_eq!(sent(&intended), [send], "{set:?}");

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
    fn a_choice_lists_its_options_and_keys_per_key_set() {
        let choice = Prompt {
            summary: Some("Which channel ships?\nstable ships today".to_string()),
            ..prompt("q1", choose(&["stable", "beta"], true, true), false)
        };
        let (app, _) = showing(Vim, vec![choice.clone(), prompt("q2", Answer::Ack, true)]);
        let row = |text: &str, tone| (text.to_string(), tone);
        assert_eq!(
            prompt_rows(&app),
            [
                row("! q1 title", Tone::Warn),
                row("  Which channel ships?", Tone::Label),
                row("  stable ships today", Tone::Label),
                row("  1 stable", Tone::Plain),
                row("  2 beta", Tone::Plain),
                row(
                    "  type 1-2, or your own words, or skip, enter sends",
                    Tone::Label
                ),
                row("  1 more waiting", Tone::Label),
            ]
        );
        let (app, _) = showing(Emacs, vec![choice]);
        let keys = "  type 1-2, or your own words, or skip, enter sends";
        assert_eq!(
            prompt_rows(&app).last().map(|row| row.0.as_str()),
            Some(keys)
        );

        let pick = choose(&["a", "b", "c"], false, false);
        let table = [
            (Vim, Answer::Ack, "  1 ok   esc dismiss"),
            (Emacs, Answer::Ack, "  1 ok   ctrl-g dismiss"),
            (
                Vim,
                Answer::Reply,
                "  type a reply, enter sends   esc dismiss",
            ),
            (
                Emacs,
                Answer::Reply,
                "  type a reply, enter sends   ctrl-g dismiss",
            ),
            (Vim, pick.clone(), "  type 1-3, enter sends   esc dismiss"),
            (Emacs, pick, "  type 1-3, enter sends   ctrl-g dismiss"),
            (
                Vim,
                choose(&[], true, false),
                "  type your answer, enter sends   esc dismiss",
            ),
            (
                Vim,
                document(),
                "  answer with a Review document   enter copies its key   esc dismiss",
            ),
            (
                Emacs,
                document(),
                "  answer with a Review document   enter copies its key   ctrl-g dismiss",
            ),
        ];
        for (set, answer, want) in table {
            let (app, _) = showing(set, vec![prompt("p1", answer, true)]);
            let rows = prompt_rows(&app);
            assert_eq!(rows.last().map(|row| row.0.as_str()), Some(want), "{set:?}");
        }
    }

    #[test]
    fn a_document_with_no_collection_names_none() {
        let unnamed = Answer::Document {
            collection: String::new(),
            key: "key:1".to_string(),
        };
        let (app, _) = showing(Vim, vec![prompt("d1", unnamed, true)]);
        let rows = prompt_rows(&app);
        let keys = "  answer with a document   enter copies its key   esc dismiss";
        assert_eq!(rows.last().map(|row| row.0.as_str()), Some(keys));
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
}
