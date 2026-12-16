use std::ops::Range;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Clear, Widget};

use super::{block, theme};
use crate::app::selection::Selection;
use crate::app::transcript::wrap;
use crate::layout::{inside, PAD_X, PAD_Y};
use crate::sample::Tone;

/// An approval, a question or a mailbox item as the conversation shows it: `choices` are labels
/// and their descriptions, `selected` is the one enter picks, and `scroll` is the first body row
/// shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Panel {
    pub title: String,
    pub meta: String,
    pub right: String,
    pub body: Vec<(String, Tone)>,
    pub choices: Vec<(String, String)>,
    pub selected: usize,
    pub scroll: usize,
}

/// A panel's rows inside its padding: the title's, the body's, each keeping its line's tone,
/// and the choices', each with the choice it belongs to. Each wraps; a choice's later rows line
/// up under its label.
struct Rows {
    title: Vec<String>,
    body: Vec<(String, Tone)>,
    choices: Vec<(usize, String)>,
}

fn width(text: &str) -> usize {
    Span::raw(text).width()
}

fn rows(panel: &Panel, room: u16) -> Rows {
    let room = usize::from(room);
    let right = match width(&panel.right) {
        0 => 0,
        right => right + 2,
    };
    let body = panel.body.iter().flat_map(|(text, tone)| {
        let rows = wrap(text, room).into_iter();
        rows.map(move |row| (row, *tone))
    });
    let choices = panel
        .choices
        .iter()
        .enumerate()
        .flat_map(|(at, (label, _))| {
            let lead = format!("  {} ", at + 1);
            let indent = " ".repeat(width(&lead));
            let rows = wrap(label, room.saturating_sub(indent.len()).max(1)).into_iter();
            let leads = std::iter::once(lead).chain(std::iter::repeat(indent));
            leads.zip(rows).map(move |(lead, row)| (at, lead + &row))
        });
    Rows {
        title: wrap(&panel.title, room.saturating_sub(right).max(1)),
        body: body.collect(),
        choices: choices.collect(),
    }
}

/// How many rows `panel` takes at `width`: its padding, the title, then the body and the
/// choices, each that has rows after a blank one.
pub(crate) fn height(panel: &Panel, width: u16) -> u16 {
    let rows = rows(panel, width.saturating_sub(2 * PAD_X));
    let parts = [rows.body.len(), rows.choices.len()].into_iter();
    let below: usize = parts.filter(|&rows| rows > 0).map(|rows| rows + 1).sum();
    let rows = u16::try_from(rows.title.len() + below).unwrap_or(u16::MAX);
    rows.saturating_add(2 * PAD_Y)
}

/// The row the choices start on inside `inner`: the last rows, under the title, and a blank row
/// after it where there is room.
fn choices_top(inner: Rect, rows: &Rows) -> u16 {
    let below_title = inner.y + rows.title.len() as u16;
    let choices = u16::try_from(rows.choices.len()).unwrap_or(u16::MAX);
    inner.bottom().saturating_sub(choices).max(below_title)
}

/// The rows the body takes inside `inner`: under the title and a blank, down to a blank above the
/// choices.
fn body_rows(inner: Rect, rows: &Rows) -> Range<u16> {
    let start = inner.y + rows.title.len() as u16 + 1;
    if rows.choices.is_empty() {
        return start..inner.bottom();
    }
    let top = choices_top(inner, rows);
    let with_blank = top.saturating_sub(1);
    let end = if with_blank.saturating_sub(start) >= 2 || top.saturating_sub(start) < 2 {
        with_blank
    } else {
        top
    };
    start..end
}

/// How far a body of `total` rows scrolls in `room` rows: none when it fits, one row at a time
/// in a one-row window, and otherwise until the remaining rows fill the window.
fn scrolls(room: usize, total: usize) -> usize {
    if room == 0 || total <= room {
        0
    } else if room == 1 {
        total - 1
    } else {
        total - room
    }
}

struct Layout {
    inner: Rect,
    rows: Rows,
    room: usize,
    shown: Range<u16>,
    top: u16,
    scroll: usize,
    kept: usize,
    cut: usize,
    marker: Option<u16>,
    column: usize,
}

