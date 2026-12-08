use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Block, BorderType, Clear, Widget};

use super::{draw_footer, draw_no_matches, draw_row, draw_rows, logo, pane_box, theme};
use crate::app::input::TAB;
use crate::app::markdown::Marks;
use crate::app::selection::Selection;
use crate::app::transcript::{clip, Tab};
use crate::app::{App, Mode, Pane};
use crate::keys::KeySet;
use crate::layout::running_area;
use crate::sample::{note, Opens, RunState, Running, SidebarRow, Tone, SUBAGENT_MARK};
use crate::source::Context;

const WORD: &str = "g e n t s";
const HINT_SESSIONS_DOCKED: &str = "Pick a session on the left, or just start typing";
const HINT: &str = "Just start typing";
const HINT_NORMAL_SESSIONS_DOCKED: &str = "Pick a session on the left, or press i to start typing";
const HINT_NORMAL: &str = "Press i to start typing";
const TEXT_X: u16 = 4;
const SLASH_H: u16 = 13;
const SLASH_FOOTER: &str = " tab complete · enter run · esc close";
const RUNNING_STATUS_X: u16 = 32;
const RUNNING_HINT_MIN_W: u16 = 64;

pub fn draw(app: &App, area: Rect, sessions_docked: bool, buf: &mut Buffer) {
    let focused = app.focus == Pane::Agent;
    let (x, y, w) = (area.x, area.y, area.width);
    pane_box(buf, area, "", focused);
    tab_chips(app, Rect::new(x + 1, y + 1, w - 2, 1), buf);
    let rule = "─".repeat((w - 2) as usize);
    buf.set_string(x + 1, y + 2, rule, theme::edge(false));

    let tab = &app.tabs[app.active];
    let message = message_box_area(area, app.message_rows(area));
    if tab.lines.is_empty() && tab.running.is_empty() && tab.prompts.is_empty() {
        let typing = app.keymap.set() != KeySet::Vim || app.mode == Mode::Input;
        startup(area, message.y, sessions_docked, typing, buf);
    } else {
        let rows = app.visible_rows(Pane::Agent, app.conversation_rect(area));
        let (shown, marks) = app.conversation(rows.width);
        chat(&shown, &marks, tab.scroll, rows, buf);
        if let Some(selection) = app.selection {
            selected(selection, shown.len(), tab.scroll, rows, buf);
        }
    }
    running_rows(app, tab, area, buf);
    message_box(app, message, focused, buf);
    if let Some(selected) = app.slash {
        slash_list(app, selected, area, buf);
    }
}

/// `rows` of text between its edges, above the pane's bottom edge.
pub fn message_box_area(pane: Rect, rows: u16) -> Rect {
    Rect::new(
        pane.x + 2,
        pane.y + pane.height - 3 - rows,
        pane.width - 4,
        rows + 2,
    )
}

fn text_room(message_box: Rect) -> u16 {
    message_box.width.saturating_sub(TEXT_X + 2)
}

pub fn cursor(app: &App, pane: Rect) -> Position {
    let rows = app.message_rows(pane);
    let area = message_box_area(pane, rows);
    let input = &app.tabs[app.active].input;
    let (_, column) = input.current().view(text_room(area));
    let row = input.row() - input.shown_in(usize::from(rows)).start;
    Position::new(area.x + TEXT_X + column, area.y + 1 + row as u16)
}

