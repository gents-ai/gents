use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt;
use std::ops::Range;
use std::time::{Duration, Instant};

use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use ratatui::style::Style;
use ratatui::text::Span;

use super::bang::ShellRun;
use super::history::Walk;
use super::input::{expand_tabs, Lines};
use super::links;
use super::markdown::{self, Look, Marks};
use super::sent::NOT_SENT_ROW;
use super::strip::Unsent;
use super::table::table_rows;
use crate::sample::{changes, Running, Tone, CHAT};
use crate::source::{Agent, Answer, Change, Context, Prompt, Queued};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatLine {
    pub text: String,
    pub tone: Tone,
    /// The transcript item the line shows.
    pub item: Option<String>,
    /// The file change the line shows.
    pub change: Option<Change>,
    /// The item this line opens under: it shows only while the tab has that item open.
    pub under: Option<String>,
    /// The tool call a tool row shows; its text is the verb and subject, drawn after a mark.
    /// Boxed: most lines are not tool rows.
    pub tool: Option<Box<Tool>>,
    /// The request whose message the line shows: a user row takes the place of this shell's
    /// own line for that request, and a reply names the request whose reply it is.
    pub request: Option<String>,
}

/// The item of this shell's own line for the message it sent as `request`, until the session's
/// row for that request takes its place.
pub(super) fn own_item(request: &str) -> String {
    format!("{OWN}{request}")
}

const OWN: &str = "sent:";

/// The request an own line's message was sent as.
pub(super) fn own_request(line: &ChatLine) -> Option<&str> {
    line.item.as_deref()?.strip_prefix(OWN)
}

fn is_own(line: &ChatLine) -> bool {
    line.item
        .as_deref()
        .is_some_and(|item| item.starts_with(OWN))
}

