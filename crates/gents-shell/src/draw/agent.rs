use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Clear, Widget};

use std::time::Instant;

use super::{
    block, draw_footer, draw_no_matches, draw_row, draw_rows, logo, spinner, theme, titled_block,
    Pick,
};
use crate::app::input::TAB;
use crate::app::markdown::Marks;
use crate::app::selection::Selection;
use crate::app::transcript::{clip, Tab};
use crate::app::{App, Mode, Pane};
use crate::keys::KeySet;
use crate::layout::{running_area, titled_area, PAD_X};
use crate::sample::{note, Opens, RunState, Running, SidebarRow, Tone, SUBAGENT_MARK};
use crate::source::Context;

const WORD: &str = "g e n t s";
const HINT_SESSIONS_DOCKED: &str = "Pick a session on the left, or just start typing";
const HINT: &str = "Just start typing";
const HINT_NORMAL_SESSIONS_DOCKED: &str = "Pick a session on the left, or press i to start typing";
const HINT_NORMAL: &str = "Press i to start typing";
const TEXT_X: u16 = 4;
const SLASH_H: u16 = 15;
const SLASH_FOOTER: &str = " tab complete · enter run · esc close";
const RUNNING_STATUS_X: u16 = 32;
const RUNNING_HINT_MIN_W: u16 = 64;