/// Each tab chip's label and width, and the first chip that keeps the active one in `room`.
fn chips_in(app: &App, room: u16) -> (Vec<String>, Vec<usize>, usize) {
    let chips: Vec<String> = app
        .tabs
        .iter()
        .enumerate()
        .map(|(index, tab)| format!(" {} {} · {} ", index + 1, tab.name, tab.agent))
        .collect();
    let widths: Vec<usize> = chips
        .iter()
        .map(|chip| Span::raw(chip.as_str()).width())
        .collect();
    let mut first = 0;
    while first < app.active && chips_width(&widths[first..=app.active]) > room as usize {
        first += 1;
    }
    (chips, widths, first)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChipHit {
    Tab(usize),
    New,
}

pub fn chip_at(app: &App, pane: Rect, x: u16) -> Option<ChipHit> {
    let (_, widths, first) = chips_in(app, pane.width - 2);
    let mut left = pane.x + 1;
    for (index, width) in widths.iter().enumerate().skip(first) {
        let right = left + *width as u16;
        if (left..right).contains(&x) {
            return Some(ChipHit::Tab(index));
        }
        left = right + 1;
    }
    (left..left + 3).contains(&x).then_some(ChipHit::New)
}

fn tab_chips(app: &App, area: Rect, buf: &mut Buffer) {
    let (chips, _, first) = chips_in(app, area.width);
    let mut x = area.x;
    for (index, chip) in chips.iter().enumerate().skip(first) {
        let style = if index == app.active {
            theme::SELECTED
        } else {
            theme::TAB_OFF
        };
        let room = area.right().saturating_sub(x) as usize;
        x = buf.set_stringn(x, area.y, chip, room, style).0 + 1;
    }
    let room = area.right().saturating_sub(x) as usize;
    buf.set_stringn(x, area.y, " + ", room, theme::TAB_OFF);
}

fn chips_width(widths: &[usize]) -> usize {
    widths.iter().sum::<usize>() + widths.len() - 1
}

/// A grown message box, whose top is `box_top`, can take the hint's row but none higher.
fn startup(pane: Rect, box_top: u16, sessions_docked: bool, typing: bool, buf: &mut Buffer) {
    let (x, y, w, h) = (pane.x, pane.y, pane.width, pane.height);
    logo::draw(buf, Rect::new(x + 1, y + 3, w - 2, h - 13));
    let hint = match (sessions_docked, typing) {
        (true, true) => HINT_SESSIONS_DOCKED,
        (false, true) => HINT,
        (true, false) => HINT_NORMAL_SESSIONS_DOCKED,
        (false, false) => HINT_NORMAL,
    };
    centered(buf, pane, y + h - 10, WORD, Tone::Accent);
    if y + h - 8 < box_top {
        centered(buf, pane, y + h - 8, hint, Tone::Label);
    }
}

fn centered(buf: &mut Buffer, pane: Rect, y: u16, text: &str, tone: Tone) {
    let x = pane.x + pane.width.saturating_sub(Span::raw(text).width() as u16) / 2;
    buf.set_string(x, y, text, theme::tone(tone));
}

pub fn first_line(total: usize, height: u16, scroll: usize) -> usize {
    total.saturating_sub(usize::from(height) + scroll)
}

/// A conversation's rows, `scroll` rows up from its end, as the tab and the sidebar draw them,
/// each row styled by its `marks`; rows past them draw plain.
pub(crate) fn chat(
    rows: &[(String, Tone)],
    marks: &[Marks],
    scroll: usize,
    area: Rect,
    buf: &mut Buffer,
) {
    let edges = bubble_edges(rows);
    let first = first_line(rows.len(), area.height, scroll);
    let on_screen = first..first + usize::from(area.height);
    let shown = rows[first..].iter().zip(&edges[first..]);
    for (at, (((text, tone), edge), y)) in (first..).zip(shown.zip(area.top()..area.bottom())) {
        draw_row(buf, area, y, text, *tone, *tone == Tone::Reply);
        for (cells, look) in marks.get(at).into_iter().flatten() {
            let width = cells.end.saturating_sub(cells.start);
            let cells = Rect::new(area.x + cells.start as u16, y, width as u16, 1);
            buf.set_style(cells.intersection(area), theme::look(*look));
        }
        if *tone == Tone::You {
            let left = edge.saturating_sub(2) as u16;
            let block = Rect::new(area.x + left, y, area.width - left, 1);
            buf.set_style(block, Style::new().bg(theme::YOU_BG));
        }
        if let Some((message, half)) =
            half_row(rows, at).filter(|(message, _)| on_screen.contains(message))
        {
            let left = edges[message].saturating_sub(2) as u16;
            let cells = half.repeat(usize::from(area.width - left));
            let style = Style::new().fg(theme::YOU_BG).bg(theme::BG);
            buf.set_string(area.x + left, y, cells, style);
        }
        if *tone == Tone::Reply && text.starts_with(SUBAGENT_MARK) {
            let mark = Rect::new(area.x + 1, y, 1, 1);
            buf.set_style(mark, theme::tone(Tone::Accent));
        }
    }
}

/// The half row of tint blank row `at` holds: `▄` over one of your messages, `▀` under one, and
/// none between two of them, since one cell cannot hold the lower half of one and the upper half
/// of the other.
fn half_row(rows: &[(String, Tone)], at: usize) -> Option<(usize, &'static str)> {
    let (text, tone) = &rows[at];
    if !text.trim().is_empty() || matches!(tone, Tone::You | Tone::Reply) {
        return None;
    }
    let you = |at: usize| rows.get(at).is_some_and(|(_, tone)| *tone == Tone::You);
    match (at > 0 && you(at - 1), you(at + 1)) {
        (true, false) => Some((at - 1, "▀")),
        (false, true) => Some((at + 1, "▄")),
        _ => None,
    }
}

/// Reverses the cells `selection` covers of the `total` rows `chat` drew in `area`, so it shows
/// on every tone, the reply's highlight included.
fn selected(selection: Selection, total: usize, scroll: usize, area: Rect, buf: &mut Buffer) {
    let ((top, from), (bottom, to)) = selection.ordered();
    let first = first_line(total, area.height, scroll);
    for (row, y) in (first..total).zip(area.top()..area.bottom()) {
        if !(top..=bottom).contains(&row) {
            continue;
        }
        let left = if row == top { from } else { 0 };
        let right = if row == bottom { to + 1 } else { area.width };
        let width = right.min(area.width).saturating_sub(left);
        let cells = Rect::new(area.x + left, y, width, 1);
        buf.set_style(cells, Style::new().add_modifier(Modifier::REVERSED));
    }
}

/// The column each of your messages' rows starts at: the least indented row of its bubble, so
/// its blank and indented rows keep the bubble's edge. Other rows get 0.
pub(crate) fn bubble_edges(rows: &[(String, Tone)]) -> Vec<usize> {
    let indent = |row: &str| row.len() - row.trim_start().len();
    let mut edges = vec![0; rows.len()];
    let mut at = 0;
    while at < rows.len() {
        let run = rows[at..]
            .iter()
            .take_while(|(_, tone)| *tone == Tone::You)
            .count();
        if run == 0 {
            at += 1;
            continue;
        }
        let bubble = &rows[at..at + run];
        let written = bubble.iter().filter(|(row, _)| !row.trim().is_empty());
        let edge = written.map(|(row, _)| indent(row)).min().unwrap_or(0);
        edges[at..at + run].fill(edge);
        at += run;
    }
    edges
}

fn running_head(running: &Running) -> (String, Tone) {
    let (mark, tone) = match (&running.opens, running.state) {
        (Opens::Workflow(_), _) => ("▸", Tone::Plain),
        (Opens::Agent(_), RunState::Working) => ("◆", Tone::Plain),
        (Opens::Agent(_), RunState::Done) => ("◇", Tone::Label),
        (Opens::Agent(_), RunState::Failed) => ("✗", Tone::Warn),
    };
    (format!(" {mark} {} · {}", running.name, running.job), tone)
}

fn running_rows(app: &App, tab: &Tab, pane: Rect, buf: &mut Buffer) {
    if tab.running.is_empty() {
        return;
    }
    let area = running_area(app.above_message(pane), tab.running.len() as u16);
    let heads: Vec<(String, Tone)> = tab.running.iter().map(running_head).collect();
    let width = |text: &str| Span::raw(text).width() as u16;
    // One status column, clear of the longest title, unless the statuses need the room.
    let head_w = heads.iter().map(|(head, _)| width(head)).max().unwrap_or(0);
    let status_w = tab
        .running
        .iter()
        .map(|running| width(&running.status))
        .max()
        .unwrap_or(0);
    let status_x = (head_w + 2)
        .max(RUNNING_STATUS_X)
        .min(area.width.saturating_sub(status_w));
    let rows = tab.running.iter().zip(heads).zip(area.top()..area.bottom());
    for (index, ((running, (head, tone)), y)) in rows.enumerate() {
        let selected = tab.running_sel == Some(index);
        let head = clip(&head, usize::from(status_x.saturating_sub(1)));
        draw_row(buf, area, y, &head, tone, selected);
        if !selected && running.state == RunState::Working {
            let cell = Rect::new(area.x + 1, y, 1, 1);
            buf.set_style(cell, theme::tone(Tone::Accent));
        }
        let style = if selected {
            theme::SELECTED
        } else {
            theme::tone(Tone::Label)
        };
        let room = usize::from(area.width.saturating_sub(status_x));
        buf.set_stringn(area.x + status_x, y, &running.status, room, style);
    }
    let hint = if app.can_fall_into_running() {
        Some("j select ")
    } else if app.can_enter_running() {
        Some("↑ select ")
    } else {
        None
    };
    if let (Some(hint), None, true) = (hint, tab.running_sel, area.width >= RUNNING_HINT_MIN_W) {
        let x = area.right() - Span::raw(hint).width() as u16;
        buf.set_string(x, area.bottom() - 1, hint, theme::tone(Tone::Label));
    }
}

fn message_box(app: &App, area: Rect, focused: bool, buf: &mut Buffer) {
    let tab = &app.tabs[app.active];
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme::edge(focused))
        .render(area, buf);
    let context = tab
        .context
        .and_then(|context| context_label(context, area.width.saturating_sub(4)));
    // The label's cells and the one before it, which the answering title leaves free.
    let edge = context
        .as_ref()
        .map_or(0, |(text, _)| Span::raw(text).width() + 1);
    if let Some((text, tone)) = &context {
        let x = area.right().saturating_sub(1 + edge as u16);
        buf.set_string(x, area.y, text, theme::tone(*tone));
    }
    let y = area.y + 1;
    let label = theme::tone(Tone::Label);
    buf.set_string(area.x + 2, y, "> ", theme::tone(Tone::Accent));
    let room = text_room(area);
    let text_x = area.x + TEXT_X;
    if !tab.input.is_empty() {
        let shown = tab.input.shown_in(usize::from(area.height - 2));
        for (line, y) in tab.input.lines()[shown].iter().zip(y..) {
            let text = line.view(room).0.replace('\t', TAB);
            buf.set_stringn(text_x, y, &text, room as usize, theme::tone(Tone::Plain));
            for badge in line.badges() {
                for (at, _) in text.match_indices(badge) {
                    let x = text_x + Span::raw(&text[..at]).width() as u16;
                    let w = (Span::raw(badge).width() as u16).min(room.saturating_sub(x - text_x));
                    buf.set_style(Rect::new(x, y, w, 1), theme::tone(Tone::Accent));
                }
            }
        }
        let room = usize::from(area.width.saturating_sub(3)).saturating_sub(edge);
        if let Some(answering) = app.answering(room.saturating_sub(2)) {
            let style = theme::tone(Tone::Warn);
            buf.set_stringn(area.x + 2, area.y, format!(" {answering} "), room, style);
        }
        return;
    }
    let hint = if area.width > 40 {
        "enter send".len() + 2
    } else {
        0
    };
    if !app.voice_heard.is_empty() {
        let heard = clip_start(&app.voice_heard, usize::from(room));
        let style = theme::tone(Tone::Plain).add_modifier(Modifier::ITALIC);
        buf.set_stringn(text_x, y, heard, room as usize, style);
        return;
    }
    let placeholder = app.placeholder(usize::from(room).saturating_sub(hint));
    buf.set_stringn(text_x, y, placeholder, room as usize, label);
    if app.no_agent().is_some() {
        return;
    }
    if area.width > 40 {
        buf.set_string(area.right() - 12, y, "enter send", label);
    }
}