/// Whether the last line of your message says it was not sent, a failure and its reason: on an
/// own line, or on the line its request's end left with no item (`App::ended`).
pub(super) fn says_not_sent(line: &ChatLine) -> bool {
    let last = line.text.rsplit_once('\n').map(|(_, last)| last);
    let own = is_own(line) || line.item.is_none();
    line.tone == Tone::You && own && last.is_some_and(|last| last.starts_with(NOT_SENT_ROW))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tool {
    /// `run`, `edit`, `spawn`, or a service's tool as `gents search`.
    pub verb: String,
    /// The command, path or prompt line it acts on, as the row shows it.
    pub subject: String,
    pub state: ToolState,
    /// When it started, while it runs.
    pub since: Option<Instant>,
    /// Why it failed, as `exit 101`.
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolState {
    Running,
    /// It runs nothing yet: it waits for a person to approve it.
    Waiting,
    Done,
    Failed,
}

/// What the row of a call that waits for approval ends in.
const WAITING: &str = "waiting for you";

impl Tool {
    /// The tool's line, `{verb}  {subject}`, showing `item`.
    pub fn line(self, item: Option<String>) -> ChatLine {
        ChatLine {
            text: format!("{}  {}", self.verb, self.subject)
                .trim_end()
                .to_string(),
            tone: Tone::Label,
            item,
            change: None,
            under: None,
            tool: Some(Box::new(self)),
            request: None,
        }
    }

    /// Its row in `width` columns: its mark, verb and subject, the subject cut to fit, and at the
    /// right its reason and `opener`, the open or closed mark of the lines under it. A running
    /// tool's mark is `…` until the draw spins it.
    fn row(&self, opener: Option<&str>, width: usize) -> (String, Marks) {
        let (mark, marked, subject_tone) = match self.state {
            ToolState::Running => ('…', Tone::Accent, Tone::Plain),
            ToolState::Waiting => ('!', Tone::Warn, Tone::Plain),
            ToolState::Done => ('✓', Tone::Label, Tone::Label),
            ToolState::Failed => ('✗', Tone::Del, Tone::Plain),
        };
        let cells = |text: &str| Span::raw(text).width();
        let head = format!("{mark} {:<5} ", self.verb);
        let right = self.right(opener);
        let gap = if right.is_empty() { 0 } else { 2 };
        let room = width.saturating_sub(cells(&head) + gap + cells(&right));
        let subject = match self.verb.as_str() {
            "read" | "edit" | "write" => shorten_path(&self.subject, room),
            _ => clip(&self.subject, room),
        };
        let left = format!("{head}{subject}");
        let pad = match right.is_empty() {
            true => 0,
            false => width.saturating_sub(cells(&left) + cells(&right)).max(gap),
        };
        let at = cells(&head);
        let mut marks = vec![
            (0..1, Look::toned(marked)),
            (2..2 + cells(&self.verb), Look::toned(Tone::Secondary)),
            (at..at + cells(&subject), Look::toned(subject_tone)),
        ];
        if let Some(reason) = self.said() {
            let at = cells(&left) + pad;
            let tone = match self.state {
                ToolState::Waiting => Tone::Warn,
                _ => Tone::Del,
            };
            marks.push((at..at + cells(&reason), Look::toned(tone)));
        }
        let row = format!("{left}{:pad$}{right}", "");
        marks.extend(links::column_marks(&row));
        (row, marks)
    }

    /// Why it failed, or that it waits for you.
    fn said(&self) -> Option<Cow<'_, str>> {
        match self.state {
            ToolState::Waiting => Some(Cow::Borrowed(WAITING)),
            _ => self.reason.as_deref().map(expand_tabs),
        }
    }

    /// What its row ends in: what it says and `opener`.
    fn right(&self, opener: Option<&str>) -> String {
        let reason = self.said();
        let right = [reason.as_deref(), opener].into_iter().flatten();
        right.collect::<Vec<_>>().join("  ")
    }
}

/// A run of finished tool rows of one verb as its first one shows it: `✓ read  2 files`.
fn folded(tool: &Tool, count: usize, width: usize) -> (String, Marks) {
    let noun = match tool.verb.as_str() {
        "read" | "edit" => "files",
        "run" => "commands",
        _ => "calls",
    };
    let shown = Tool {
        subject: format!("{count} {noun}"),
        ..tool.clone()
    };
    shown.row(None, width)
}

/// The mark of an open line that others open under; a closed one counts the lines it hides.
const OPEN: &str = "▾\u{a0}hide";
/// A drawn row that is chrome, not copied text, such as a fenced block's language label.
pub(crate) const COPY_SKIP: &str = "\0";

pub(super) fn blank() -> ChatLine {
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

/// `scroll` counts lines up from the bottom. No `lines` means no messages yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tab {
    /// Set by `App::push_tab`; the subagent the sidebar shows keeps its parent's.
    pub id: u64,
    /// The id of the session the tab shows.
    pub session: Option<String>,
    pub name: String,
    pub agent: String,
    pub agent_id: String,
    /// Whether `agent_id` names a real agent rather than the new-session placeholder.
    pub agent_known: bool,
    pub lines: Vec<ChatLine>,
    pub scroll: usize,
    pub input: Lines,
    pub agent_picked: bool,
    /// The tab opened new, not on an existing session: its conversation starts with the welcome.
    pub welcome: bool,
    pub running: Vec<Running>,
    /// The selected running row, while those rows have the keys.
    pub running_sel: Option<usize>,
    /// The person's messages the runtime holds in this session, in the order they run.
    pub queued: Vec<Queued>,
    /// The messages that were not sent, oldest first (`App::settle`).
    pub unsent: Vec<Unsent>,
    /// The queued message the box edits, by its request's document, and the draft set aside
    /// until the edit is saved or dropped.
    pub editing: Option<(String, Lines)>,
    /// Failed subagent sessions the person opened or dismissed here.
    pub settled: RapidHashSet<String>,
    /// The session's turn in progress.
    pub turn: Option<String>,
    /// The turn that answered a send of this tab. Only that turn keeps it working: another
    /// client's turn is not the tab's (Lean `working`).
    pub(super) own_turn: Option<String>,
    /// A send without a session is waiting for its `Started`.
    pub starting: bool,
    /// Whether the right pane is wanted while this tab shows. Not saved across runs.
    pub sidebar: bool,
    /// The session's open tool approvals, oldest first.
    pub prompts: Vec<Prompt>,
    /// The tab sent a turn it has not seen end. The endpoint streams that turn here, and no
    /// other client's.
    pub following: bool,
    /// When the tab sent the turn it follows.
    pub since: Option<Instant>,
    /// When the tab asked to open its session, until the lines arrive.
    pub opening: Option<Instant>,
    /// The items whose lines are open, showing the lines under them. Not saved across runs.
    pub open: RapidHashSet<String>,
    /// Up on the box's first line walking your sent messages.
    pub(crate) walk: Option<Walk>,
    pub context: Option<Context>,
    /// Where the session stands after its last turn, drawn faint after the conversation.
    pub recap: Option<String>,
    /// While the box runs a shell command: the message draft set aside, which takes each
    /// finished command's badge until the box holds a message again.
    pub shell: Option<Lines>,
    /// The commands run from the box, oldest first, each drawn after the line it followed.
    pub runs: Vec<ShellRun>,
    pub(super) wrapped: Wrapped,
}

/// Each line's rows at the width they were wrapped for. Every frame reads the rows, and wrapping
/// a long transcript costs far more than drawing it, so only a changed line is wrapped again.
#[derive(Default)]
pub(super) struct Wrapped(RefCell<(u16, Vec<WrappedLine>)>);

/// A line, the open or closed mark it was wrapped with, and its rows.
type WrappedLine = (ChatLine, Option<String>, Vec<Row>);

/// A drawn row: its text, its tone, how it styles its text and what joins it to the row before
/// in a copy.
type Row = (String, Tone, Marks, &'static str);

/// A row of `Tab::rows_of_lines`: its text and tone, the line it shows, its marks, what joins it
/// to the row before, and the command run from the box whose header it is.
type LineRow<'a> = (
    String,
    Tone,
    Option<usize>,
    Marks,
    &'static str,
    Option<&'a ShellRun>,
);

/// Rows, how each styles its text, and the tool each shows with the columns its row's end takes.
pub(crate) type MarkedRows<'a> = (
    Vec<(String, Tone)>,
    Vec<Marks>,
    Vec<Option<(&'a Tool, usize)>>,
);

/// A copy starts empty, and two tabs never differ by what they have cached.
impl Clone for Wrapped {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl PartialEq for Wrapped {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Wrapped {}

impl fmt::Debug for Wrapped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Wrapped")
    }
}

impl Tab {
    pub fn new_session() -> Tab {
        Tab {
            id: 0,
            session: None,
            name: "new session".to_string(),
            agent: "Engineer".to_string(),
            agent_id: "Engineer".to_string(),
            agent_known: false,
            lines: Vec::new(),
            scroll: 0,
            input: Lines::default(),
            agent_picked: false,
            welcome: true,
            running: Vec::new(),
            running_sel: None,
            queued: Vec::new(),
            unsent: Vec::new(),
            editing: None,
            settled: RapidHashSet::new(),
            turn: None,
            own_turn: None,
            starting: false,
            sidebar: false,
            prompts: Vec::new(),
            following: false,
            since: None,
            opening: None,
            open: RapidHashSet::new(),
            walk: None,
            context: None,
            recap: None,
            shell: None,
            runs: Vec::new(),
            wrapped: Wrapped::default(),
        }
    }

    /// The rows of the calls the tab's approvals name wait for you, and a row whose approval is
    /// gone runs again until its call says otherwise. A file change's rows are its call's id and
    /// a number.
    pub(super) fn mark_waiting(&mut self) {
        let asked = self
            .prompts
            .iter()
            .filter_map(|prompt| match &prompt.answer {
                Answer::Approve { tool, .. } => tool.as_deref(),
                Answer::Choose { .. } => None,
            });
        let asked: Vec<&str> = asked.collect();
        let waits = |item: &str| {
            asked.iter().any(|call| {
                let rest = item.strip_prefix(call);
                rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
        };
        for line in &mut self.lines {
            let Some(tool) = line.tool.as_deref_mut() else {
                continue;
            };
            let waits = line.item.as_deref().is_some_and(waits);
            tool.state = match tool.state {
                ToolState::Running if waits => ToolState::Waiting,
                ToolState::Waiting if !waits => ToolState::Running,
                state => state,
            };
        }
    }

    /// The lines' rows with each ended turn's card in place. Cards are built on each call, from
    /// the lines, and never cached.
    pub fn wrapped_rows(&self, width: u16) -> Vec<(String, Tone)> {
        let rows = self.rows_of_lines(width).into_iter();
        rows.map(|(row, tone, ..)| (row, tone)).collect()
    }

    /// `wrapped_rows`, how each styles its text, as display columns of the row, and the tool
    /// each shows with the columns its reason and open or closed mark take at the row's end.
    pub(crate) fn marked_rows(&self, width: u16) -> MarkedRows<'_> {
        let openers = self.openers();
        let tool = |at: usize| {
            let line = &self.lines[at];
            let tool = line.tool.as_deref()?;
            let right = tool.right(self.opener_mark(line, &openers).as_deref());
            Some((tool, Span::raw(right).width()))
        };
        let mut shown = MarkedRows::default();
        for (row, tone, at, marks, _, run) in self.rows_of_lines(width) {
            shown.0.push((row, tone));
            shown.1.push(marks);
            let ticking = run.and_then(ShellRun::ticking).map(|tool| (tool, 0));
            shown.2.push(ticking.or_else(|| at.and_then(tool)));
        }
        shown
    }

    /// What joins each of `wrapped_rows` to the row before it in a copy: a newline where its line
    /// breaks, else what the wrap took out there.
    pub(crate) fn row_joins(&self, width: u16) -> Vec<&'static str> {
        let rows = self.rows_of_lines(width).into_iter();
        rows.map(|(.., join, _)| join).collect()
    }

    /// The line that shows `row` of `wrapped_rows`; a card's rows show none.
    pub(super) fn line_at(&self, width: u16, row: usize) -> Option<&ChatLine> {
        self.lines.get(self.rows_of_lines(width).get(row)?.2?)
    }

    /// The item whose line shows `row` of `wrapped_rows`, when lines open under it.
    pub(super) fn opener_at(&self, width: u16, row: usize) -> Option<String> {
        let line = self.line_at(width, row)?;
        let item = line.item.as_ref()?;
        let opens = self
            .lines
            .iter()
            .any(|under| under.under.as_ref() == Some(item));
        opens.then(|| item.clone())
    }

    /// The rows of `wrapped_rows` that end in an open or closed mark, or stand for a folded run.
    pub(super) fn mark_rows(&self, width: u16) -> Vec<usize> {
        let rows = self.rows_of_lines(width);
        let openers = self.openers();
        let folds = self.folds(&openers);
        let opens = |line: usize| {
            let item = self.lines[line].item.as_deref();
            item.is_some_and(|item| openers.contains_key(item))
        };
        let last = |at: usize| rows.get(at + 1).map(|next| next.2) != Some(rows[at].2);
        let marked = |&at: &usize| {
            rows[at]
                .2
                .is_some_and(|line| opens(line) || folds[line] > 1)
                && last(at)
        };
        (0..rows.len()).filter(marked).collect()
    }

    /// The text of `wrapped_rows`, each closed run's row with its whole first line, as search and
    /// copy read it.
    pub(crate) fn whole_rows(&self, width: u16) -> Vec<String> {
        let openers = self.openers();
        let whole = |at: Option<usize>| {
            let line = &self.lines[at?];
            let mark = self.opener_mark(line, &openers)?;
            (line.tool.is_none() && mark != OPEN).then(|| closed(&line.text, &mark, usize::MAX))
        };
        let folds = self.folds(&openers);
        let rows = self.rows_of_lines(width).into_iter();
        rows.map(|(row, _, at, ..)| {
            at.and_then(|at| whole(Some(at)).or_else(|| self.folded_whole(at, &folds)))
                .unwrap_or(row)
        })
        .collect()
    }

    fn folded_whole(&self, at: usize, folds: &[usize]) -> Option<String> {
        let count = *folds.get(at)?;
        if count < 2 {
            return None;
        }
        let first = self.lines[at].tool.as_deref()?;
        let mut subjects = vec![first.subject.clone()];
        for line in &self.lines[at + 1..] {
            if subjects.len() == count {
                break;
            }
            let Some(tool) = line.tool.as_deref() else {
                continue;
            };
            if tool.state == ToolState::Done && tool.verb == first.verb {
                subjects.push(tool.subject.clone());
            }
        }
        let shown = Tool {
            subject: subjects.join("  "),
            ..first.clone()
        };
        Some(shown.row(None, usize::MAX).0)
    }

    /// The items other lines open under, each with the text lines of those that open under it.
    fn openers(&self) -> RapidHashMap<&str, usize> {
        let mut openers = RapidHashMap::new();
        for line in &self.lines {
            if let Some(item) = line.under.as_deref() {
                *openers.entry(item).or_default() += line.text.lines().count();
            }
        }
        openers
    }

    /// Opens a closed item and closes an open one.
    pub(super) fn toggle(&mut self, item: String) {
        if !self.open.remove(&item) {
            self.open.insert(item);
        }
    }

    /// Opens or closes the last line that others open under.
    pub(super) fn toggle_newest(&mut self) {
        let openers = self.openers();
        let newest = self.lines.iter().rev().find_map(|line| {
            line.item
                .as_deref()
                .filter(|item| openers.contains_key(item))
        });
        if let Some(item) = newest.map(str::to_string) {
            self.toggle(item);
        }
    }

    /// `wrapped_rows`, each with the index of the line it shows, its marks and its join; a card's
    /// rows have neither line nor marks. A line under a closed item shows no rows, nor does the
    /// blank after it; a line that others open under ends in its open or closed mark, and
    /// closed keeps to one row; a run of finished tool rows folds into its first.
    /// Whether the queue lists the message sent as `request`.
    pub(crate) fn lists(&self, request: &str) -> bool {
        self.queued.iter().any(|entry| entry.request_id == request)
    }

    /// An own line whose message is a strip row (Lean `inStrip`), which draws nothing.
    fn stripped(&self, line: &ChatLine) -> bool {
        let request = line.item.as_deref().and_then(|item| item.strip_prefix(OWN));
        request.is_some_and(|request| {
            self.lists(request) || self.unsent.iter().any(|unsent| unsent.request == request)
        })
    }

    fn rows_of_lines(&self, width: u16) -> Vec<LineRow<'_>> {
        let mut cards = self.cards(usize::from(width)).into_iter().peekable();
        let mut wrapped = self.wrapped.0.borrow_mut();
        let (wrapped_at, seen) = &mut *wrapped;
        if *wrapped_at != width {
            *wrapped_at = width;
            seen.clear();
        }
        seen.truncate(self.lines.len());
        let openers = self.openers();
        let folds = self.folds(&openers);
        let mut rows = Vec::new();
        let mut runs = self.runs_after(None);
        let mut hid = false;
        for (at, line) in self.lines.iter().enumerate() {
            while let Some((_, card)) = cards.next_if(|(before, _)| *before == at) {
                rows.extend(card.into_iter().map(card_row));
            }
            if *line != blank() {
                run_rows(std::mem::take(&mut runs), width, &mut rows);
            }
            runs.extend(self.runs_after(Some(line)));
            let closed = line
                .under
                .as_deref()
                .is_some_and(|item| !self.open.contains(item));
            let stripped = self.stripped(line);
            let hidden = closed || stripped || (hid && *line == blank()) || folds[at] == 0;
            hid = closed || stripped;
            let mark = self.opener_mark(line, &openers);
            if !matches!(seen.get(at), Some((was, marked, _)) if was == line && *marked == mark) {
                let shown = line_rows(line, mark.as_deref(), usize::from(width));
                let fresh = (line.clone(), mark, shown);
                match seen.get_mut(at) {
                    Some(slot) => *slot = fresh,
                    None => seen.push(fresh),
                }
            }
            if hidden {
                continue;
            }
            match (&line.tool, folds[at]) {
                (Some(tool), count @ 2..) => {
                    let (row, marks) = folded(tool, count, usize::from(width));
                    rows.push((row, line.tone, Some(at), marks, "\n", None));
                }
                _ => rows.extend(seen[at].2.iter().map(|(row, tone, marks, join)| {
                    (row.clone(), *tone, Some(at), marks.clone(), *join, None)
                })),
            }
        }
        rows.extend(cards.flat_map(|(_, card)| card).map(card_row));
        runs.extend(self.runs.iter().filter(|run| !self.anchored(run)));
        run_rows(runs, width, &mut rows);
        if let Some(recap) = &self.recap {
            let shown = joined_rows(recap, usize::from(width)).into_iter();
            rows.extend(
                shown.map(|(row, marks, join)| (row, Tone::Faint, None, marks, join, None)),
            );
        }
        rows
    }

    /// The runs that followed `line`, or with none, that ran before any line.
    fn runs_after(&self, line: Option<&ChatLine>) -> Vec<&ShellRun> {
        let follows = |run: &&ShellRun| match (run.after.as_deref(), line) {
            (None, None) => true,
            (Some(after), Some(line)) => keyed(line, after),
            _ => false,
        };
        self.runs.iter().filter(follows).collect()
    }

    /// Whether the line a run followed is still shown.
    fn anchored(&self, run: &ShellRun) -> bool {
        let after = run.after.as_deref();
        after.is_none_or(|after| self.lines.iter().any(|line| keyed(line, after)))
    }

    /// How many lines each line's row stands for: a run of finished tool rows of one verb, with
    /// only blank lines between them and none opening others, shows as its first; the rest, and
    /// the blanks between, show nothing.
    fn folds(&self, openers: &RapidHashMap<&str, usize>) -> Vec<usize> {
        let folding = |at: usize| {
            let line = &self.lines[at];
            let opens = line
                .item
                .as_deref()
                .is_some_and(|item| openers.contains_key(item));
            let done = line
                .tool
                .as_ref()
                .filter(|tool| tool.state == ToolState::Done);
            done.filter(|_| !opens).map(|tool| tool.verb.as_str())
        };
        let mut counts = vec![1; self.lines.len()];
        let mut head: Option<(usize, &str)> = None;
        let mut last = 0;
        for (at, line) in self.lines.iter().enumerate() {
            if *line == blank() {
                continue;
            }
            match (head, folding(at)) {
                (Some((first, was)), Some(verb)) if was == verb => {
                    counts[first] += 1;
                    counts[last + 1..=at].fill(0);
                }
                (_, verb) => head = verb.map(|verb| (at, verb)),
            }
            last = at;
        }
        counts
    }

    /// The open or closed mark of a line that others open under.
    fn opener_mark(&self, line: &ChatLine, openers: &RapidHashMap<&str, usize>) -> Option<String> {
        let (item, &hidden) = line
            .item
            .as_deref()
            .and_then(|item| openers.get_key_value(item))?;
        // No-break spaces keep the label on its mark's row: `wrap` breaks only at spaces, and a
        // copy strips only the mark's row, so a label wrapped past it would be copied.
        Some(match (self.open.contains(*item), hidden) {
            (true, _) => OPEN.to_string(),
            (false, 1) => "▸\u{a0}1\u{a0}line".to_string(),
            (false, n) => format!("▸\u{a0}{n}\u{a0}lines"),
        })
    }

    /// Lean `ClientOptimisticSend.land`. The session's row of a message this shell sent replaces
    /// its own line in place, and drops any line told before under the row's item (the turn's
    /// live text, or the row read without its request). Otherwise a seen item replaces its line,
    /// and an unseen one adds its line and a blank: under the item it opens under, after the
    /// lines already there, or else before the own lines that end the tab.
    pub(super) fn put(&mut self, line: ChatLine) {
        let seen = line.item.as_deref().and_then(|item| self.item_line(item));
        let own = line.request.as_deref().filter(|_| line.tone == Tone::You);
        if let Some(own) = own.and_then(|request| self.item_line(&own_item(request))) {
            self.lines[own] = line;
            if let Some(copy) = seen {
                let blank_after = self.lines.get(copy + 1) == Some(&blank());
                self.lines.drain(copy..=copy + usize::from(blank_after));
            }
            return;
        }
        if let Some(index) = seen {
            self.lines[index] = line;
            return;
        }
        let parent = line.under.as_deref();
        let opener = parent.and_then(|parent| self.item_line(parent));
        let at = opener.map_or(self.waiting_from(), |opener| {
            let under = |shown: &ChatLine| *shown == blank() || shown.under.as_deref() == parent;
            let past = self.lines[opener + 1..]
                .iter()
                .take_while(|shown| under(shown));
            opener + 1 + past.count()
        });
        self.lines.splice(at..at, [line, blank()]);
    }

    /// Where the own lines that end the tab begin, each with its blank.
    fn waiting_from(&self) -> usize {
        let mut at = self.lines.len();
        while at >= 2 && self.lines[at - 1] == blank() && is_own(&self.lines[at - 2]) {
            at -= 2;
        }
        at
    }

    /// Lean `ClientOptimisticSend.reopen`: the session's lines, then each own line they hold no
    /// row for, in order.
    pub(super) fn reopen(&mut self, lines: Vec<ChatLine>) {
        let held = |own: &ChatLine| {
            let rows = lines
                .iter()
                .filter(|row| row.tone == Tone::You)
                .filter_map(|row| row.request.as_deref());
            rows.map(own_item)
                .any(|item| own.item.as_ref() == Some(&item))
        };
        let waiting: Vec<ChatLine> = std::mem::take(&mut self.lines)
            .into_iter()
            .filter(|line| is_own(line) && !held(line))
            .collect();
        self.lines = lines;
        self.lines
            .extend(waiting.into_iter().flat_map(|line| [line, blank()]));
    }

    /// The told rows become `rows`, and the selection follows its row (`reselect`).
    pub(super) fn set_running(&mut self, rows: Vec<Running>) {
        let key = self.selected_row().map(|row| row.key());
        self.running = rows;
        self.forget_unfailed();
        self.reselect(key);
    }

    pub(super) fn set_agent(&mut self, agent: &Agent) {
        self.agent = agent.name.clone();
        self.agent_id = agent.id.clone();
        self.agent_known = true;
    }

    pub(super) fn item_line(&self, item: &str) -> Option<usize> {
        self.lines
            .iter()
            .position(|line| line.item.as_deref() == Some(item))
    }
}