fn layout(area: Rect, panel: &Panel) -> Layout {
    let inner = inside(area);
    let rows = rows(panel, inner.width);
    let room = usize::from(inner.width);
    let shown = body_rows(inner, &rows);
    let top = choices_top(inner, &rows);
    let fit = shown.len();
    let scroll = panel.scroll.min(scrolls(fit, rows.body.len()));
    let remaining = rows.body.len() - scroll;
    let kept = match remaining > fit {
        true => fit.saturating_sub(1),
        false => remaining,
    };
    let cut = remaining - kept;
    let marker = match fit {
        0 => (shown.start > 0 && cut > 0).then(|| shown.start - 1),
        _ => (cut > 0).then(|| shown.end - 1),
    };
    let column = rows
        .choices
        .iter()
        .map(|(_, row)| width(row))
        .max()
        .unwrap_or(0)
        + 2;
    Layout {
        inner,
        rows,
        room,
        shown,
        top,
        scroll,
        kept,
        cut,
        marker,
        column,
    }
}

struct Canvas {
    rows: Vec<Vec<Option<String>>>,
    width: usize,
}

impl Canvas {
    fn new(height: usize, width: usize) -> Self {
        Self {
            rows: vec![vec![Some(" ".to_string()); width]; height],
            width,
        }
    }

    fn put(&mut self, row: usize, column: usize, text: &str, room: usize) {
        let Some(line) = self.rows.get_mut(row) else {
            return;
        };
        let mut at = column;
        let limit = (column + room).min(self.width);
        for grapheme in Span::raw(text).styled_graphemes(Style::new()) {
            let cells = Span::raw(grapheme.symbol).width();
            if at >= limit || at + cells > limit {
                break;
            }
            if let Some(cell) = line.get_mut(at) {
                *cell = Some(grapheme.symbol.to_string());
            }
            for cell in line.iter_mut().skip(at + 1).take(cells.saturating_sub(1)) {
                *cell = None;
            }
            at += cells;
        }
    }

    fn text(self) -> Vec<String> {
        self.rows
            .into_iter()
            .map(|row| row.into_iter().flatten().collect())
            .collect()
    }
}

/// The panel's visible rows as text, so a drag over the prompt copies what it shows.
pub(crate) fn text_rows(panel: &Panel, area: Rect) -> Vec<String> {
    let layout = layout(area, panel);
    let height = usize::from(layout.inner.height);
    let mut canvas = Canvas::new(height, layout.room);
    for (at, row) in layout.rows.title.iter().enumerate() {
        canvas.put(at, 0, row, layout.room);
    }
    let right_x = layout.room.saturating_sub(width(&panel.right));
    if !panel.meta.is_empty() {
        let last = layout.rows.title.len().saturating_sub(1);
        let end = width(
            layout
                .rows
                .title
                .get(last)
                .map(String::as_str)
                .unwrap_or(""),
        )
        .min(layout.room);
        let stop = if layout.rows.title.len() == 1 && !panel.right.is_empty() {
            right_x.saturating_sub(2)
        } else {
            layout.room
        };
        canvas.put(
            last,
            end,
            &format!("  {}", panel.meta),
            stop.saturating_sub(end),
        );
    }
    canvas.put(
        0,
        right_x,
        &panel.right,
        layout.room.saturating_sub(right_x),
    );
    let body = &layout.rows.body[layout.scroll..];
    for ((text, _), y) in body.iter().take(layout.kept).zip(layout.shown.clone()) {
        canvas.put(usize::from(y - layout.inner.y), 0, text, layout.room);
    }
    if let Some(marker) = layout
        .marker
        .filter(|marker| *marker < layout.top.min(layout.inner.bottom()))
    {
        let text = if layout.cut == 1 {
            "… 1 more line".to_string()
        } else {
            format!("… {} more lines", layout.cut)
        };
        canvas.put(
            usize::from(marker.saturating_sub(layout.inner.y)),
            0,
            &text,
            layout.room,
        );
    }
    let mut seen = None;
    for ((at, row), y) in layout
        .rows
        .choices
        .iter()
        .zip(layout.top..layout.inner.bottom())
    {
        let first = seen != Some(*at);
        seen = Some(*at);
        canvas.put(usize::from(y - layout.inner.y), 0, row, layout.room);
        if first {
            let about = &panel.choices[*at].1;
            if !about.is_empty() && layout.column < layout.room {
                canvas.put(
                    usize::from(y - layout.inner.y),
                    layout.column,
                    about,
                    layout.room - layout.column,
                );
            }
        }
    }
    canvas.text()
}