/// The end of `text` that fits in `room` cells, after `…` when it is cut: the newest words of
/// a long spoken turn.
fn clip_start(text: &str, room: usize) -> String {
    if Span::raw(text).width() <= room {
        return text.to_string();
    }
    let span = Span::raw(text);
    let graphemes: Vec<&str> = span
        .styled_graphemes(Style::new())
        .map(|grapheme| grapheme.symbol)
        .collect();
    let mut kept = Vec::new();
    let mut used = 1;
    for symbol in graphemes.into_iter().rev() {
        let cell = Span::raw(symbol).width();
        if used + cell > room {
            break;
        }
        kept.push(symbol);
        used += cell;
    }
    kept.reverse();
    format!("…{}", kept.concat())
}

/// The longest of ` ~{used} / {window} · compacts at {threshold} `, ` ~{used} / {window} ` and
/// ` ~{used} ` that fits in `room` cells, toned by how near `used` is to compaction; it names
/// compaction only from amber on.
fn context_label(context: Context, room: u16) -> Option<(String, Tone)> {
    let Context {
        used,
        window,
        threshold,
    } = context;
    let tone = if threshold == 0 || used * 100 < threshold * 75 {
        Tone::Label
    } else if used * 100 < threshold * 95 {
        Tone::Warn
    } else {
        Tone::Del
    };
    let (used, window) = (short(used), short(window));
    let compacts = (tone != Tone::Label)
        .then(|| format!(" ~{used} / {window} · compacts at {} ", short(threshold)));
    compacts
        .into_iter()
        .chain([format!(" ~{used} / {window} "), format!(" ~{used} ")])
        .find(|text| Span::raw(text).width() <= usize::from(room))
        .map(|text| (text, tone))
}

/// Writes a count with the desktop's `compactTokens` cut-offs, rounding decimal ties half up
/// where the desktop rounds the binary double.
fn short(tokens: usize) -> String {
    let tenths = |tenths: usize, unit: &str| match tenths % 10 {
        0 => format!("{}{unit}", tenths / 10),
        tenth => format!("{}.{tenth}{unit}", tenths / 10),
    };
    match tokens {
        ..1_000 => tokens.to_string(),
        1_000..99_950 => tenths((tokens + 50) / 100, "k"),
        99_950..999_500 => format!("{}k", (tokens + 500) / 1_000),
        _ => tenths((tokens + 50_000) / 100_000, "M"),
    }
}

pub fn slash_area(pane: Rect, message_rows: u16) -> Rect {
    let message = message_box_area(pane, message_rows);
    let top = message.y.saturating_sub(SLASH_H).max(pane.y + 3);
    Rect::new(message.x, top, message.width, message.y.saturating_sub(top))
}

/// The list's rows inside `slash_area`, above its footer: none where there is no room.
pub fn slash_rows(rect: Rect) -> Rect {
    let area = rect.inner(Margin::new(1, 1));
    Rect {
        height: area.height.saturating_sub(2),
        ..area
    }
}

/// The slash list's rows: a command or skill each.
pub fn slash_items(app: &App) -> Vec<SidebarRow> {
    let row = |text: String| SidebarRow {
        text: text.into(),
        ..note("", Tone::Plain)
    };
    let matches = app.slash_matches().into_iter();
    matches
        .map(|shown| row(format!(" /{:<10}{}", shown.name, shown.about)))
        .collect()
}