/// Whether `line` is the line keyed `key`: its item, or your own line's item for the message it
/// shows, which the session's row of it took over.
fn keyed(line: &ChatLine, key: &str) -> bool {
    line.item.as_deref() == Some(key)
        || line
            .request
            .as_deref()
            .is_some_and(|request| own_item(request) == key)
}

fn card_row<'a>((row, tone, marks): (String, Tone, Marks)) -> LineRow<'a> {
    (row, tone, None, marks, "\n", None)
}

/// Each of `runs`' rows, then a blank row.
fn run_rows<'a>(runs: Vec<&'a ShellRun>, width: u16, rows: &mut Vec<LineRow<'a>>) {
    for run in runs {
        let shown = run.rows(width).into_iter().enumerate();
        rows.extend(shown.map(|(at, (row, tone, marks))| {
            (row, tone, None, marks, "\n", (at == 0).then_some(run))
        }));
        rows.push(card_row((String::new(), Tone::Plain, Marks::new())));
    }
}

/// The rows `line` shows in `width` columns. A tool's line is one row, and a line that others open
/// under ends in its open or closed `mark`: closed, it keeps to its first line, cut to fit. The
/// row that says your message was not sent is del.
pub(super) fn line_rows(line: &ChatLine, mark: Option<&str>, width: usize) -> Vec<Row> {
    if let Some(tool) = &line.tool {
        let (row, marks) = tool.row(mark, width);
        return vec![(row, line.tone, marks, "\n")];
    }
    let text = match mark {
        None => Cow::Borrowed(line.text.as_str()),
        Some(OPEN) => Cow::Owned(format!("{}  {OPEN}", line.text)),
        Some(mark) => Cow::Owned(closed(&line.text, mark, width)),
    };
    let rows = match line.tone {
        Tone::Reply => return reply_rows(&text, width),
        Tone::You => bubble(&text, width),
        _ => joined_rows(&text, width),
    };
    let failed = says_not_sent(line).then(|| rows.iter().rposition(|(.., join)| *join == "\n"));
    let failed = failed.flatten().unwrap_or(rows.len());
    let rows = rows.into_iter().enumerate();
    rows.map(|(at, (row, mut marks, join))| {
        if at >= failed {
            let indent = row.len() - row.trim_start().len();
            let cells = indent..Span::raw(row.as_str()).width();
            // Marks apply in order, so a link in the reason keeps its colour.
            marks.insert(0, (cells, Look::toned(Tone::Del)));
        }
        (row, line.tone, marks, join)
    })
    .collect()
}