pub(crate) fn selection_text(panel: &Panel, area: Rect, selection: Selection) -> String {
    let rows = text_rows(panel, area)
        .into_iter()
        .map(|text| (text, Tone::Plain))
        .collect::<Vec<_>>();
    selection.text(&rows, &[])
}

pub(crate) fn highlight_selection(buf: &mut Buffer, area: Rect, selection: Selection) {
    let inner = inside(area);
    let ((top, from), (bottom, to)) = selection.ordered();
    for y in inner.top()..inner.bottom() {
        let row = usize::from(y - inner.top());
        if !(top..=bottom).contains(&row) {
            continue;
        }
        let left = if row == top { from } else { 0 };
        let right = if row == bottom { to + 1 } else { inner.width };
        let width = right.min(inner.width).saturating_sub(left);
        buf.set_style(
            Rect::new(inner.x + left, y, width, 1),
            Style::new().add_modifier(Modifier::REVERSED),
        );
    }
}

/// How many rows `area` shows of `panel`'s body at once, and how far it scrolls.
pub(crate) fn body_fit(area: Rect, panel: &Panel) -> (usize, usize) {
    let inner = inside(area);
    let rows = rows(panel, inner.width);
    let room = body_rows(inner, &rows).len();
    (room, scrolls(room, rows.body.len()))
}

/// The choice `panel` draws on row `y` of `area`.
pub(crate) fn choice_at(area: Rect, panel: &Panel, y: u16) -> Option<usize> {
    let inner = inside(area);
    let rows = rows(panel, inner.width);
    let at = y.checked_sub(choices_top(inner, &rows))?;
    let choice = rows.choices.get(usize::from(at)).map(|&(choice, _)| choice);
    choice.filter(|_| y < inner.bottom())
}