pub fn draw(app: &App, area: Rect, focused: bool, sessions_docked: bool, buf: &mut Buffer) {
    header(app, Rect::new(area.x + 2, area.y, area.width - 4, 1), buf);

    let tab = &app.tabs[app.active];
    let message = message_box_area(area, app.message_rows(area));
    if let Some(since) = tab.opening {
        opening(app, tab, since, app.conversation_rect(area), buf);
    } else if tab.lines.is_empty() && tab.running.is_empty() && tab.prompts.is_empty() {
        let typing = app.keymap.set() != KeySet::Vim || app.mode == Mode::Input;
        startup(area, message.y, sessions_docked, typing, buf);
    } else {
        let rows = app.visible_rows(Pane::Agent, app.conversation_rect(area));
        let (shown, marks) = app.conversation(rows.width);
        chat(&shown, &marks, tab.scroll, rows, buf);
        if app.focus == Pane::Panel {
            let first = first_line(shown.len(), rows.height, tab.scroll);
            let asked = marks.len().max(first)..shown.len();
            let bar = Style::new().fg(theme::BRAND);
            for y in (rows.top() + (asked.start - first) as u16..rows.bottom()).take(asked.len()) {
                buf.set_string(area.x, y, super::FOCUS_BAR, bar);
            }
        }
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

fn opening(app: &App, tab: &Tab, since: Instant, rows: Rect, buf: &mut Buffer) {
    let now = app.now.unwrap_or(since);
    let subtle = Style::new().fg(theme::SUBTLE);
    let room = usize::from(rows.width);
    let fill = spinner::fill(since, now, app.motion);
    let (x, _) = buf.set_stringn(rows.x, rows.y, fill, room, subtle);
    let (x, _) = buf.set_stringn(x, rows.y, "  Opening ", room, subtle);
    let name = Style::new().fg(theme::DEFAULT);
    let left = usize::from(rows.right().saturating_sub(x));
    buf.set_stringn(x, rows.y, &tab.name, left, name);
    if now.saturating_duration_since(since) >= spinner::STILL_WAITING && rows.height > 1 {
        buf.set_stringn(rows.x, rows.y + 1, "still waiting", room, subtle);
    }
}

/// `rows` of text between its edges, a blank row above the pane's foot.
pub fn message_box_area(pane: Rect, rows: u16) -> Rect {
    Rect::new(
        pane.x,
        pane.y + pane.height - 3 - rows,
        pane.width,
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

fn header(app: &App, area: Rect, buf: &mut Buffer) {
    let tab = &app.tabs[app.active];
    let name = if tab.session.is_some() {
        tab.name.as_str()
    } else {
        "New session"
    };
    let (mut right, mut style) = (String::new(), Style::new().fg(theme::SUBTLE));
    if let Some(context) = tab.context.filter(|context| context.window > 0) {
        let Context {
            used,
            window,
            threshold,
        } = context;
        right = format!("{} · {}%", short(used), used * 100 / window);
        if threshold != 0 && used * 100 >= threshold * 95 {
            style = Style::new().fg(theme::DEL);
        } else if threshold != 0 && used * 100 >= threshold * 75 {
            style = Style::new().fg(theme::WARN);
        }
    }
    let right_w = Span::raw(&right).width();
    let agent = app.agents.iter().find(|agent| agent.id == tab.agent_id);
    let model = agent.and_then(|agent| agent.model.as_deref());
    let fits = |model: &&str| Span::raw(*model).width() + 2 + right_w < usize::from(area.width);
    let model = model.filter(fits).unwrap_or_default();
    let gap = if model.is_empty() || right.is_empty() {
        0
    } else {
        2
    };
    let used = Span::raw(model).width() + gap + right_w;
    let room = usize::from(area.width).saturating_sub(used + 1);
    let heading = Style::new().fg(theme::HEADING).add_modifier(Modifier::BOLD);
    let (x, _) = buf.set_stringn(area.x, area.y, name, room, heading);
    let room = room.saturating_sub(usize::from(x - area.x));
    let with = format!("  with {}", tab.agent);
    buf.set_stringn(x, area.y, with, room, Style::new().fg(theme::SUBTLE));
    let model_x = area.right() - used as u16;
    buf.set_string(model_x, area.y, model, Style::new().fg(theme::DEFAULT));
    buf.set_string(area.right() - right_w as u16, area.y, &right, style);
}

/// A grown message box, whose top is `box_top`, can take the hint's row but none higher.
fn startup(pane: Rect, box_top: u16, sessions_docked: bool, typing: bool, buf: &mut Buffer) {
    let (x, y, w, h) = (pane.x, pane.y, pane.width, pane.height);
    logo::draw(buf, Rect::new(x + 1, y + 2, w - 2, h - 12));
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
        draw_row(buf, area, y, text, *tone, Pick::No);
        for (cells, look) in marks.get(at).into_iter().flatten() {
            let width = cells.end.saturating_sub(cells.start);
            let cells = Rect::new(area.x + cells.start as u16, y, width as u16, 1);
            buf.set_style(cells.intersection(area), theme::look(*look));
        }
        if *tone == Tone::You {
            let left = edge.saturating_sub(2) as u16;
            let block = Rect::new(area.x + left, y, area.width - left + PAD_X, 1);
            buf.set_style(block, Style::new().bg(theme::FIELD));
        }
        if let Some((message, half)) =
            half_row(rows, at).filter(|(message, _)| on_screen.contains(message))
        {
            let left = edges[message].saturating_sub(2) as u16;
            let cells = half.repeat(usize::from(area.width - left + PAD_X));
            let style = Style::new().fg(theme::FIELD).bg(theme::BG);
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
        (Opens::Agent(_), RunState::Waiting | RunState::SignedOut) => ("!", Tone::Warn),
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
        let pick = if selected { Pick::Tinted } else { Pick::No };
        draw_row(buf, area, y, &head, tone, pick);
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
    let inside = block(buf, area, theme::FIELD, focused);
    let y = inside.y;
    let label = theme::tone(Tone::Label);
    buf.set_string(inside.x, y, "> ", label);
    let room = text_room(area);
    let text_x = area.x + TEXT_X;
    if !tab.input.is_empty() {
        let shown = tab.input.shown_in(usize::from(inside.height));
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
        let room = usize::from(inside.width);
        if let Some(answering) = app.answering(room) {
            let style = theme::tone(Tone::Warn);
            buf.set_stringn(inside.x, area.y, answering, room, style);
        }
        return;
    }
    let hint = if area.width > 40 {
        "enter send".len() + 2
    } else {
        0
    };
    let placeholder = app.placeholder(usize::from(room).saturating_sub(hint));
    buf.set_stringn(text_x, y, placeholder, room as usize, label);
    if app.no_agent().is_some() {
        return;
    }
    if area.width > 40 {
        let x = inside.right() - "enter send".len() as u16;
        buf.set_string(x, y, "enter", theme::tone(Tone::Plain));
        buf.set_string(x + "enter ".len() as u16, y, "send", label);
    }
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
    let top = message.y.saturating_sub(SLASH_H).max(pane.y);
    Rect::new(message.x, top, message.width, message.y.saturating_sub(top))
}

/// The list's rows inside `slash_area`, under its title and above its footer: none where there is
/// no room.
pub fn slash_rows(rect: Rect) -> Rect {
    let area = titled_area(rect);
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
    buf.set_style(rect, Style::new().fg(theme::DEFAULT));
    titled_block(buf, rect, "Commands and skills", false);

    let list = slash_rows(rect);
    draw_footer(app, list, list.bottom(), SLASH_FOOTER, buf);
    let rows = slash_items(app);
    if rows.is_empty() {
        draw_no_matches(list, buf);
        return;
    }
    draw_rows(buf, list, &rows, Some(selected), Pick::Chosen);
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
        buffer(app).content().iter().all(|c| c.bg != theme::HEADING)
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
                tool: None,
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
            tool: None,
        }];
        let s = screen(&app);
        let (y, x) = find(&s, "first line").expect("the bubble");
        assert_eq!(find(&s, "    second line").map(|at| at.0), Some(y + 2));
        let buf = buffer(&app);
        for row in y..y + 3 {
            assert_eq!(buf[(x - 2, row)].bg, theme::FIELD, "row {row}");
        }
    }

    #[test]
    fn a_paste_badge_is_drawn_as_a_badge() {
        let mut app = App::new(Vim, 132, 36);
        let six = "1\n2\n3\n4\n5\n6".to_string();
        app.handle(ratatui::crossterm::event::Event::Paste(six));
        let s = screen(&app);
        let (y, x) = find(&s, "[Pasted text #1 +6 lines]").expect("the badge");
        assert_eq!(buffer(&app)[(x, y)].fg, theme::BRAND);
    }

    #[test]
    fn startup_pane() {
        let s = screen(&with_right_pane(App::new(Vim, 132, 36)));
        assert_eq!(find(&s, "New session  with Engineer"), Some((1, 30)));
        assert_eq!(find(&s, "g e n t s"), Some((24, 57)));
        let hint = "Pick a session on the left, or just start typing";
        assert_eq!(find(&s, hint), Some((26, 38)));
        assert_eq!(find(&s, "Message Engineer"), Some((31, 32)));
        assert_eq!(find(&s, "enter send"), Some((31, 84)));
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

        let mut app = with_right_pane(App::new(Vim, 110, 24));
        press(&mut app, "esc");
        let s = screen(&app);
        let (row, column) = find(&s, docked).expect("the line inside the narrowest pane");
        assert!(column > 28 && column + 54 < 101, "{column}");
        assert_eq!(row, 14);

        let mut app = with_right_pane(App::new(Emacs, 132, 36));
        press(&mut app, "esc");
        assert!(find(&screen(&app), "just start typing").is_some());
    }

    #[test]
    fn logo_sits_where_the_pictures_put_it() {
        let buf = buffer(&with_right_pane(App::new(Vim, 132, 36)));
        assert_eq!(buf[(59, 6)].bg, theme::HEADING);
        assert_ne!(buf[(58, 6)].bg, theme::HEADING);
        assert_eq!(buf[(41, 9)].bg, theme::HEADING);
        assert_ne!(buf[(40, 9)].bg, theme::HEADING);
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
        assert_eq!(column + text.len() as u16, 92);
        let buf = buffer(&app);
        assert_eq!(buf[(column - 2, row)].bg, theme::FIELD);
        assert_eq!(buf[(92, row)].bg, theme::FIELD);
        assert_eq!(buf[(93, row)].bg, theme::FIELD);
        assert_ne!(buf[(column - 3, row)].bg, theme::FIELD);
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
                tool: None,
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
            assert_eq!(buf[(column - 1, row)].bg, theme::FIELD, "{text}");
            assert_eq!(buf[(column - 2, row)].bg, theme::FIELD, "{text}");
        }
        let (row, column) = find(&s, widest).expect("the widest row");
        let end = column + widest.len() as u16;
        assert_eq!(end, 39, "two cells before the conversation's right edge");
        assert_eq!(buf[(39, row)].bg, theme::FIELD);
        assert_eq!(buf[(40, row)].bg, theme::FIELD);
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
            for x in column - 2..41 {
                let cell = &buf[(x, y)];
                assert_eq!(cell.symbol(), half, "{x} {y}");
                assert_eq!((cell.fg, cell.bg), (theme::FIELD, theme::BG), "{x} {y}");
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
    fn a_reply_is_body_text_without_a_tint() {
        let app = chat_app();
        let buf = buffer(&app);
        let (reply, column) = find(&screen(&app), "Moving them").expect("the reply");
        assert_eq!(column, 31);
        assert_eq!(buf[(column, reply)].fg, theme::DEFAULT);
        for x in 28..column + 11 {
            assert_eq!(buf[(x, reply)].bg, theme::BG, "column {x}");
        }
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
            tool: None,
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
        assert_eq!(find(&s, "Group the sign-in").map(|at| at.0), Some(3));
        assert!(no_logo(&app));
        assert_eq!(find(&s, "Message Engineer"), Some((31, 32)));
    }

    #[test]
    fn chat_uses_the_agent_of_the_tab() {
        let mut app = App::new(Vim, 132, 36);
        app.tabs[0].agent = "Reviewer".to_string();
        app.tabs[0].lines = sample_chat();
        let s = screen(&app);
        assert_eq!(find(&s, "Reviewer"), Some((1, 48)));
        assert_eq!(find(&s, "Engineer"), None);
    }

    #[test]
    fn short_window_has_no_logo_and_no_overlap() {
        let app = App::new(Vim, 60, 16);
        let s = screen(&app);
        assert!(no_logo(&app));
        assert_eq!(find(&s, "g e n t s").map(|(row, _)| row), Some(4));
        assert_eq!(find(&s, "Just start typing").map(|(row, _)| row), Some(6));
        assert_eq!(find(&s, "Message Engineer").map(|(row, _)| row), Some(11));
    }

    #[test]
    fn the_header_replaces_the_tab_bar() {
        let app = with_sample_session(App::new(Vim, 132, 36));
        let s = screen(&app);
        let name = app.tabs[app.active].name.clone();
        let (row, column) = find(&s, &name).expect("the header");
        let line = &s[usize::from(row)..=usize::from(row)];
        assert!(shows_words(line, &format!("{name} with Engineer")));
        let buf = buffer(&app);
        assert_eq!(row, 1);
        assert_eq!(buf[(column, row)].fg, theme::HEADING);
        assert!(buf[(column, row)].modifier.contains(Modifier::BOLD));
        let with = find(&s, "with Engineer").expect("the agent").1;
        assert_eq!(buf[(with, row)].fg, theme::SUBTLE);
        assert!(s[1..3].iter().all(|line| !line.contains('─')));
    }

    #[test]
    fn a_session_not_yet_named_reads_new_session() {
        let app = App::new(Vim, 132, 36);
        assert!(shows_words(
            &screen(&app)[1..2],
            "New session with Engineer"
        ));
    }

    #[test]
    fn message_box_follows_pane_focus() {
        let mut app = with_right_pane(App::new(Vim, 132, 36));
        let buf = buffer(&app);
        for y in 30..33 {
            assert_eq!(buf[(28, y)].symbol(), "▎", "row {y}");
            assert_eq!(buf[(28, y)].fg, theme::BRAND, "row {y}");
            assert_eq!(buf[(95, y)].bg, theme::FIELD, "row {y}");
        }

        app.focus = crate::app::Pane::Sessions;
        let buf = buffer(&app);
        assert_eq!(buf[(28, 30)].symbol(), " ");
        assert_eq!(buf[(28, 30)].bg, theme::FIELD);
    }

    #[test]
    fn the_message_box_reads_as_its_placeholder_and_hint() {
        let app = with_right_pane(App::new(Vim, 132, 36));
        let (s, buf) = (screen(&app), buffer(&app));
        assert_eq!(find(&s, "> Message Engineer"), Some((31, 30)));
        assert_eq!(buf[(32, 31)].fg, theme::SUBTLE);
        assert_eq!(find(&s, "enter send"), Some((31, 84)));
        assert_eq!(
            (buf[(84, 31)].fg, buf[(90, 31)].fg),
            (theme::DEFAULT, theme::SUBTLE)
        );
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
    fn the_header_shows_context_as_tokens_and_percent() {
        let mut app = with_right_pane(App::new(Vim, 132, 36));
        assert_eq!(find(&screen(&app), " · 12%"), None);
        told(&mut app, 24_000, 150_000);
        let s = screen(&app);
        let (row, column) = find(&s, "24k · 12%").expect("the context");
        assert_eq!(row, 1);
        assert_eq!(buffer(&app)[(column, row)].fg, theme::SUBTLE);
        assert_eq!(find(&s, "compacts at"), None);
    }

    #[test]
    fn the_context_turns_amber_then_red_near_compaction() {
        for (used, threshold, colour) in [
            (112_499, 150_000, theme::SUBTLE),
            (112_500, 150_000, theme::WARN),
            (142_499, 150_000, theme::WARN),
            (142_500, 150_000, theme::DEL),
            (5_000, 0, theme::SUBTLE),
        ] {
            let mut app = with_right_pane(App::new(Vim, 132, 36));
            told(&mut app, used, threshold);
            let label = format!("{} · {}%", short(used), used / 2_000);
            let (y, x) = find(&screen(&app), &label).expect("the label");
            assert_eq!(buffer(&app)[(x, y)].fg, colour, "{used} of {threshold}");
        }
    }

    #[test]
    fn a_long_name_gives_way_to_the_context() {
        let mut app = App::new(Vim, 45, 21);
        app.tabs[0].session = Some("s1".to_string());
        app.tabs[0].name = "a very long session name that overflows".to_string();
        app.tabs[0].context = Some(Context {
            used: 99_900,
            window: 98_304,
            threshold: 73_728,
        });
        assert!(find(&screen(&app), "99.9k · 101%").is_some());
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
        assert_eq!(find(&s, "line 19"), Some((9, 4)));
        assert_eq!(find(&s, "line 13"), Some((3, 4)));
        assert_eq!(find(&s, "line 12"), None);

        app.tabs[0].scroll = 2;
        let s = screen(&app);
        assert_eq!(find(&s, "line 17"), Some((9, 4)));
        assert_eq!(find(&s, "line 18"), None);

        app.tabs[0].scroll = 500;
        assert_eq!(find(&screen(&app), "line 0"), Some((3, 4)));
    }

    #[test]
    fn long_lines_stay_inside_the_pane() {
        let mut app = App::new(Vim, 70, 24);
        app.tabs[0] = tab_of(&[&"x".repeat(200)]);
        let buf = buffer(&app);
        assert_eq!(buf[(65, 5)].symbol(), "x");
        for x in 66..70 {
            assert_eq!(buf[(x, 5)].symbol(), " ", "column {x}");
        }
        assert_eq!(buf[(4, 6)].symbol(), "x");
    }

    #[test]
    fn wrapped_emoji_stays_inside_the_pane() {
        let mut app = App::new(Vim, 70, 24);
        app.tabs[0] = tab_of(&[&"✔\u{fe0f}".repeat(60)]);
        let buf = buffer(&app);
        for y in 3..18 {
            for x in 66..70 {
                assert_eq!(buf[(x, y)].symbol(), " ", "row {y} column {x}");
            }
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
                tool: None,
            })
            .collect();
        tab
    }

    fn bold() -> Look {
        Look {
            modifier: Modifier::BOLD,
            code: false,
            heading: false,
        }
    }

    fn code() -> Look {
        Look {
            modifier: Modifier::empty(),
            code: true,
            heading: false,
        }
    }

    fn head() -> Look {
        Look {
            modifier: Modifier::BOLD | Modifier::UNDERLINED,
            code: false,
            heading: true,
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
        assert_eq!(rows_at(&tab, 80), ["a    bb", "c😀  d"]);
        let marks = tab.marked_rows(80).1;
        assert_eq!(
            marks,
            [vec![(0..1, head()), (5..7, head())], vec![(5..6, code())]]
        );
        let around = tab_with(&[("intro\n\n| a |\n|---|\n| 1 |\n\nafter", Tone::Reply)]);
        assert_eq!(rows_at(&around, 80), ["intro", "", "a", "1", "", "after"]);
    }

    #[test]
    fn a_table_head_draws_as_underlined_headings() {
        let app = reply_app("| a | bb |\n|---|---|\n| c | d |");
        let (row, column) = find(&screen(&app), "a  bb").expect("the head");
        let cell = &buffer(&app)[(column, row)];
        assert_eq!(cell.fg, theme::HEADING);
        assert!(cell
            .modifier
            .contains(Modifier::BOLD | Modifier::UNDERLINED));
    }

    #[test]
    fn a_wide_table_wraps_its_cells_inside_their_columns() {
        let tab = tab_with(&[("| k | words |\n|---|---|\n| 1 | aaa bbb ccc |", Tone::Reply)]);
        assert_eq!(rows_at(&tab, 11), ["k  words", "1  aaa bbb", "   ccc"]);
        assert!(
            tab.row_joins(11).iter().all(|join| *join == "\n"),
            "a table copies as drawn"
        );
        assert!(
            !rows_at(&tab, 2).is_empty(),
            "a pane narrower than the gaps still lays out"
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
        assert_eq!(buf[(column + 10, row)].bg, theme::INLINE_CODE);
        assert_ne!(buf[(column + 6, row)].bg, theme::INLINE_CODE);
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
            tool: None,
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
            model: None,
            account: None,
            role: None,
            ready: crate::source::Readiness::Ready,
        };
        app.apply(Update::Agents(vec![
            agent("local:default", "default"),
            agent("local:reviewer", "reviewer"),
        ]));
        assert_eq!(app.tabs[0].agent_id, "local:default");
        press(&mut app, "ctrl-c");
        let s = screen(&app);
        assert!(find(&s, "Message default").is_some());
        assert!(find(&s, "New session  with default").is_some());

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