/// A closed line: its first line, `…` where more follow, cut to fit `room` with its `mark`.
fn closed(text: &str, mark: &str, room: usize) -> String {
    let mut lines = text.lines();
    let mut first = lines.next().unwrap_or_default().to_string();
    if lines.next().is_some() {
        first.push('…');
    }
    let room = room.saturating_sub(Span::raw(mark).width() + 2);
    format!("{}  {mark}", clip(&first, room))
}

/// A reply's rows as its markdown shows it, each table drawn in place of its lines, and each code
/// block on its own rows with a row of padding above, its language at the right, and below.
fn reply_rows(text: &str, width: usize) -> Vec<Row> {
    let (shown, marks, tables, blocks) = markdown::render(text);
    let mut rows = Vec::new();
    let mut line_start = 0;
    for line in shown.split('\n') {
        let line_end = line_start + line.len();
        let starts = tables
            .iter()
            .find(|table| (line_start..=line_end).contains(&table.range.start));
        let inside = tables
            .iter()
            .any(|table| table.range.start < line_start && line_start < table.range.end);
        let block = blocks
            .iter()
            .find(|block| block.range.start <= line_end && line_start < block.range.end);
        if let Some(table) = starts {
            let cells: Vec<Vec<(&str, usize)>> = table
                .rows
                .iter()
                .map(|row| row.iter().map(|cell| trimmed(&shown, cell)).collect())
                .collect();
            let drawn = table_rows(&cells, &marks, width).into_iter();
            rows.extend(drawn.map(|(row, marks)| (row, Tone::Reply, marks, "\n")));
        } else if let Some(block) = block {
            if line_start <= block.range.start {
                rows.push(match block.lang.as_str() {
                    "" => (String::new(), Tone::Code, Marks::new(), ""),
                    lang => {
                        let at = width.saturating_sub(Span::raw(lang).width());
                        let label = vec![(at..width, Look::toned(Tone::Label))];
                        (format!("{:at$}{lang}", ""), Tone::Code, label, COPY_SKIP)
                    }
                });
            }
            let code = marked_rows(line, line_start, &marks, width).into_iter();
            rows.extend(code.map(|(row, marks, join)| (row, Tone::Code, marks, join)));
            if line_end + 1 >= block.range.end {
                rows.push((String::new(), Tone::Code, Marks::new(), ""));
            }
        } else if !inside {
            let shown = marked_rows(line, line_start, &marks, width).into_iter();
            rows.extend(shown.map(|(row, marks, join)| (row, Tone::Reply, marks, join)));
        }
        line_start = line_end + 1;
    }
    rows
}