fn slash_list(app: &App, selected: usize, pane: Rect, buf: &mut Buffer) {
    let rect = slash_area(pane, app.message_rows(pane));
    Clear.render(rect, buf);
    buf.set_style(rect, Style::new().fg(theme::FG).bg(theme::BG));
    pane_box(buf, rect, "Commands and skills", false);

    let list = slash_rows(rect);
    draw_footer(app, list, list.bottom(), SLASH_FOOTER, buf);
    let rows = slash_items(app);
    if rows.is_empty() {
        draw_no_matches(list, buf);
        return;
    }
    draw_rows(buf, list, &rows, Some(selected));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::markdown::Look;
    use crate::app::transcript::{sample_chat, ChatLine, Tab};
    use crate::keys::KeySet::{Emacs, Regular, Vim};
    use crate::sample::Tone;
    use crate::source::{Agent, Update};
    use crate::testing::{
        buffer, click_text, find, press, screen, shows_words, type_text, with_right_pane,
        with_sample_session,
    };
    use ratatui::style::Modifier;

    fn no_logo(app: &App) -> bool {
        buffer(app).content().iter().all(|c| c.bg != theme::LOGO)
    }

    fn tab_of(texts: &[&str]) -> Tab {
        let mut tab = Tab::new_session();
        tab.lines = texts
            .iter()
            .map(|text| ChatLine {
                text: text.to_string(),
                tone: Tone::Plain,
                item: None,
                change: None,
                under: None,
            })
            .collect();
        tab
    }

    fn rows_at(tab: &Tab, width: u16) -> Vec<String> {
        tab.wrapped_rows(width)
            .into_iter()
            .map(|(text, _)| text)
            .collect()
    }

    #[test]
    fn a_bubble_keeps_one_left_edge_through_blank_and_indented_rows() {
        let mut app = App::new(Vim, 132, 36);
        app.tabs[0].lines = vec![ChatLine {
            text: "first line\n\n    second line".to_string(),
            tone: Tone::You,
            item: None,
            change: None,
            under: None,
        }];
        let s = screen(&app);
        let (y, x) = find(&s, "first line").expect("the bubble");
        assert_eq!(find(&s, "    second line").map(|at| at.0), Some(y + 2));
        let buf = buffer(&app);
        for row in y..y + 3 {
            assert_eq!(buf[(x - 2, row)].bg, theme::YOU_BG, "row {row}");
        }
    }

    #[test]
    fn a_paste_badge_is_drawn_as_a_badge() {
        let mut app = App::new(Vim, 132, 36);
        let six = "1\n2\n3\n4\n5\n6".to_string();
        app.handle(ratatui::crossterm::event::Event::Paste(six));
        let s = screen(&app);
        let (y, x) = find(&s, "[Pasted text #1 +6 lines]").expect("the badge");
        assert_eq!(buffer(&app)[(x, y)].fg, theme::ACCENT);
    }

    #[test]
    fn the_empty_message_box_shows_what_the_user_is_saying() {
        let mut app = with_right_pane(App::new(Regular, 132, 36));
        app.apply(Update::VoiceHeard("What is two plus two".to_string()));
        let s = screen(&app);
        assert_eq!(find(&s, "What is two plus two"), Some((32, 34)));
        assert_eq!(find(&s, "Message Engineer"), None);
        assert!(buffer(&app)[(34, 32)].modifier.contains(Modifier::ITALIC));

        let long = format!("{} the newest words", "and then ".repeat(30));
        app.apply(Update::VoiceHeard(long));
        let row = &screen(&app)[32];
        assert!(row.contains("…") && row.contains("the newest words"), "{row}");

        app.apply(Update::VoiceHeard(String::new()));
        assert_eq!(find(&screen(&app), "Message Engineer"), Some((32, 34)));

        app.apply(Update::VoiceHeard("still talking".to_string()));
        app.apply(Update::Voice(None));
        assert_eq!(find(&screen(&app), "still talking"), None);

        app.apply(Update::VoiceHeard("spoken words".to_string()));
        type_text(&mut app, "typed");
        let s = screen(&app);
        assert!(find(&s, "typed").is_some());
        assert_eq!(find(&s, "spoken words"), None, "a typed draft is never covered");
    }

    #[test]
    fn clip_start_keeps_the_end() {
        assert_eq!(clip_start("short", 10), "short");
        assert_eq!(clip_start("one two three", 6), "…three");
        assert_eq!(clip_start("界界界", 4), "…界");
    }

    #[test]
    fn startup_pane() {
        let s = screen(&with_right_pane(App::new(Vim, 132, 36)));
        assert_eq!(find(&s, "1 new session · Engineer"), Some((1, 30)));
        assert_eq!(find(&s, "g e n t s"), Some((25, 58)));
        let hint = "Pick a session on the left, or just start typing";
        assert_eq!(find(&s, hint), Some((27, 39)));
        assert_eq!(find(&s, "Message Engineer"), Some((32, 34)));
        assert_eq!(find(&s, "enter send"), Some((32, 84)));
        assert!(find(
            &screen(&with_right_pane(App::new(Vim, 70, 24))),
            "Just start typing"
        )
        .is_some());
    }

    #[test]
    fn the_startup_line_fits_the_mode() {
        let mut app = with_right_pane(App::new(Vim, 132, 36));
        press(&mut app, "esc");
        let s = screen(&app);
        let docked = "Pick a session on the left, or press i to start typing";
        assert!(find(&s, docked).is_some());
        assert_eq!(find(&s, "just start typing"), None);
        press(&mut app, "i");
        assert!(find(&screen(&app), "just start typing").is_some());

        let mut app = with_right_pane(App::new(Vim, 70, 24));
        press(&mut app, "esc");
        let s = screen(&app);
        assert!(find(&s, "Press i to start typing").is_some());
        assert_eq!(find(&s, "Just start typing"), None);

        let mut app = with_right_pane(App::new(Vim, 90, 24));
        press(&mut app, "esc");
        let s = screen(&app);
        let (row, column) = find(&s, docked).expect("the line inside the narrowest pane");
        assert!(column > 26 && column + 54 < 83, "{column}");
        assert_eq!(row, 15);

        let mut app = with_right_pane(App::new(Emacs, 132, 36));
        press(&mut app, "esc");
        assert!(find(&screen(&app), "just start typing").is_some());
    }

    #[test]
    fn logo_sits_where_the_pictures_put_it() {
        let buf = buffer(&with_right_pane(App::new(Vim, 132, 36)));
        assert_eq!(buf[(60, 6)].bg, theme::LOGO);
        assert_ne!(buf[(59, 6)].bg, theme::LOGO);
        assert_eq!(buf[(42, 9)].bg, theme::LOGO);
        assert_ne!(buf[(41, 9)].bg, theme::LOGO);
    }

    fn chat_app() -> App {
        let mut app = with_right_pane(App::new(Vim, 132, 36));
        app.tabs[0].lines = sample_chat();
        app
    }

    #[test]
    fn your_message_sits_right_on_a_tinted_block() {
        let app = chat_app();
        let text = "Group the sign-in commands under one parent.";
        let (row, column) = find(&screen(&app), text).expect("the message");
        assert_eq!(column + text.len() as u16, 94);
        let buf = buffer(&app);
        assert_eq!(buf[(column - 2, row)].bg, theme::YOU_BG);
        assert_eq!(buf[(94, row)].bg, theme::YOU_BG);
        assert_eq!(buf[(95, row)].bg, theme::YOU_BG);
        assert_ne!(buf[(column - 3, row)].bg, theme::YOU_BG);
    }

    fn chat_of(lines: &[(&str, Tone)]) -> App {
        let mut app = App::new(Vim, 45, 21);
        app.tabs[0].lines = lines
            .iter()
            .map(|&(text, tone)| ChatLine {
                text: text.to_string(),
                tone,
                item: None,
                change: None,
                under: None,
            })
            .collect();
        app
    }

    #[test]
    fn your_message_has_two_columns_of_tint_each_side() {
        let mut app = with_sample_session(App::new(Vim, 45, 21));
        app.tabs[app.active].scroll = 500;
        let (s, buf) = (screen(&app), buffer(&app));
        let widest = "Group the sign-in commands";
        for text in [widest, "under one parent."] {
            let (row, column) = find(&s, text).expect("a row of your message");
            assert_eq!(buf[(column - 1, row)].bg, theme::YOU_BG, "{text}");
            assert_eq!(buf[(column - 2, row)].bg, theme::YOU_BG, "{text}");
        }
        let (row, column) = find(&s, widest).expect("the widest row");
        let end = column + widest.len() as u16;
        assert_eq!(end, 41, "two cells before the conversation's right edge");
        assert_eq!(buf[(41, row)].bg, theme::YOU_BG);
        assert_eq!(buf[(42, row)].bg, theme::YOU_BG);
    }

    #[test]
    fn half_rows_sit_in_the_blank_lines_around_your_message() {
        let app = chat_of(&[
            (" Done.", Tone::Reply),
            ("", Tone::Plain),
            ("Group the sign-in commands under one parent.", Tone::You),
            ("", Tone::Plain),
            (" Moving them.", Tone::Reply),
        ]);
        let s = screen(&app);
        let buf = buffer(&app);
        let (top, column) = find(&s, "Group the sign-in").expect("your message");
        let (last, _) = find(&s, "under one parent.").expect("its last row");
        for (y, half) in [(top - 1, "▄"), (last + 1, "▀")] {
            for x in 2..column - 2 {
                let cell = &buf[(x, y)];
                assert_eq!((cell.symbol(), cell.bg), (" ", theme::BG), "{x} {y}");
            }
            for x in column - 2..43 {
                let cell = &buf[(x, y)];
                assert_eq!(cell.symbol(), half, "{x} {y}");
                assert_eq!((cell.fg, cell.bg), (theme::YOU_BG, theme::BG), "{x} {y}");
            }
        }
    }

    #[test]
    fn no_half_row_at_a_scrolled_edge() {
        let numbered: Vec<String> = (0..20).map(|n| format!("line {n}")).collect();
        let mut lines: Vec<(&str, Tone)> =
            numbered.iter().map(|n| (n.as_str(), Tone::Plain)).collect();
        lines.extend([
            ("", Tone::Plain),
            ("Ship it.", Tone::You),
            ("", Tone::Plain),
        ]);
        let mut app = chat_of(&lines);
        app.tabs[0].scroll = 1;
        assert!(screen(&app).iter().any(|row| row.contains('▄')));
        app.tabs[0].scroll = 2;
        let s = screen(&app);
        assert_eq!(find(&s, "Ship it."), None);
        assert!(find(&s, "line 19").is_some());
        assert!(!s.iter().any(|row| row.contains('▄')), "{s:#?}");
    }

    #[test]
    fn two_of_your_messages_in_a_row_keep_a_plain_gap() {
        let app = chat_of(&[
            ("First.", Tone::You),
            ("", Tone::Plain),
            ("Second.", Tone::You),
        ]);
        let s = screen(&app);
        let (first, _) = find(&s, "First.").expect("your first message");
        assert_eq!(find(&s, "Second.").map(|at| at.0), Some(first + 2));
        let gap = &s[usize::from(first + 1)];
        assert!(!gap.contains('▄') && !gap.contains('▀'), "{gap:?}");
    }

    #[test]
    fn a_selection_is_drawn_reversed() {
        use ratatui::crossterm::event::{
            Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };
        let mut app = chat_app();
        let s = screen(&app);
        let (row, start) = find(&s, "Moving them").expect("the reply");
        let (last_row, column) = find(&s, "beside them.").expect("its second row");
        let end = column + "beside them.".len() as u16 - 1;
        for (kind, (column, row)) in [
            (MouseEventKind::Down(MouseButton::Left), (start, row)),
            (MouseEventKind::Drag(MouseButton::Left), (end, last_row)),
        ] {
            let modifiers = KeyModifiers::NONE;
            app.handle(Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers,
            }));
        }
        let buf = buffer(&app);
        let reversed = |x, y| buf[(x, y)].modifier.contains(Modifier::REVERSED);
        assert!(reversed(start, row) && reversed(end, last_row));
        assert!(!reversed(start - 1, row) && !reversed(end + 1, last_row));
    }

    #[test]
    fn a_reply_is_highlighted_across_the_row() {
        let mut app = chat_app();
        app.tabs[0].prompts = vec![crate::sample::approval("Engineer")];
        let s = screen(&app);
        let buf = buffer(&app);
        let (reply, column) = find(&s, "Moving them").expect("the reply");
        assert_eq!(column, 31);
        assert_eq!(buf[(30, reply)].bg, theme::SEL_BG);
        assert_eq!(buf[(95, reply)].bg, theme::SEL_BG);
        let (tool, _) = find(&s, "✓ read").expect("a tool row");
        assert_ne!(buf[(30, tool)].bg, theme::SEL_BG);
        let (prompt, _) = find(&s, "! Allow").expect("the prompt");
        assert_ne!(buf[(30, prompt)].bg, theme::SEL_BG);
    }

    #[test]
    fn no_name_labels_in_the_conversation() {
        let mut app = chat_app();
        crate::testing::type_text(&mut app, "hi");
        press(&mut app, "i enter");
        for line in &app.tabs[0].lines {
            assert_ne!(line.text, "you");
            assert_ne!(line.text, "Engineer");
        }
    }

    #[test]
    fn a_long_message_keeps_one_left_edge() {
        let mut tab = Tab::new_session();
        tab.lines = vec![ChatLine {
            text: "hello 世界 wörld 🦀 ".repeat(8),
            tone: Tone::You,
            item: None,
            change: None,
            under: None,
        }];
        let rows = rows_at(&tab, 56);
        assert!(rows.len() > 1);
        let left = |row: &String| row.len() - row.trim_start().len();
        for row in &rows {
            assert_eq!(left(row), left(&rows[0]), "{rows:?}");
            assert!(Span::raw(row.as_str()).width() <= 55, "{row:?}");
        }
        assert!(left(&rows[0]) >= 1);
    }

    #[test]
    fn no_logo_with_messages() {
        let mut app = App::new(Vim, 132, 36);
        app.tabs[0].lines = sample_chat();
        let s = screen(&app);
        assert_eq!(find(&s, "g e n t s"), None);
        assert_eq!(find(&s, "Group the sign-in").map(|at| at.0), Some(4));
        assert!(no_logo(&app));
        assert_eq!(find(&s, "Message Engineer"), Some((32, 34)));
    }

    #[test]
    fn chat_uses_the_agent_of_the_tab() {
        let mut app = App::new(Vim, 132, 36);
        app.tabs[0].agent = "Reviewer".to_string();
        app.tabs[0].lines = sample_chat();
        let s = screen(&app);
        assert_eq!(find(&s, "Reviewer"), Some((1, 46)));
        assert_eq!(find(&s, "Engineer"), None);
    }

    #[test]
    fn short_window_has_no_logo_and_no_overlap() {
        let app = App::new(Vim, 60, 16);
        let s = screen(&app);
        assert!(no_logo(&app));
        assert_eq!(find(&s, "g e n t s").map(|(row, _)| row), Some(5));
        assert_eq!(find(&s, "Just start typing").map(|(row, _)| row), Some(7));
        assert_eq!(find(&s, "Message Engineer").map(|(row, _)| row), Some(12));
    }

    #[test]
    fn active_tab_chip_stays_visible() {
        let mut app = App::new(Vim, 70, 24);
        app.tabs = (0..12).map(|_| Tab::new_session()).collect();
        app.active = 11;
        assert!(find(&screen(&app), "12 new session").is_some());
        app.active = 5;
        assert!(find(&screen(&app), "6 new session").is_some());
        app.active = 0;
        assert_eq!(find(&screen(&app), "1 new session"), Some((1, 2)));
    }

    #[test]
    fn chips_stay_inside_the_pane() {
        let mut app = App::new(Vim, 70, 24);
        app.tabs = (0..12).map(|_| Tab::new_session()).collect();
        app.active = 11;
        assert_eq!(buffer(&app)[(69, 1)].symbol(), "│");
    }

    #[test]
    fn chips_use_their_colours_then_the_new_tab_chip() {
        let mut app = App::new(Vim, 132, 36);
        let buf = buffer(&app);
        assert_eq!(buf[(30, 1)].bg, theme::SEL_BG);
        assert_eq!(buf[(30, 1)].fg, theme::SEL_FG);
        assert_eq!(buf[(57, 1)].symbol(), "+");
        assert_eq!(buf[(57, 1)].bg, theme::TAB_BG);

        app.tabs.push(Tab::new_session());
        let buf = buffer(&app);
        assert_eq!(buf[(57, 1)].symbol(), "2");
        assert_eq!(buf[(57, 1)].bg, theme::TAB_BG);
        assert_eq!(buf[(57, 1)].fg, theme::TITLE);
    }

    #[test]
    fn message_box_follows_pane_focus() {
        let mut app = with_right_pane(App::new(Vim, 132, 36));
        let buf = buffer(&app);
        assert_eq!(buf[(30, 31)].symbol(), "╭");
        assert_eq!(buf[(95, 33)].symbol(), "╯");
        assert_eq!(buf[(30, 31)].fg, theme::FOCUS);
        assert_eq!(buf[(28, 0)].fg, theme::FOCUS);

        app.focus = crate::app::Pane::Sessions;
        let buf = buffer(&app);
        assert_eq!(buf[(30, 31)].fg, theme::EDGE);
        assert_eq!(buf[(28, 0)].fg, theme::EDGE);
    }

    /// Tells tab 0, bound to `s1`, that its session used `used` of a 200k window.
    fn told(app: &mut App, used: usize, threshold: usize) {
        app.tabs[0].session = Some("s1".to_string());
        app.apply(Update::Context {
            session: "s1".to_string(),
            context: Context {
                used,
                window: 200_000,
                threshold,
            },
        });
    }

    #[test]
    fn the_context_shows_on_the_box_edge_once_told() {
        let mut app = with_right_pane(App::new(Vim, 132, 36));
        assert_eq!(find(&screen(&app), " / 200k"), None);
        told(&mut app, 84_000, 150_000);
        let s = screen(&app);
        assert_eq!(find(&s, "~84k / 200k ─╮"), Some((31, 82)));
        assert_eq!(buffer(&app)[(82, 31)].fg, theme::LABEL);
        assert_eq!(find(&s, "compacts at"), None);
        assert_eq!(find(&s, "enter send"), Some((32, 84)));
    }

    #[test]
    fn the_context_turns_amber_then_red_near_compaction() {
        for (used, threshold, colour, suffix) in [
            (112_499, 150_000, theme::LABEL, false),
            (112_500, 150_000, theme::WARN, true),
            (142_499, 150_000, theme::WARN, true),
            (142_500, 150_000, theme::DEL, true),
            (5_000, 0, theme::LABEL, false),
        ] {
            let mut app = with_right_pane(App::new(Vim, 132, 36));
            told(&mut app, used, threshold);
            let s = screen(&app);
            let label = format!("~{} / 200k", short(used));
            let (y, x) = find(&s, &label).expect("the label");
            assert_eq!(buffer(&app)[(x, y)].fg, colour, "{used} of {threshold}");
            let shown = find(&s, "compacts at").is_some();
            assert_eq!(shown, suffix, "{used} of {threshold}");
        }
        let mut app = with_right_pane(App::new(Vim, 132, 36));
        told(&mut app, 118_402, 150_000);
        let s = screen(&app);
        let label = "~118k / 200k · compacts at 150k ─╮";
        assert_eq!(find(&s, label), Some((31, 62)));
    }

    #[test]
    fn the_longest_context_fits_the_narrowest_box() {
        for mut app in [
            App::new(Vim, 45, 21),
            App::new(Vim, 60, 16),
            with_right_pane(App::new(Vim, 90, 24)),
        ] {
            app.tabs[0].session = Some("s1".to_string());
            app.tabs[0].context = Some(Context {
                used: 99_900,
                window: 98_304,
                threshold: 73_728,
            });
            let label = "~99.9k / 98.3k · compacts at 73.7k ─╮";
            assert!(find(&screen(&app), label).is_some(), "{:?}", app.size);
        }
    }

    #[test]
    fn the_context_shortens_at_the_narrowest_width() {
        let shown = |width| {
            let mut app = App::new(Vim, width, 16);
            app.tabs[0].session = Some("s1".to_string());
            app.tabs[0].context = Some(Context {
                used: 99_900,
                window: 98_304,
                threshold: 73_728,
            });
            screen(&app)
        };
        let whole = "╭─ ~99.9k / 98.3k · compacts at 73.7k ─╮";
        assert!(find(&shown(44), whole).is_some());
        for width in [43, 40] {
            let s = shown(width);
            let (y, _) = find(&s, "~99.9k / 98.3k ─╮").expect("the short label");
            assert_eq!(find(&s, "compacts at"), None, "{width}");
            let row = &s[usize::from(y)];
            assert!(row.starts_with("│ ╭"), "{row:?}");
        }
    }

    #[test]
    fn a_phone_conversation_shows_its_reply_approval_and_box() {
        let mut app = App::new(Regular, 45, 21);
        app.tabs[0].lines = sample_chat();
        app.tabs[0].running = crate::sample::running();
        app.tabs[0].prompts = vec![crate::sample::approval("Engineer")];
        let s = screen(&app);
        for text in ["! Allow Engineer", "3 files changed", "Message Engineer"] {
            assert!(find(&s, text).is_some(), "{text}: {s:#?}");
        }
    }

    #[test]
    fn the_context_label_shortens_to_its_room() {
        let red = Context {
            used: 99_900,
            window: 98_304,
            threshold: 73_728,
        };
        let amber = Context {
            used: 118_402,
            window: 200_000,
            threshold: 150_000,
        };
        let calm = Context {
            used: 84_000,
            window: 200_000,
            threshold: 150_000,
        };
        let form = |text: &str, tone| Some((text.to_string(), tone));
        assert_eq!(
            context_label(red, 36),
            form(" ~99.9k / 98.3k · compacts at 73.7k ", Tone::Del)
        );
        assert_eq!(context_label(red, 35), form(" ~99.9k / 98.3k ", Tone::Del));
        assert_eq!(context_label(red, 15), form(" ~99.9k ", Tone::Del));
        assert_eq!(context_label(red, 7), None);
        assert_eq!(context_label(amber, 20), form(" ~118k / 200k ", Tone::Warn));
        assert_eq!(context_label(calm, 100), form(" ~84k / 200k ", Tone::Label));
    }

    #[test]
    fn token_counts_read_as_the_desktop_writes_them() {
        for (tokens, written) in [
            (950, "950"),
            (8_412, "8.4k"),
            (8_450, "8.5k"),
            (84_000, "84k"),
            (84_250, "84.3k"),
            (99_949, "99.9k"),
            (99_950, "100k"),
            (118_402, "118k"),
            (999_499, "999k"),
            (1_000_000, "1M"),
            (1_250_000, "1.3M"),
        ] {
            assert_eq!(short(tokens), written, "{tokens}");
        }
    }

    #[test]
    fn conversation_fills_upward_from_the_bottom_when_it_overflows() {
        let mut app = App::new(Vim, 60, 16);
        let texts: Vec<String> = (0..20).map(|n| format!("line {n}")).collect();
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        app.tabs[0] = tab_of(&texts);
        let s = screen(&app);
        assert_eq!(find(&s, "line 19"), Some((10, 2)));
        assert_eq!(find(&s, "line 13"), Some((4, 2)));
        assert_eq!(find(&s, "line 12"), None);

        app.tabs[0].scroll = 2;
        let s = screen(&app);
        assert_eq!(find(&s, "line 17"), Some((10, 2)));
        assert_eq!(find(&s, "line 18"), None);

        app.tabs[0].scroll = 500;
        assert_eq!(find(&screen(&app), "line 0"), Some((4, 2)));
    }

    #[test]
    fn long_lines_stay_inside_the_pane() {
        let mut app = App::new(Vim, 70, 24);
        app.tabs[0] = tab_of(&[&"x".repeat(200)]);
        let buf = buffer(&app);
        assert_eq!(buf[(69, 5)].symbol(), "│");
        assert_eq!(buf[(68, 5)].symbol(), " ");
        assert_eq!(buf[(67, 5)].symbol(), "x");
        assert_eq!(buf[(2, 6)].symbol(), "x");
    }

    #[test]
    fn wrapped_emoji_stays_inside_the_pane() {
        let mut app = App::new(Vim, 70, 24);
        app.tabs[0] = tab_of(&[&"✔\u{fe0f}".repeat(60)]);
        let buf = buffer(&app);
        for y in 4..19 {
            assert_eq!(buf[(69, y)].symbol(), "│", "row {y}");
            assert_eq!(buf[(68, y)].symbol(), " ", "row {y}");
        }
        let drawn = buf.content().iter().filter(|c| c.symbol().starts_with('✔'));
        assert_eq!(drawn.count(), 60);
    }

    fn tab_with(lines: &[(&str, Tone)]) -> Tab {
        let mut tab = Tab::new_session();
        tab.lines = lines
            .iter()
            .map(|(text, tone)| ChatLine {
                text: text.to_string(),
                tone: *tone,
                item: None,
                change: None,
                under: None,
            })
            .collect();
        tab
    }

    fn bold() -> Look {
        Look {
            modifier: Modifier::BOLD,
            code: false,
        }
    }

    fn code() -> Look {
        Look {
            modifier: Modifier::empty(),
            code: true,
        }
    }

    #[test]
    fn a_reply_row_marks_its_styled_columns() {
        let tab = tab_with(&[("**bold** and `code`", Tone::Reply)]);
        assert_eq!(rows_at(&tab, 80), ["bold and code"]);
        assert_eq!(
            tab.marked_rows(80).1,
            [vec![(0..4, bold()), (9..13, code())]]
        );
    }

    #[test]
    fn a_wrapped_row_knows_what_joins_it_to_the_row_before() {
        let tab = tab_with(&[("aa bb\nabcdefgh", Tone::Plain), ("x yz", Tone::You)]);
        assert_eq!(rows_at(&tab, 4)[..4], ["aa", "bb", "abcd", "efgh"]);
        assert_eq!(tab.row_joins(4)[..4], ["\n", " ", "\n", ""]);
        assert_eq!(tab.row_joins(4).len(), rows_at(&tab, 4).len());
        let reply = tab_with(&[("**aa** bb", Tone::Reply)]);
        assert_eq!(reply.row_joins(4), ["\n", " "]);
    }

    #[test]
    fn a_styled_span_keeps_its_style_across_a_wrap() {
        let tab = tab_with(&[("aaaa **bb cc**", Tone::Reply)]);
        assert_eq!(rows_at(&tab, 7), ["aaaa bb", "cc"]);
        assert_eq!(
            tab.marked_rows(7).1,
            [vec![(5..7, bold())], vec![(0..2, bold())]]
        );
    }

    #[test]
    fn styles_land_on_columns_not_bytes() {
        let tab = tab_with(&[("é😀 **x**", Tone::Reply)]);
        assert_eq!(rows_at(&tab, 80), ["é😀 x"]);
        assert_eq!(tab.marked_rows(80).1, [vec![(4..5, bold())]]);
    }

    #[test]
    fn a_tab_in_a_reply_neither_breaks_its_rows_nor_moves_its_styles() {
        let tab = tab_with(&[("field\t`état` ok", Tone::Reply)]);
        assert_eq!(rows_at(&tab, 80), ["fieldétat ok"]);
        assert_eq!(tab.marked_rows(80).1, [vec![(5..9, code())]]);
        let long = format!("key:\t{}→ next", "x".repeat(74));
        let tab = tab_with(&[(long.as_str(), Tone::Reply)]);
        let first = format!("key:{}→", "x".repeat(74));
        assert_eq!(rows_at(&tab, 80), [first.as_str(), "next"]);
        assert_eq!(tab.marked_rows(80).1, [Vec::new(), Vec::new()]);
    }

    #[test]
    fn a_reply_table_draws_as_columns() {
        let tab = tab_with(&[("| a | bb |\n|---|---|\n| c😀 | `d` |", Tone::Reply)]);
        assert_eq!(rows_at(&tab, 80), ["a   │ bb", "────┼───", "c😀 │ d"]);
        let marks = tab.marked_rows(80).1;
        assert_eq!(
            (&marks[0], &marks[2]),
            (&vec![(0..1, bold()), (6..8, bold())], &vec![(6..7, code())])
        );
        let around = tab_with(&[("intro\n\n| a |\n|---|\n| 1 |\n\nafter", Tone::Reply)]);
        assert_eq!(
            rows_at(&around, 80),
            ["intro", "", "a", "─", "1", "", "after"]
        );
    }

    #[test]
    fn a_wide_table_wraps_its_cells_inside_their_columns() {
        let tab = tab_with(&[("| k | words |\n|---|---|\n| 1 | aaa bbb ccc |", Tone::Reply)]);
        assert_eq!(
            rows_at(&tab, 11),
            ["k │ words", "──┼────────", "1 │ aaa bbb", "  │ ccc"]
        );
        assert!(
            tab.row_joins(11).iter().all(|join| *join == "\n"),
            "a table copies as drawn"
        );
        assert!(
            !rows_at(&tab, 2).is_empty(),
            "a pane narrower than the rules still lays out"
        );
    }

    #[test]
    fn only_replies_read_markdown() {
        let tab = tab_with(&[("**hi**", Tone::You), ("**x**", Tone::Plain)]);
        let rows = rows_at(&tab, 80);
        assert_eq!(
            (rows[0].trim_start(), rows[1].as_str()),
            ("**hi**", "**x**")
        );
        assert!(tab.marked_rows(80).1.iter().all(Vec::is_empty));
    }

    fn reply_app(text: &str) -> App {
        let mut app = with_right_pane(App::new(Vim, 132, 36));
        app.tabs[0].lines = tab_with(&[(text, Tone::Reply)]).lines;
        app
    }

    #[test]
    fn a_reply_draws_its_markdown_styled() {
        let app = reply_app("**Fixed** the `wrap()`");
        let s = screen(&app);
        let (row, column) = find(&s, "Fixed the wrap()").expect("the reply");
        assert_eq!(find(&s, "**"), None);
        let buf = buffer(&app);
        let bold = |x: u16| buf[(x, row)].modifier.contains(Modifier::BOLD);
        assert!(bold(column) && bold(column + 4) && !bold(column + 6));
        assert_eq!(buf[(column + 10, row)].fg, theme::ACCENT);
        assert_ne!(buf[(column + 6, row)].fg, theme::ACCENT);
    }

    #[test]
    fn a_selection_shows_over_styled_text() {
        use ratatui::crossterm::event::{
            Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };
        let mut app = reply_app("**Fixed** the `wrap()`");
        let (row, column) = find(&screen(&app), "Fixed").expect("the reply");
        for (kind, column) in [
            (MouseEventKind::Down(MouseButton::Left), column),
            (MouseEventKind::Drag(MouseButton::Left), column + 4),
        ] {
            app.handle(Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }));
        }
        let cell = buffer(&app)[(column, row)].modifier;
        assert!(cell.contains(Modifier::REVERSED | Modifier::BOLD));
    }

    #[test]
    fn a_multi_line_reply_wraps_each_line_and_keeps_its_tone() {
        let mut tab = Tab::new_session();
        let line = |text: &str, tone| ChatLine {
            text: text.to_string(),
            tone,
            item: None,
            change: None,
            under: None,
        };
        tab.lines = vec![
            line("one\ntwo three", Tone::Reply),
            line("ok\n", Tone::Label),
        ];
        assert_eq!(
            tab.wrapped_rows(5),
            [
                ("one".to_string(), Tone::Reply),
                ("two".to_string(), Tone::Reply),
                ("three".to_string(), Tone::Reply),
                ("ok".to_string(), Tone::Label),
                (String::new(), Tone::Label),
            ]
        );

        tab.lines = vec![line("a\nlonger", Tone::You)];
        let rows = rows_at(&tab, 20);
        assert_eq!(rows.len(), 2);
        let left = |row: &String| row.len() - row.trim_start().len();
        assert_eq!(left(&rows[0]), left(&rows[1]), "{rows:?}");
    }

    #[test]
    fn the_first_tab_takes_the_default_agent() {
        let (mut app, _receiver) = crate::testing::connected(Vim, 132, 36);
        crate::testing::type_text(&mut app, "hi");
        press(&mut app, "enter");
        assert_eq!(
            app.notice.as_deref(),
            Some("still connecting to the runtime")
        );
        assert_eq!(app.tabs[0].input.text(), "hi");

        let agent = |id: &str, name: &str| Agent {
            id: id.to_string(),
            name: name.to_string(),
            text: format!(" {name} agent"),
            tone: Tone::Plain,
        };
        app.apply(Update::Agents(vec![
            agent("local:default", "default"),
            agent("local:reviewer", "reviewer"),
        ]));
        assert_eq!(app.tabs[0].agent_id, "local:default");
        press(&mut app, "ctrl-c");
        let s = screen(&app);
        assert!(find(&s, "Message default").is_some());
        assert!(find(&s, "1 new session · default").is_some());

        app.push_layer(crate::app::layers::LayerKind::Picker);
        let s = screen(&app);
        assert!(find(&s, "default agent").is_some());
        assert!(find(&s, "reviewer agent").is_some());
    }

    #[test]
    fn centering_counts_columns_not_bytes() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 1));
        centered(&mut buf, Rect::new(0, 0, 10, 1), 0, "日本", Tone::Plain);
        assert_eq!(buf[(3, 0)].symbol(), "日");
    }

    #[test]
    fn the_slash_menu_shows_every_command_whole_at_40_columns() {
        for (w, h) in [(40, 16), (45, 21)] {
            let mut app = App::new(Regular, w, h);
            type_text(&mut app, "/");
            let matches = app.slash_matches();
            assert!(!matches.is_empty());
            for (index, row) in matches.iter().enumerate() {
                app.slash = Some(index);
                let text = format!(" /{:<10}{}", row.name, row.about);
                assert!(shows_words(&screen(&app), &text), "{w}x{h} {text}");
            }
        }
    }

    #[test]
    fn a_click_on_a_wrapped_slash_row_runs_it() {
        let mut app = App::new(Regular, 40, 16);
        type_text(&mut app, "/");
        let goal = app
            .slash_matches()
            .iter()
            .position(|row| row.name == "goal");
        app.slash = goal;
        click_text(&mut app, "met");
        assert_eq!(app.tabs[0].input.text(), "/goal ");
    }
}