/// A `FIELD` block, barred while `focused`: the title in heading bold with its meta after it and
/// `right` at the end, the body, then the choices, `n label`, with their descriptions on one
/// column. While focused the selected one's first row leads with `›` in brand bold. A short area
/// shows the body from `scroll`, with a row saying how much more is cut below, then cuts the blank
/// rows. A body with no room for a line beside that row hides whole, and the row under the title
/// says so where the body has none.
pub(crate) fn draw(buf: &mut Buffer, area: Rect, panel: &Panel, focused: bool) {
    Clear.render(area, buf);
    let inner = block(buf, area, theme::FIELD, focused);
    let layout = layout(area, panel);
    let rows = &layout.rows;
    let room = layout.room;
    let subtle = Style::new().fg(theme::SUBTLE);
    let heading = Style::new().fg(theme::HEADING).add_modifier(Modifier::BOLD);
    let mut end = inner.x;
    for (row, y) in rows.title.iter().zip(inner.y..inner.bottom()) {
        (end, _) = buf.set_stringn(inner.x, y, row, room, heading);
    }
    let right_x = inner.right().saturating_sub(width(&panel.right) as u16);
    let last = inner.y + (rows.title.len() as u16).saturating_sub(1);
    if !panel.meta.is_empty() && last < inner.bottom() {
        let stop = match last == inner.y && !panel.right.is_empty() {
            true => right_x.saturating_sub(2),
            false => inner.right(),
        };
        let left = usize::from(stop.saturating_sub(end));
        buf.set_stringn(end, last, format!("  {}", panel.meta), left, subtle);
    }
    buf.set_stringn(right_x, inner.y, &panel.right, room, subtle);

    let body = &rows.body[layout.scroll..];
    for ((text, tone), y) in body.iter().take(layout.kept).zip(layout.shown.clone()) {
        buf.set_stringn(inner.x, y, text, room, theme::tone(*tone));
    }
    if let Some(marker) = layout
        .marker
        .filter(|marker| layout.cut > 0 && *marker < layout.top.min(inner.bottom()))
    {
        let lines = if layout.cut == 1 { "line" } else { "lines" };
        let more = format!("… {} more {lines}", layout.cut);
        buf.set_stringn(inner.x, marker, more, room, subtle);
    }
    let chosen = Style::new().fg(theme::BRAND).add_modifier(Modifier::BOLD);
    let mut seen = None;
    for ((at, row), y) in rows.choices.iter().zip(layout.top..inner.bottom()) {
        let first = seen != Some(*at);
        seen = Some(*at);
        match focused && first && *at == panel.selected {
            true => buf.set_stringn(inner.x, y, format!("›{}", &row[1..]), room, chosen),
            false => buf.set_stringn(inner.x, y, row, room, theme::tone(Tone::Secondary)),
        };
        let about = &panel.choices[*at].1;
        if first && !about.is_empty() && layout.column < room {
            let x = inner.x + layout.column as u16;
            buf.set_stringn(x, y, about, room - layout.column, subtle);
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Modifier;

    use super::Panel;
    use crate::app::{App, Pane};
    use crate::draw::{theme, FOCUS_BAR};
    use crate::keys::KeySet::{self, Emacs, Regular, Vim};
    use crate::sample::Tone;
    use crate::source::{Answer, Intent, MailboxEntry, Prompt, PromptSource, Update};
    use crate::testing::{
        buffer, connected, entry, find, press, rows, screen, sent, with_mailbox,
        with_sample_session,
    };

    fn choose(options: &[&str], free_text: bool) -> Answer {
        Answer::Choose {
            options: options.iter().map(|option| option.to_string()).collect(),
            multi_select: false,
            free_text,
            skip: false,
        }
    }

    /// A question `q1` asking which channel ships.
    fn question(answer: Answer) -> Prompt {
        Prompt {
            title: "Which channel ships?".to_string(),
            answer,
            ..entry("q1", "ask").prompt
        }
    }

    /// A connected app on session `s1`, asked `prompt`.
    fn asked(set: KeySet, prompt: Prompt) -> (App, std::sync::mpsc::Receiver<Intent>) {
        let (mut app, intended) = connected(set, 132, 36);
        app.tabs[0].session = Some("s1".to_string());
        app.apply(Update::Prompts {
            session: "s1".to_string(),
            prompts: vec![prompt],
        });
        (app, intended)
    }

    /// `entries` in the mailbox, the first opened from the Mailbox list as `set` opens it.
    fn opened(set: KeySet, entries: Vec<MailboxEntry>) -> App {
        let (mut app, _) = with_mailbox(set, (132, 36), entries);
        let list = match set {
            Regular => "ctrl-y",
            Vim => "esc g m",
            Emacs => "ctrl-x m",
        };
        press(&mut app, &format!("{list} enter"));
        app
    }

    #[test]
    fn a_gate_is_a_panel_with_allow() {
        let app = with_sample_session(App::new(Regular, 132, 36));
        assert_eq!(app.focus, Pane::Panel);
        let (s, buf) = (screen(&app), buffer(&app));
        let (row, column) = find(&s, "Allow Engineer to run").expect("the title");
        assert_eq!(buf[(column, row)].fg, theme::HEADING);
        assert!(buf[(column, row)].modifier.contains(Modifier::BOLD));
        let (choice, _) = find(&s, "› 1 allow").expect("the one choice");
        assert!(choice > row + 1, "a blank row between title and choices");
        assert!(!s
            .iter()
            .any(|row| row.contains("always") || row.contains("deny")));
        for y in row - 1..=choice + 1 {
            assert_eq!(buf[(column - 2, y)].symbol(), FOCUS_BAR, "row {y}");
            assert_eq!(buf[(column, y)].bg, theme::FIELD, "row {y}");
        }
        let (message, _) = find(&s, "> ").expect("the message box");
        assert_ne!(buf[(column - 2, message)].symbol(), FOCUS_BAR);
        assert!(
            message > choice + 2,
            "a blank row between the panel and the box"
        );
    }

    #[test]
    fn a_short_column_keeps_the_panel_whole_as_the_running_rows_give_way() {
        let app = with_sample_session(App::new(Regular, 40, 16));
        let s = screen(&app);
        for text in ["Allow Engineer to run", "test -p gents-cli`?", "› 1 allow"] {
            assert!(find(&s, text).is_some(), "{text}: {s:#?}");
        }
        assert!(
            find(&s, "1 finished").is_none(),
            "a running row that gives way"
        );
    }

    #[test]
    fn a_short_window_shows_every_choice_above_the_running_rows() {
        let mut app = with_sample_session(App::new(Regular, 40, 16));
        let options = ["stable", "beta", "nightly", "canary"];
        app.tabs[0].prompts = vec![question(choose(&options, true))];
        let s = screen(&app);
        for (at, option) in options.iter().chain(&["type your own answer"]).enumerate() {
            let choice = format!("{} {option}", at + 1);
            assert!(find(&s, &choice).is_some(), "{choice}: {s:#?}");
        }
    }

    /// A panel titled `t` whose body is `lines` lines, with one choice.
    fn summarised(lines: usize) -> Panel {
        Panel {
            title: "t".to_string(),
            meta: String::new(),
            right: String::new(),
            body: (1..=lines)
                .map(|n| (format!("line {n}"), Tone::Plain))
                .collect(),
            choices: vec![("allow".to_string(), String::new())],
            selected: 0,
            scroll: 0,
        }
    }

    fn with_choices(lines: usize, choices: usize) -> Panel {
        Panel {
            choices: (1..=choices)
                .map(|n| (format!("choice {n}"), String::new()))
                .collect(),
            ..summarised(lines)
        }
    }

    /// Inside the padding: the title, a blank, then the choice; the body has no room beside its marker.
    #[test]
    fn a_body_with_no_room_beside_its_marker_hides_whole_and_says_so() {
        let area = Rect::new(0, 0, 30, 6);
        let mut buf = Buffer::empty(area);
        super::draw(&mut buf, area, &summarised(5), true);
        let s = rows(&buf);
        assert!(!s.iter().any(|row| row.contains("line ")), "{s:#?}");
        let said = find(&s, "… 5 more lines").map(|(row, _)| row);
        assert_eq!(said, Some(2), "{s:#?}");
        assert!(find(&s, "› 1 allow").is_some(), "{s:#?}");
    }

    #[test]
    fn a_squeezed_panel_drops_the_blank_row_above_its_choices() {
        let area = Rect::new(0, 0, 40, 12);
        let panel = with_choices(5, 6);
        let mut buf = Buffer::empty(area);
        super::draw(&mut buf, area, &panel, true);
        let s = rows(&buf);
        assert_eq!(find(&s, "line 1").map(|(row, _)| row), Some(3), "{s:#?}");
        assert!(
            find(&s, "line 2").is_none(),
            "only one line beside the marker: {s:#?}"
        );
        assert_eq!(
            find(&s, "… 4 more lines").map(|(row, _)| row),
            Some(4),
            "{s:#?}"
        );
        assert_eq!(
            find(&s, "› 1 choice 1").map(|(row, _)| row),
            Some(5),
            "{s:#?}"
        );
    }

    #[test]
    fn a_question_past_nine_commits_a_typed_number_on_enter() {
        let options: Vec<String> = (1..=12).map(|n| format!("option {n}")).collect();
        let options: Vec<&str> = options.iter().map(String::as_str).collect();
        let (mut app, intended) = asked(Vim, question(choose(&options, false)));
        press(&mut app, "1 1");
        let s = screen(&app);
        assert!(find(&s, "› 11 option 11").is_some(), "{s:#?}");
        press(&mut app, "enter");
        assert_eq!(
            sent(&intended),
            [Intent::Reply {
                item: "q1".to_string(),
                source: PromptSource::Notice,
                text: String::new(),
                picks: vec![10],
            }]
        );
    }

    #[test]
    fn a_multi_select_question_past_nine_ticks_typed_numbers() {
        let options: Vec<String> = (1..=12).map(|n| format!("option {n}")).collect();
        let answer = Answer::Choose {
            options,
            multi_select: true,
            free_text: false,
            skip: false,
        };
        let (mut app, intended) = asked(Vim, question(answer));
        press(&mut app, "1 1 enter 1 enter enter");
        assert_eq!(
            sent(&intended),
            [Intent::Reply {
                item: "q1".to_string(),
                source: PromptSource::Notice,
                text: String::new(),
                picks: vec![0, 10],
            }]
        );
    }

    #[test]
    fn the_selected_choice_is_a_chevron_never_a_fill() {
        let (app, _) = asked(Vim, question(choose(&["stable", "beta"], false)));
        let (s, buf) = (screen(&app), buffer(&app));
        let (row, column) = find(&s, "› 1 stable").expect("the selected choice");
        for x in column..column + "› 1 stable".chars().count() as u16 {
            let cell = &buf[(x, row)];
            assert_eq!(
                (cell.fg, cell.bg),
                (theme::BRAND, theme::FIELD),
                "column {x}"
            );
            assert!(cell.modifier.contains(Modifier::BOLD), "column {x}");
        }
        let (other, column) = find(&s, "  2 beta").expect("the other choice");
        assert_ne!(buf[(column + 2, other)].fg, theme::BRAND);
        assert_eq!(buf[(column + 2, other)].bg, theme::FIELD);
    }

    #[test]
    fn pressing_2_picks_the_second_option() {
        let picked = Intent::Reply {
            item: "q1".to_string(),
            source: PromptSource::Notice,
            text: String::new(),
            picks: vec![1],
        };
        for (set, down) in [(Regular, "down"), (Vim, "j"), (Emacs, "ctrl-n")] {
            for keys in ["2".to_string(), format!("{down} enter")] {
                let (mut app, intended) = asked(set, question(choose(&["a", "b"], false)));
                press(&mut app, &keys);
                assert_eq!(
                    sent(&intended),
                    std::slice::from_ref(&picked),
                    "{set:?} {keys}"
                );
            }
        }
    }

    #[test]
    fn an_opened_mailbox_item_shows_who_asked_and_when() {
        let app = opened(Regular, vec![entry("i1", "ask")]);
        assert_eq!(app.focus, Pane::Panel);
        let s = screen(&app);
        let (row, column) = find(&s, "i1 title  Engineer · flaky recovery test").expect("meta");
        assert_eq!(column, 30, "in the conversation column");
        let asked = "asked 10:42";
        assert_eq!(
            find(&s, asked),
            Some((row, 132 - 4 - asked.len() as u16)),
            "at the panel's right"
        );
        assert!(find(&s, "Mailbox").is_none(), "no right pane view");
    }

    #[test]
    fn a_free_text_choice_moves_to_the_box() {
        let item = MailboxEntry {
            prompt: question(choose(&["stable", "beta"], true)),
            ..entry("q1", "ask")
        };
        for set in [Regular, Vim, Emacs] {
            let mut app = opened(set, vec![item.clone()]);
            assert!(find(&screen(&app), "3 type your own answer").is_some());
            press(&mut app, "3");
            assert_eq!(app.focus, Pane::Agent, "{set:?}");
            let bound = app.tabs[0]
                .answering
                .as_ref()
                .map(|(item, _)| item.as_str());
            assert_eq!(bound, Some("q1"), "{set:?}");
            assert!(app.tabs[0].input.is_empty(), "{set:?}");
        }
    }

    #[test]
    fn text_rows_places_each_body_line_on_its_own_row() {
        let panel = Panel {
            title: "Question".to_string(),
            meta: String::new(),
            right: String::new(),
            body: vec![
                ("first body line".to_string(), Tone::Plain),
                ("second body line".to_string(), Tone::Plain),
                ("third body line".to_string(), Tone::Plain),
            ],
            choices: Vec::new(),
            selected: 0,
            scroll: 0,
        };
        let area = ratatui::layout::Rect::new(0, 0, 100, 20);
        let rows = super::text_rows(&panel, area);
        let joined = rows.join("\n");
        assert!(joined.contains("first body line"), "{joined}");
        assert!(joined.contains("second body line"), "{joined}");
        assert!(joined.contains("third body line"), "{joined}");
    }
}