/// The text of `range` in `text` without the spaces around it, and where it starts.
fn trimmed<'a>(text: &'a str, range: &Range<usize>) -> (&'a str, usize) {
    let cell = &text[range.clone()];
    let start = range.start + cell.len() - cell.trim_start().len();
    (cell.trim(), start)
}

/// Expand tabs and drop the control characters the buffer skips before wrapping a row.
pub(crate) fn drawn(text: &str) -> Cow<'_, str> {
    if !text.contains(char::is_control) {
        return Cow::Borrowed(text);
    }
    let mut text = expand_tabs(text).into_owned();
    text.retain(|c| !c.is_control());
    Cow::Owned(text)
}

/// `line`, as [`drawn`], at byte `start` of the text `marks` are ranges of, wrapped in `width`
/// columns: each row with its marks as display columns of the row, and what joins it to the row
/// before in a copy, a newline for the first, a space where the wrap took spaces out and nothing
/// where it broke a word. The URLs of `line` are marked as links after `marks`, found before the
/// wrap so that each row of a broken one is marked.
pub(super) fn marked_rows(
    line: &str,
    start: usize,
    marks: &Marks,
    width: usize,
) -> Vec<(String, Marks, &'static str)> {
    let links = links::marks(line).map(|(url, look)| (start + url.start..start + url.end, look));
    let links: Marks = links.collect();
    let mut rows = Vec::new();
    let mut end = 0;
    for row in wrap(line, width) {
        let at = end + line[end..].find(row.as_str()).unwrap_or(0);
        let join = match at {
            _ if rows.is_empty() => "\n",
            at if at > end => " ",
            _ => "",
        };
        end = at + row.len();
        let (from, to) = (start + at, start + end);
        let cells = |at: usize| Span::raw(&row[..at - from]).width();
        let marked = marks
            .iter()
            .chain(&links)
            .filter(|(range, _)| range.start < to && range.end > from)
            .map(|(range, look)| {
                (
                    cells(range.start.max(from))..cells(range.end.min(to)),
                    *look,
                )
            })
            .collect();
        rows.push((row, marked, join));
    }
    rows
}

/// `text`'s lines wrapped in `width` columns, each row with its links' marks and what joins it to
/// the row before.
pub(super) fn joined_rows(text: &str, width: usize) -> Vec<(String, Marks, &'static str)> {
    marked_lines(text, &Marks::new(), width)
}

/// [`marked_rows`] of each of `text`'s lines, `marks` being ranges of `text` as [`drawn`].
pub(super) fn marked_lines(
    text: &str,
    marks: &Marks,
    width: usize,
) -> Vec<(String, Marks, &'static str)> {
    let mut start = 0;
    let lines = text.split('\n').flat_map(|line| {
        let line = drawn(line);
        start += line.len();
        marked_rows(&line, start - line.len(), marks, width)
    });
    lines.collect()
}

/// `text` within `room` columns, ending in `…` where it is cut.
pub fn clip(text: &str, room: usize) -> String {
    let text = expand_tabs(text);
    if Span::raw(text.as_ref()).width() <= room {
        return text.into_owned();
    }
    let mut kept = String::new();
    let mut used = 0;
    for grapheme in Span::raw(text.as_ref()).styled_graphemes(Style::new()) {
        let cell = Span::raw(grapheme.symbol).width();
        if used + cell + 1 > room {
            break;
        }
        kept.push_str(grapheme.symbol);
        used += cell;
    }
    kept.push('…');
    kept
}

/// `path` within `room` columns, cut in the middle: its first segment, `…`, and as many of its
/// last segments as fit; else `…/` and its last segment; else cut at the end.
pub fn shorten_path(path: &str, room: usize) -> String {
    let path = expand_tabs(path);
    let path = path.as_ref();
    let segments: Vec<&str> = path.split('/').collect();
    let (first, count) = (segments[0], segments.len());
    let middle = (1..count.saturating_sub(1))
        .rev()
        .map(|kept| format!("{first}/…/{}", segments[count - kept..].join("/")));
    let last = (count > 1).then(|| format!("…/{}", segments[count - 1]));
    std::iter::once(path.to_string())
        .chain(middle)
        .chain(last)
        .find(|shown| Span::raw(shown.as_str()).width() <= room)
        .unwrap_or_else(|| clip(path, room))
}

/// Breaks at the last space that fits, dropping the spaces there, and inside a word only when the row holds no
/// space past its indent. Breaks fall between grapheme clusters, the units `Buffer` draws.
pub(crate) fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    let (mut row, mut used, mut broke) = (String::new(), 0, false);
    for grapheme in Span::raw(text).styled_graphemes(Style::new()) {
        let cell = Span::raw(grapheme.symbol).width();
        if broke && row.is_empty() && grapheme.symbol == " " {
            continue;
        }
        if used + cell > width && used > 0 {
            broke = true;
            if grapheme.symbol == " " {
                rows.push(std::mem::take(&mut row).trim_end().to_string());
                used = 0;
                continue;
            }
            let space = row.rfind(' ').filter(|&at| !row[..at].trim().is_empty());
            let rest = space.map_or(String::new(), |at| {
                row.split_off(at).trim_start().to_string()
            });
            rows.push(std::mem::replace(&mut row, rest).trim_end().to_string());
            used = Span::raw(row.as_str()).width();
        }
        row.push_str(grapheme.symbol);
        used += cell;
    }
    rows.push(row);
    rows
}

/// The columns your message's text wraps to in a conversation `width` columns wide.
pub(super) fn bubble_room(width: usize) -> usize {
    (width * 3 / 4).min(width.saturating_sub(4)).max(1)
}

/// Padded on the left so one block of text ends at the right edge, with a blank row above and
/// below for its tint, which a copy leaves out. Padding in the text keeps search columns right.
pub(super) fn bubble(text: &str, width: usize) -> Vec<(String, Marks, &'static str)> {
    let rows = joined_rows(text, bubble_room(width));
    let widest = rows
        .iter()
        .map(|(row, ..)| Span::raw(row.as_str()).width())
        .max();
    let left = width.saturating_sub(widest.unwrap_or(0));
    let padding = || (String::new(), Marks::new(), "");
    let rows = rows.into_iter().map(|(row, mut marks, join)| {
        for (cells, _) in &mut marks {
            *cells = cells.start + left..cells.end + left;
        }
        (format!("{:left$}{row}", ""), marks, join)
    });
    std::iter::once(padding())
        .chain(rows)
        .chain([padding()])
        .collect()
}

/// The sample's changes come after its read and before its run.
pub fn sample_chat() -> Vec<ChatLine> {
    let chat = CHAT.iter().map(|&(text, tone)| ChatLine {
        text: text.to_string(),
        tone,
        item: None,
        change: None,
        under: None,
        tool: None,
        request: None,
    });
    let tool = |verb: &str, subject: &str, state| {
        Tool {
            verb: verb.to_string(),
            subject: subject.to_string(),
            state,
            since: None,
            reason: None,
        }
        .line(None)
    };
    let read = tool("read", "crates/gents-cli/src/cli/args.rs", ToolState::Done);
    let ran = tool("run", "cargo test -p gents-cli", ToolState::Running);
    [chat.collect(), vec![read], changes(), vec![ran, blank()]].concat()
}

/// `spent` in whole seconds as the transcript reads it: `8s`, `1m 23s`, `1h 2m`.
pub fn elapsed(spent: Duration) -> String {
    let secs = spent.as_secs();
    match (secs / 3600, secs / 60 % 60, secs % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s}s"),
        (h, m, _) => format!("{h}h {m}m"),
    }
}

#[cfg(test)]
mod tests {
    use super::{joined_rows, shorten_path, Tool, ToolState};

    #[test]
    fn a_line_with_a_tab_wraps_into_the_rows_the_buffer_draws() {
        let rows = joined_rows("\tbcé d\u{7}", 7);
        assert_eq!(
            rows,
            [
                ("    bcé".to_string(), Vec::new(), "\n"),
                ("d".to_string(), Vec::new(), " ")
            ]
        );
    }

    #[test]
    fn tool_rows_shorten_paths_in_the_middle_and_clip_commands() {
        let tool = |verb: &str, subject: &str| Tool {
            verb: verb.to_string(),
            subject: subject.to_string(),
            state: ToolState::Done,
            since: None,
            reason: None,
        };
        let path = "crates/gents-cli/src/cli/args.rs";
        assert_eq!(
            tool("read", path).row(None, 30).0,
            "✓ read  crates/…/cli/args.rs"
        );
        let wide = "docs/設計/メモ/args.rs";
        assert_eq!(tool("edit", wide).row(None, 24).0, "✓ edit  docs/…/args.rs");
        let command = "cargo test -p gents-cli --lib";
        assert_eq!(tool("run", command).row(None, 20).0, "✓ run   cargo test …");
        assert_eq!(tool("run", "a\tb").row(None, 14).0, "✓ run   a    b");
    }

    #[test]
    fn paths_shorten_in_the_middle() {
        let path = "crates/gents-cli/src/cli/args.rs";
        assert_eq!(shorten_path(path, 40), path);
        assert_eq!(shorten_path(path, 22), "crates/…/cli/args.rs");
        assert_eq!(shorten_path(path, 12), "…/args.rs");
        assert_eq!(shorten_path("docs/設計/メモ/args.rs", 16), "docs/…/args.rs");
        assert_eq!(shorten_path("args.rs", 4), "arg…");
    }
}
