use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Clear, Widget};

use std::time::Instant;

use super::{
    block, draw_footer, draw_no_matches, draw_row, draw_rows, panel, spinner, status, theme,
    titled_block, Pick,
};
use crate::app::bang::{SHELL_VERB, STOP_KEY};
use crate::app::input::wrap::{columns, Row};
use crate::app::input::{LineInput, TAB};
use crate::app::markdown::Marks;
use crate::app::selection::{Selection, SelectionSurface};
use crate::app::strip::{self, StripRow, Unsent};
use crate::app::transcript::{clip, Tab, Tool, ToolState};
use crate::app::{App, Pane};
use crate::keys::{in_key_set, KeyCtx};
use crate::layout::{running_area, titled_area, HEADER_FULL_W, NARROW_W, PAD_X};
use crate::sample::{note, RunState, SidebarRow, Tone};
use crate::source::Context;

const TEXT_X: u16 = 4;
const SLASH_H: u16 = 15;
const SLASH_FOOTER: &str = " tab complete · enter run · esc close";
const RUNNING_HINT_MIN_W: u16 = 64;
/// The key that selects the running rows from the message box, named in the strip's corner.
const SELECT_RUNNING: &str = "ctrl-↑ select";

pub fn draw(app: &App, area: Rect, focused: bool, buf: &mut Buffer) -> Option<String> {
    header(app, Rect::new(area.x + 2, area.y, area.width - 4, 1), buf);

    let tab = &app.tabs[app.active];
    let message = message_box_area(area, app.message_rows(area), app.box_pad());
    if let Some(since) = tab.opening {
        opening(app, tab, since, app.conversation_rect(area), buf);
    } else {
        let (pin, rows) = app.pinned(app.visible_rows(Pane::Agent, app.conversation_rect(area)));
        let (shown, marks, tools) = app.conversation(rows.width);
        chat(&shown, &marks, tab.scroll, rows, buf);
        if let Some((row, marks)) = pin.and_then(|start| app.pin_row(start, rows.width)) {
            let pin = Rect {
                y: rows.y - 1,
                height: 1,
                ..rows
            };
            chat(&[(row, Tone::You)], &[marks], 0, pin, buf);
        }
        let first = first_line(shown.len(), rows.height, tab.scroll);
        let stops = app.esc_stops() && app.size.0 >= NARROW_W;
        let stop = stops.then(|| in_key_set(app.keymap.set(), "esc"));
        running_tools(app, &tools, stop.as_deref(), first, rows, buf);
        if let Some(selection) = app
            .selection
            .filter(|selection| selection.surface == SelectionSurface::Transcript)
        {
            selected(selection, shown.len(), tab.scroll, rows, buf);
        }
    }
    running_rows(app, tab, area, buf);
    let typing = app.focus == Pane::Panel && app.ctx() == KeyCtx::Input;
    let mut drawn_prompt = None;
    if let Some((shown, rect)) = app.panel_area(area) {
        let focused = app.focus == Pane::Panel && app.ctx() != KeyCtx::SearchLine && !typing;
        if panel::draw(buf, rect, &shown, focused) {
            drawn_prompt = app.active_prompts().first().map(|p| p.item.clone());
        }
        if let Some(selection) = app
            .selection
            .filter(|selection| selection.surface == SelectionSurface::Panel)
        {
            panel::highlight_selection(buf, rect, selection);
        }
    }
    if !app.panel_takes_box() {
        message_box(app, message, focused || typing, buf);
    }
    if let Some(selected) = app.slash {
        slash_list(app, selected, area, buf);
        drawn_prompt = None;
    }
    drawn_prompt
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

/// `rows` of text between padding rows `pad` tall, a blank row above the pane's foot.
pub fn message_box_area(pane: Rect, rows: u16, pad: u16) -> Rect {
    let height = rows + 2 * pad;
    Rect::new(pane.x, pane.bottom() - 1 - height, pane.width, height)
}

/// The columns the message box's text wraps at, in a box `width` wide.
pub fn text_room(width: u16) -> u16 {
    width.saturating_sub(TEXT_X + 2)
}

pub fn cursor(app: &App, pane: Rect) -> Position {
    let (rows, pad) = (app.message_rows(pane), app.box_pad());
    let area = message_box_area(pane, rows, pad);
    let input = &app.tabs[app.active].input;
    let caption = u16::from(app.box_caption());
    let wrapped = input.wrap(text_room(area.width));
    let shown = input.window(&wrapped, usize::from(rows - caption));
    let (row, column) = wrapped.cursor;
    Position::new(
        area.x + TEXT_X + column,
        area.y + pad + caption + (row - shown.start) as u16,
    )
}

/// The session's name and agent at the left; at the right, where the sessions list is hidden, the
/// sessions that need you, then the model and the context. The model gives way to the rest, and
/// narrower windows drop the agent and the context, then the model, and count the sessions that
/// need you.
fn header(app: &App, area: Rect, buf: &mut Buffer) {
    let tab = &app.tabs[app.active];
    let (full, narrow) = (app.size.0 >= HEADER_FULL_W, app.size.0 < NARROW_W);
    let name = if tab.session.is_some() {
        tab.name.as_str()
    } else {
        "New session"
    };
    let listed = app.panes().is_some_and(|panes| panes.sessions.is_some());
    let waiting = app.needing_you();
    let note = waiting.first().filter(|_| !listed).map(|first| {
        let who = match narrow {
            true => waiting.len().to_string(),
            false => first.clone(),
        };
        (format!("! {who} needs you"), Style::new().fg(theme::WARN))
    });
    let context = tab.context.filter(|context| full && context.window > 0);
    let context = context.map(context_label);
    let agent = app.agents.iter().find(|agent| agent.id == tab.agent_id);
    let model = agent.and_then(|agent| agent.model.clone());
    let span = |(text, _): &(String, Style)| Span::raw(text).width() + 2;
    let others: usize = [&note, &context].into_iter().flatten().map(span).sum();
    let taken = Span::raw(name).width() + others;
    let fits = |model: &String| Span::raw(model).width() + taken < usize::from(area.width);
    let model = model.filter(|model| !narrow && fits(model));
    let model = model.map(|model| (model, Style::new().fg(theme::DEFAULT)));
    let right: Vec<_> = [note, model, context].into_iter().flatten().collect();
    let used = right.iter().map(span).sum::<usize>().saturating_sub(2);
    let mut x = area.right().saturating_sub(used as u16);
    let room = usize::from(x.saturating_sub(area.x + 1));
    let heading = Style::new().fg(theme::HEADING).add_modifier(Modifier::BOLD);
    let (end, _) = buf.set_stringn(area.x, area.y, name, room, heading);
    if full {
        let room = room.saturating_sub(usize::from(end - area.x));
        let with = format!("  with {}", tab.agent);
        buf.set_stringn(end, area.y, with, room, Style::new().fg(theme::SUBTLE));
    }
    for (text, style) in &right {
        x = buf.set_stringn(x, area.y, text, usize::MAX, *style).0 + 2;
    }
}

/// The context as tokens and a percent of the window, amber then red near compaction.
fn context_label(context: Context) -> (String, Style) {
    let Context {
        used,
        window,
        threshold,
    } = context;
    let colour = match threshold {
        0 => theme::SUBTLE,
        _ if used * 100 >= threshold * 95 => theme::DEL,
        _ if used * 100 >= threshold * 75 => theme::WARN,
        _ => theme::SUBTLE,
    };
    let label = format!("{} · {}%", short(used), used * 100 / window);
    (label, Style::new().fg(colour))
}

pub fn first_line(total: usize, height: u16, scroll: usize) -> usize {
    total.saturating_sub(usize::from(height) + scroll)
}

/// A conversation's rows, `scroll` rows up from its end, as the tab and the sidebar draw them,
/// each row styled by its `marks`; rows past them draw plain. Your message and a reply's code
/// blocks are tinted blocks: from their text's edge, or the conversation's, out to its padding.
pub(crate) fn chat(
    rows: &[(String, Tone)],
    marks: &[Marks],
    scroll: usize,
    area: Rect,
    buf: &mut Buffer,
) {
    let edges = bubble_edges(rows);
    let first = first_line(rows.len(), area.height, scroll);
    let shown = rows[first..].iter().zip(&edges[first..]);
    for (at, (((text, tone), edge), y)) in (first..).zip(shown.zip(area.top()..area.bottom())) {
        let tint = match tone {
            Tone::You => Some((area.x + *edge as u16, theme::FIELD)),
            Tone::Code => Some((area.x, theme::CODE)),
            _ => None,
        };
        if let Some((text_x, fill)) = tint {
            let left = text_x.saturating_sub(PAD_X);
            let block = Rect::new(left, y, area.right() + PAD_X - left, 1);
            buf.set_style(block, Style::new().bg(fill));
        }
        draw_row(buf, area, y, text, *tone, Pick::No);
        for (cells, look) in marks.get(at).into_iter().flatten() {
            let width = cells.end.saturating_sub(cells.start);
            let cells = Rect::new(area.x + cells.start as u16, y, width as u16, 1);
            buf.set_style(cells.intersection(area), theme::look(*look));
        }
    }
}

/// Over `chat`'s rows from `first`: each running tool's spinner, and at its right, before what its
/// row ends in, how long it has run and `stop`, the key that stops it, where it does. Whatever of
/// the subject they cover ends in `…`.
pub(crate) fn running_tools(
    app: &App,
    tools: &[Option<(&Tool, usize)>],
    stop: Option<&str>,
    first: usize,
    area: Rect,
    buf: &mut Buffer,
) {
    let shown = tools.iter().skip(first).zip(area.top()..area.bottom());
    for (tool, y) in shown {
        let Some((tool, kept)) = tool.filter(|(tool, _)| tool.state == ToolState::Running) else {
            continue;
        };
        let spin = app.spin(tool.since).to_string();
        buf.set_string(area.x, y, spin, Style::new().fg(theme::BRAND));
        let stop = match tool.verb == SHELL_VERB {
            true => (app.size.0 >= NARROW_W).then_some(STOP_KEY),
            false => stop,
        };
        let spent = app.spent(tool.since);
        let stops = stop.map(|key| format!("{key} stop"));
        let right = [spent.as_deref(), stops.as_deref()].into_iter().flatten();
        let right = right.collect::<Vec<_>>().join("  ");
        if right.is_empty() {
            continue;
        }
        let kept = if kept > 0 { kept as u16 + 2 } else { 0 };
        let end = area.right().saturating_sub(kept).max(area.x + 2);
        let x = end.saturating_sub(Span::raw(&right).width() as u16);
        let gap = x.saturating_sub(2).max(area.x + 2);
        let covered = (gap..end).any(|x| buf[(x, y)].symbol() != " ");
        let blank = " ".repeat(usize::from(end - gap));
        buf.set_string(gap, y, blank, Style::new());
        if covered {
            buf.set_string(gap - 1, y, "…", Style::new().fg(theme::DEFAULT));
        }
        let mut x = x;
        if let Some(spent) = &spent {
            let subtle = Style::new().fg(theme::SUBTLE);
            x = buf.set_stringn(x, y, spent, usize::MAX, subtle).0 + 2;
        }
        if let Some(key) = stop {
            key_hint(buf, x, y, key, "stop");
        }
    }
}

/// Draws `key action` from `x`, the key in default and the action subtle as the status row draws
/// them, and gives the column after it.
fn key_hint(buf: &mut Buffer, x: u16, y: u16, key: &str, action: &str) -> u16 {
    let (x, _) = buf.set_stringn(x, y, key, usize::MAX, Style::new().fg(theme::DEFAULT));
    let subtle = Style::new().fg(theme::SUBTLE);
    buf.set_stringn(x, y, format!(" {action}"), usize::MAX, subtle)
        .0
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

/// A running row's mark, its colour and its status's: a spinner while it works, `…` while it waits
/// on you, `!` signed out, `✗` failed, `✓` done.
fn run_state(app: &App, state: RunState) -> (char, Color, Color) {
    match state {
        RunState::Working => (app.spin(None), theme::FAINT, theme::SUBTLE),
        RunState::Waiting => ('…', theme::WARN, theme::WARN),
        RunState::SignedOut => ('!', theme::WARN, theme::WARN),
        RunState::Failed => ('✗', theme::DEL, theme::DEL),
        RunState::Done => ('✓', theme::SUBTLE, theme::SUBTLE),
    }
}

/// Each row: its mark, name and task, and its status at the right, with the key that signs in a
/// signed-out agent. The statuses end on one column, clear of the hint for the key that selects
/// the rows. A narrow window drops the tasks. The folded workers end the rows as one subtle
/// `✓ N finished`.
fn running_rows(app: &App, tab: &Tab, pane: Rect, buf: &mut Buffer) {
    let strip = tab.strip();
    if strip.is_empty() {
        return;
    }
    let area = running_area(app.above_message(pane), strip.len() as u16);
    let width = |text: &str| Span::raw(text).width() as u16;
    let hint = if app.can_fall_into_running() {
        Some("j select")
    } else if app.can_enter_running() {
        Some(SELECT_RUNNING)
    } else {
        None
    };
    let hint = hint.filter(|_| tab.running_sel.is_none() && area.width >= RUNNING_HINT_MIN_W);
    let edge = area.right() - hint.map_or(0, |hint| width(hint) + 2);
    let jump = status::jump(app.keymap.set(), app.mode);
    for (index, (row, y)) in strip.iter().zip(area.top()..area.bottom()).enumerate() {
        let selected = tab.running_sel == Some(index);
        let line = Rect::new(area.x, y, edge - area.x, 1);
        let running = match row {
            StripRow::Running(running) => running,
            StripRow::Queued(entry, next) => {
                let status = match (entry.steering, next) {
                    (true, _) => "steering",
                    (false, true) => "next",
                    (false, false) => "queued",
                };
                let skills = entry.skills.iter().map(|skill| format!("/{skill} "));
                let text = format!("{}{}", skills.collect::<String>(), entry.text);
                let label = theme::tone(Tone::Label);
                message_row(buf, line, ('·', label), &text, (status, label), selected);
                continue;
            }
            StripRow::Unsent(message) => {
                let del = Style::new().fg(theme::DEL);
                let status = failure_status(message, line.width);
                message_row(
                    buf,
                    line,
                    ('✗', del),
                    &message.text,
                    (&status, del),
                    selected,
                );
                continue;
            }
            StripRow::Finished(folded) => {
                let text = format!("✓ {} finished", folded.len());
                match selected {
                    true => draw_row(buf, area, y, &text, Tone::Plain, Pick::Tinted),
                    false => {
                        let subtle = Style::new().fg(theme::SUBTLE);
                        buf.set_stringn(area.x, y, &text, usize::from(area.width), subtle);
                    }
                }
                continue;
            }
        };
        let (mark, marked, said) = run_state(app, running.state);
        let signs_in = running.state == RunState::SignedOut;
        let sign_in = if signs_in { width(jump) + 10 } else { 0 };
        let head = format!("{mark} {:<11}", running.name);
        let named = area.x + width(&head) + 2;
        let status_x = edge
            .saturating_sub(width(&running.status) + sign_in)
            .max(named);
        let room = match app.size.0 < NARROW_W {
            true => 0,
            false => usize::from(status_x.saturating_sub(named + 1)),
        };
        let head = match room {
            0 => head,
            room => format!("{head} {}", clip(&running.job, room)),
        };
        let said = if selected {
            draw_row(buf, area, y, &head, Tone::Plain, Pick::Tinted);
            theme::SELECTED
        } else {
            let secondary = Style::new().fg(theme::SECONDARY);
            buf.set_stringn(area.x, y, &head, usize::from(area.width), secondary);
            let name = Rect::new(area.x + 2, y, width(&running.name), 1);
            buf.set_style(name.intersection(area), Style::new().fg(theme::DEFAULT));
            buf.set_style(Rect::new(area.x, y, 1, 1), Style::new().fg(marked));
            Style::new().fg(said)
        };
        let status = clip(&running.status, usize::from(edge.saturating_sub(status_x)));
        let (x, _) = buf.set_stringn(status_x, y, status, usize::MAX, said);
        if signs_in && x + sign_in <= edge {
            key_hint(buf, x + 2, y, jump, "sign in");
        }
    }
    if let Some(hint) = hint {
        let x = area.right() - width(hint);
        buf.set_string(x, area.bottom() - 1, hint, theme::tone(Tone::Label));
    }
}

fn failure_status(message: &Unsent, width: u16) -> String {
    const LABEL: &str = "not sent  ";
    let room = usize::from(width.saturating_sub(3));
    let shared = room.saturating_sub(LABEL.len());
    let preview = Span::raw(strip::first_line(&message.text))
        .width()
        .min(shared / 2);
    let status = format!("{LABEL}{}", message.reason);
    clip(status.trim_end(), room - preview)
}

/// A message's strip row on `line`: its mark and first line, cut before its status at the
/// right edge, in Label but for the styles given.
fn message_row(
    buf: &mut Buffer,
    line: Rect,
    (mark, marked): (char, Style),
    text: &str,
    (status, said): (&str, Style),
    selected: bool,
) {
    let width = |text: &str| Span::raw(text).width() as u16;
    let status_x = line.right().saturating_sub(width(status)).max(line.x + 2);
    let room = usize::from(status_x.saturating_sub(line.x + 3));
    let first = strip::first_line(text);
    let head = format!("{mark} {}", clip(first, room));
    if selected {
        draw_row(buf, line, line.y, &head, Tone::Plain, Pick::Tinted);
        buf.set_stringn(status_x, line.y, status, usize::MAX, theme::SELECTED);
        return;
    }
    let label = theme::tone(Tone::Label);
    buf.set_stringn(line.x, line.y, &head, usize::from(line.width), label);
    buf.set_style(Rect::new(line.x, line.y, 1, 1), marked);
    buf.set_stringn(status_x, line.y, status, usize::MAX, said);
}

/// The box's caption while it edits a queued message.
const EDITING: &str = "editing queued message   enter save   esc cancel";

fn message_box(app: &App, area: Rect, focused: bool, buf: &mut Buffer) {
    let tab = &app.tabs[app.active];
    block(buf, area, theme::FIELD, focused);
    let inside = area.inner(Margin::new(PAD_X, app.box_pad()));
    let caption = u16::from(app.box_caption());
    let editing = tab.editing.as_ref().map(|_| EDITING.to_string());
    if let Some(editing) = editing.filter(|_| caption > 0) {
        let room = usize::from(inside.width);
        buf.set_stringn(inside.x, inside.y, editing, room, theme::tone(Tone::Warn));
    }
    let y = inside.y + caption;
    let label = theme::tone(Tone::Label);
    let (glyph, enter) = match tab.shell {
        Some(_) => ("! ", "enter run"),
        None => ("> ", "enter send"),
    };
    buf.set_string(inside.x, y, glyph, label);
    let room = text_room(area.width);
    let text_x = area.x + TEXT_X;
    if !tab.input.is_empty() {
        let wrapped = tab.input.wrap(room);
        let shown = tab
            .input
            .window(&wrapped, usize::from(inside.height - caption));
        for (row, y) in wrapped.rows[shown].iter().zip(y..) {
            let line = &tab.input.lines()[row.line];
            let text = line.text()[row.range.clone()].replace('\t', TAB);
            buf.set_stringn(text_x, y, &text, room as usize, theme::tone(Tone::Plain));
            badges(line, row, Rect::new(text_x, y, room, 1), buf);
        }
        return;
    }
    let hint = if area.width > 40 { enter.len() + 2 } else { 0 };
    if !app.voice_heard.is_empty() {
        let heard = clip_start(&app.voice_heard, usize::from(room));
        let style = theme::tone(Tone::Plain).add_modifier(Modifier::ITALIC);
        buf.set_stringn(text_x, y, heard, room as usize, style);
        return;
    }
    let placeholder = app.placeholder(usize::from(room).saturating_sub(hint));
    buf.set_stringn(text_x, y, placeholder, room as usize, label);
    if app.no_agent().is_some() && tab.shell.is_none() {
        return;
    }
    if area.width > 40 {
        let x = inside.right() - enter.len() as u16;
        let (key, action) = enter.split_once(' ').unwrap_or((enter, ""));
        buf.set_string(x, y, key, theme::tone(Tone::Plain));
        buf.set_string(x + key.len() as u16 + 1, y, action, label);
    }
}

/// Each part of a badge on `row`, drawn in `area`, in the label tone.
fn badges(line: &LineInput, row: &Row, area: Rect, buf: &mut Buffer) {
    let text = line.text();
    for badge in line.badges() {
        for (at, _) in text.match_indices(badge) {
            let start = at.max(row.range.start);
            let end = (at + badge.len()).min(row.range.end);
            if start < end {
                let x = columns(&text[row.range.start..start]) as u16;
                let w = (columns(&text[start..end]) as u16).min(area.width.saturating_sub(x));
                let part = Rect::new(area.x + x, area.y, w, 1);
                buf.set_style(part, theme::tone(Tone::Label));
            }
        }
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

/// Above the message box, below the header and its blank row.
pub fn slash_area(pane: Rect, message_rows: u16, pad: u16) -> Rect {
    let message = message_box_area(pane, message_rows, pad);
    let top = message.y.saturating_sub(SLASH_H).max(pane.y + 2);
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
    let rect = slash_area(pane, app.message_rows(pane), app.box_pad());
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
    use crate::app::transcript::{sample_chat, ChatLine, Tab, Tool, ToolState};
    use crate::app::Mode;
    use crate::keys::KeySet::{self, Emacs, Regular, Vim};
    use crate::layout::{layout, Screen};
    use crate::sample::{Opens, Running, Tone};
    use crate::source::{Agent, Update};
    use crate::testing::{
        asking, buffer, click_text, find, line, press, screen, shows_words, type_text,
        unpinned_rows, with_right_pane, with_sample_session,
    };
    use ratatui::style::Modifier;
    use std::time::Duration;

    fn tab_of(texts: &[&str]) -> Tab {
        let mut tab = Tab::new_session();
        tab.welcome = false;
        tab.lines = texts
            .iter()
            .map(|text| ChatLine {
                text: text.to_string(),
                tone: Tone::Plain,
                item: None,
                change: None,
                under: None,
                tool: None,
                request: None,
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
            request: None,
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
        assert_eq!(buffer(&app)[(x, y)].fg, theme::SUBTLE);
    }

    #[test]
    fn the_empty_message_box_shows_what_the_user_is_saying() {
        let mut app = with_right_pane(App::new(Regular, 132, 36));
        let placeholder = find(&screen(&app), "What should we work on?").expect("the placeholder");
        let (row, column) = placeholder;
        app.apply(Update::VoiceHeard("What is two plus two".to_string()));
        let s = screen(&app);
        assert_eq!(find(&s, "What is two plus two"), Some(placeholder));
        assert_eq!(find(&s, "What should we work on?"), None);
        assert!(buffer(&app)[(column, row)]
            .modifier
            .contains(Modifier::ITALIC));

        let long = format!("{} the newest words", "and then ".repeat(30));
        app.apply(Update::VoiceHeard(long));
        let shown = &screen(&app)[usize::from(row)];
        assert!(
            shown.contains("…") && shown.contains("the newest words"),
            "{shown}"
        );

        app.apply(Update::VoiceHeard(String::new()));
        assert_eq!(
            find(&screen(&app), "What should we work on?"),
            Some(placeholder)
        );

        app.apply(Update::VoiceHeard("still talking".to_string()));
        app.apply(Update::Voice(None));
        assert_eq!(find(&screen(&app), "still talking"), None);

        app.apply(Update::VoiceHeard("spoken words".to_string()));
        type_text(&mut app, "typed");
        let s = screen(&app);
        assert!(find(&s, "typed").is_some());
        assert_eq!(
            find(&s, "spoken words"),
            None,
            "a typed draft is never covered"
        );
    }

    #[test]
    fn clip_start_keeps_the_end() {
        assert_eq!(clip_start("short", 10), "short");
        assert_eq!(clip_start("one two three", 6), "…three");
        assert_eq!(clip_start("界界界", 4), "…界");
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
        assert_eq!(buf[(column - 2, row)].bg, theme::FIELD);
        assert_eq!(buf[(94, row)].bg, theme::FIELD);
        assert_eq!(buf[(95, row)].bg, theme::FIELD);
        assert_ne!(buf[(column - 3, row)].bg, theme::FIELD);
    }

    fn chat_of(lines: &[(&str, Tone)]) -> App {
        chat_sized(45, 21, lines)
    }

    fn chat_sized(width: u16, height: u16, lines: &[(&str, Tone)]) -> App {
        let mut app = App::new(Vim, width, height);
        app.tabs[0].lines = lines.iter().map(|&(text, tone)| line(text, tone)).collect();
        app
    }

    #[test]
    fn your_message_has_two_columns_of_tint_each_side() {
        let mut app = with_sample_session(App::new(Vim, 45, 21));
        app.tabs[app.active].prompts.clear();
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
        assert_eq!(end, 41, "at the conversation's right edge");
        assert_eq!(buf[(41, row)].bg, theme::FIELD);
        assert_eq!(buf[(42, row)].bg, theme::FIELD);
    }

    #[test]
    fn two_of_your_messages_in_a_row_keep_a_plain_gap() {
        let app = chat_of(&[
            ("First.", Tone::You),
            ("", Tone::Plain),
            ("Second.", Tone::You),
        ]);
        let (s, buf) = (screen(&app), buffer(&app));
        let (first, _) = find(&s, "First.").expect("your first message");
        assert_eq!(find(&s, "Second.").map(|at| at.0), Some(first + 4));
        let gap = first + 2;
        assert!(
            (0..45).all(|x| buf[(x, gap)].bg != theme::FIELD),
            "row {gap}"
        );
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
            request: None,
        }];
        let rows = rows_at(&tab, 56);
        assert!(rows.len() > 3);
        let left = |row: &String| row.len() - row.trim_start().len();
        let written = &rows[1..rows.len() - 1];
        for row in written {
            assert_eq!(left(row), left(&written[0]), "{rows:?}");
            assert!(Span::raw(row.as_str()).width() <= 56, "{row:?}");
        }
        assert!(left(&written[0]) >= 1);
    }

    #[test]
    fn chat_uses_the_agent_of_the_tab() {
        let mut app = App::new(Vim, 132, 36);
        app.tabs[0].agent = "Reviewer".to_string();
        app.tabs[0].welcome = false;
        app.tabs[0].lines = sample_chat();
        let s = screen(&app);
        assert_eq!(find(&s, "Reviewer"), Some((1, 48)));
        assert_eq!(find(&s, "Engineer"), None);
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
        let mut app = with_right_pane(App::new(Vim, 132, 36));
        app.tabs[0].welcome = false;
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
        let mut app = App::new(Vim, crate::layout::HEADER_FULL_W, 21);
        app.tabs[0].session = Some("s1".to_string());
        app.tabs[0].name = "a very long session name that overflows ".repeat(3);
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
        app.tabs[0].prompts = vec![crate::sample::approval("Engineer")];
        let s = screen(&app);
        for text in [
            "Allow Engineer",
            "gents-cli`?",
            "A shell/mod.rs",
            "Message Engineer",
        ] {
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
        assert_eq!(find(&s, "line 19"), Some((10, 4)));
        assert_eq!(find(&s, "line 12"), Some((3, 4)));
        assert_eq!(find(&s, "line 11"), None);

        app.tabs[0].scroll = 2;
        let s = screen(&app);
        assert_eq!(find(&s, "line 17"), Some((10, 4)));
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
                request: None,
            })
            .collect();
        tab
    }

    fn bold() -> Look {
        Look::styled(Modifier::BOLD)
    }

    fn code() -> Look {
        Look {
            modifier: Modifier::empty(),
            code: true,
            tone: None,
        }
    }

    fn head() -> Look {
        Look {
            modifier: Modifier::BOLD | Modifier::UNDERLINED,
            code: false,
            tone: Some(Tone::Heading),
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
    fn a_tab_in_a_reply_takes_four_columns_before_styling_and_wrapping() {
        let tab = tab_with(&[("field\t`état` ok", Tone::Reply)]);
        assert_eq!(rows_at(&tab, 80), ["field    état ok"]);
        assert_eq!(tab.marked_rows(80).1, [vec![(9..13, code())]]);
        let long = format!("key:\t{}→ next", "x".repeat(75));
        let tab = tab_with(&[(long.as_str(), Tone::Reply)]);
        let second = format!("{}→", "x".repeat(75));
        assert_eq!(rows_at(&tab, 80), ["key:", second.as_str(), "next"]);
        assert_eq!(tab.marked_rows(80).1, [Vec::new(), Vec::new(), Vec::new()]);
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
            (rows[1].trim_start(), rows[3].as_str()),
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
            request: None,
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
        assert_eq!(rows.len(), 4, "a padding row above and below");
        let left = |row: &String| row.len() - row.trim_start().len();
        assert_eq!(left(&rows[1]), left(&rows[2]), "{rows:?}");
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
        assert!(find(&s, "What should we work on?").is_some());
        assert!(find(&s, "New session  with default").is_some());

        app.push_layer(crate::app::layers::LayerKind::Picker);
        let s = screen(&app);
        assert!(find(&s, "default agent").is_some());
        assert!(find(&s, "reviewer agent").is_some());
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
    fn the_slash_list_never_covers_the_header() {
        for (w, h) in [(40, 16), (80, 19), (80, crate::layout::SHORT_H)] {
            let mut app = App::new(Regular, w, h);
            type_text(&mut app, "/");
            assert!(screen(&app)[1].contains("New session"), "{w}x{h}");
        }
    }

    fn tool(verb: &str, subject: &str, state: ToolState) -> ChatLine {
        Tool {
            verb: verb.to_string(),
            subject: subject.to_string(),
            state,
            since: None,
            reason: None,
        }
        .line(None)
    }

    /// A 132 x 36 screen whose session runs a turn, the sessions list docked and the right pane
    /// closed, showing `lines`.
    fn turn_of(set: KeySet, lines: Vec<ChatLine>) -> App {
        let (mut app, _intents) = crate::testing::connected(set, 132, 36);
        app.tabs[0].session = Some("s1".to_string());
        app.apply(Update::Turn {
            session: "s1".to_string(),
            turn: "t1".to_string(),
        });
        app.tabs[0].welcome = false;
        app.tabs[0].lines = lines;
        app
    }

    /// The conversation's right edge and its pane's.
    fn right_edges(app: &App) -> (u16, u16) {
        let Screen::Shell(panes) = layout(app.size.0, app.size.1, app.wanted()) else {
            panic!("the screen fits");
        };
        (panes.agent.right() - PAD_X, panes.agent.right())
    }

    fn spinning(cell: &ratatui::buffer::Cell) -> bool {
        cell.symbol().chars().all(|c| spinner::SPIN.contains(&c))
    }

    #[test]
    fn your_message_is_a_right_aligned_field_block() {
        let mut app = App::new(Regular, 132, 36);
        app.tabs[0].welcome = false;
        app.tabs[0].lines = sample_chat();
        let (s, buf) = (screen(&app), buffer(&app));
        let text = "Group the sign-in commands under one parent.";
        let (row, column) = find(&s, text).expect("your message");
        let (text_edge, pane_edge) = right_edges(&app);
        assert_eq!(column + text.len() as u16, text_edge);
        for y in row - 1..=row + 1 {
            for x in column - 2..pane_edge {
                assert_eq!(buf[(x, y)].bg, theme::FIELD, "{x},{y}");
            }
            assert_ne!(buf[(column - 3, y)].bg, theme::FIELD, "row {y}");
        }
        assert_eq!(buf[(column, row)].fg, theme::DEFAULT);
        assert!(s.iter().all(|row| !row.contains(['▄', '▀'])), "{s:#?}");
    }

    #[test]
    fn a_running_tool_spins_and_shows_elapsed_after_3s() {
        for (set, stop) in [(Regular, "esc stop"), (Emacs, "ctrl-g stop")] {
            let t = Instant::now();
            let running = Tool {
                since: Some(t),
                ..*tool("run", "cargo test", ToolState::Running).tool.unwrap()
            };
            let mut app = turn_of(set, vec![running.line(None)]);
            app.tick(t + Duration::from_secs(2));
            let s = screen(&app);
            let (row, column) = find(&s, "run   cargo test").expect("the row");
            let mark = &buffer(&app)[(column - 2, row)];
            assert!(spinning(mark), "{:?}", mark.symbol());
            assert_eq!(mark.fg, theme::BRAND);
            assert!(!s[usize::from(row)].contains("2s"), "{set:?}");

            app.tick(t + Duration::from_secs(12));
            let shown = &screen(&app)[usize::from(row)];
            assert!(
                shown.contains("12s") && shown.contains(stop),
                "{set:?}: {shown:?}"
            );
            let (text_edge, _) = right_edges(&app);
            assert!(shown.trim_end().chars().count() == usize::from(text_edge));
        }
    }

    #[test]
    fn a_running_opener_keeps_its_mark_right_of_its_time() {
        let t = Instant::now();
        let running = Tool {
            since: Some(t),
            ..*tool("run", "cargo test", ToolState::Running).tool.unwrap()
        };
        let output = ChatLine {
            under: Some("r1".to_string()),
            ..line("ok", Tone::Label)
        };
        let mut app = turn_of(Regular, vec![running.line(Some("r1".to_string())), output]);
        app.tick(t + Duration::from_secs(12));
        let s = screen(&app);
        let (row, _) = find(&s, "run   cargo test").expect("the row");
        let shown = s[usize::from(row)].trim_end();
        let opener = "12s  esc stop  ▸\u{a0}1\u{a0}line";
        assert!(shown.ends_with(opener), "{shown:?}");
        assert_eq!(shown.chars().count(), usize::from(right_edges(&app).0));
        let between = &shown[shown.find("cargo test").unwrap()..shown.find("12s").unwrap()];
        assert!(!between.contains('…'), "{shown:?}");
    }

    #[test]
    fn narrow_agent_rows_keep_their_names_whole() {
        let mut app = with_sample_session(App::new(Regular, 40, 16));
        app.tabs[0].prompts.clear();
        let s = screen(&app);
        for row in app.tabs[0].strip() {
            let StripRow::Running(running) = row else {
                continue;
            };
            let name = format!("{:<11} ", running.name);
            assert!(find(&s, &name).is_some(), "{name:?}: {s:#?}");
        }
    }

    #[test]
    fn finished_reads_fold_into_one_row() {
        let blank = || line("", Tone::Plain);
        let read = |path| tool("read", path, ToolState::Done);
        let app = turn_of(Regular, vec![read("a.rs"), blank(), read("b.rs"), blank()]);
        let s = screen(&app);
        let (row, column) = find(&s, "✓ read  2 files").expect("one row");
        assert_eq!(find(&s, "a.rs"), None);
        let buf = buffer(&app);
        assert_eq!(buf[(column, row)].fg, theme::SUBTLE);
        assert_eq!(buf[(column + 2, row)].fg, theme::SECONDARY);
        assert_eq!(buf[(column + 8, row)].fg, theme::SUBTLE);
    }

    #[test]
    fn a_failed_tool_shows_its_reason_in_red() {
        let failed = Tool {
            reason: Some("exit 101".to_string()),
            ..*tool("run", "cargo test", ToolState::Failed).tool.unwrap()
        };
        let app = turn_of(Regular, vec![failed.line(None)]);
        let (s, buf) = (screen(&app), buffer(&app));
        let (row, column) = find(&s, "✗ run").expect("the row");
        assert_eq!(buf[(column, row)].fg, theme::DEL);
        let (reason_row, reason) = find(&s, "exit 101").expect("its reason");
        assert_eq!((reason_row, buf[(reason, row)].fg), (row, theme::DEL));
        assert_eq!(reason + 8, right_edges(&app).0, "right-aligned");
    }

    #[test]
    fn thinking_is_brand_with_elapsed_and_the_newest_reasoning() {
        let t = Instant::now();
        let mut app = turn_of(
            Regular,
            vec![
                line("Fix the parser.", Tone::You),
                line("", Tone::Plain),
                line("weighing it\nreading the parser", Tone::Label),
                line("", Tone::Plain),
            ],
        );
        app.tabs[0].following = true;
        app.tabs[0].since = Some(t);
        app.tick(t + Duration::from_secs(5));
        let (s, buf) = (screen(&app), buffer(&app));
        assert_eq!(find(&s, "working"), None);
        let (row, column) = find(&s, "Thinking  5s").expect("the Thinking row");
        assert!(spinning(&buf[(column - 2, row)]));
        assert_eq!(buf[(column - 2, row)].fg, theme::BRAND);
        assert_eq!(buf[(column, row)].fg, theme::BRAND);
        assert_eq!(buf[(column + 10, row)].fg, theme::SUBTLE);
        let under = &s[usize::from(row + 1)];
        let at = column - 2 + 2;
        assert_eq!(
            find(std::slice::from_ref(under), "reading the parser"),
            Some((0, at))
        );
        assert_eq!(buf[(at, row + 1)].fg, theme::SUBTLE);
    }

    #[test]
    fn a_host_notice_is_not_the_thinking_reasoning() {
        let item = |text: &str, id: &str| ChatLine {
            item: Some(id.to_string()),
            ..line(text, Tone::Label)
        };
        let mut app = turn_of(
            Regular,
            vec![
                line("Fix the parser.", Tone::You),
                item("reading the parser", "m1/reasoning"),
                item("  ✗ failed cargo test", "m2"),
                item("✓ compacted the conversation", "key"),
            ],
        );
        app.tabs[0].following = true;
        let s = screen(&app);
        assert!(find(&s, "Thinking").is_some());
        let under = &s[usize::from(find(&s, "Thinking").unwrap().0) + 1];
        assert!(under.contains("reading the parser"), "{under}");
    }

    #[test]
    fn agent_rows_show_each_state() {
        let row = |name: &str, status: &str, state| Running {
            name: name.to_string(),
            job: format!("{name} task"),
            status: status.to_string(),
            state,
            opens: Opens::Agent(format!("child:{name}")),
        };
        let sets = [
            (Regular, Mode::Normal, "ctrl-p"),
            (Vim, Mode::Normal, ":"),
            (Vim, Mode::Input, "ctrl-p"),
            (Emacs, Mode::Input, "alt-x"),
        ];
        for (set, mode, jump) in sets {
            let mut app = turn_of(set, Vec::new());
            app.mode = mode;
            app.tabs[0].running = vec![
                row("Reviewer", "reading crates", RunState::Working),
                row("Scout", "waiting for you", RunState::Waiting),
                row("Researcher", "signed out of Claude", RunState::SignedOut),
                row("Fixer", "stopped: rate limited", RunState::Failed),
                row("Triage", "done 6m", RunState::Done),
            ];
            let (s, buf) = (screen(&app), buffer(&app));
            let sign_in = format!("{jump} sign in");
            let mut ends = Vec::new();
            for (name, status, mark, colour) in [
                ("Reviewer", "reading crates", None, theme::SUBTLE),
                ("Scout", "waiting for you", Some("…"), theme::WARN),
                ("Researcher", "signed out of Claude", Some("!"), theme::WARN),
                ("Fixer", "stopped: rate limited", Some("✗"), theme::DEL),
            ] {
                let head = format!("{name:<11} {name} task");
                let (y, x) = find(&s, &head).unwrap_or_else(|| panic!("{head}: {s:#?}"));
                let mark_cell = &buf[(x - 2, y)];
                match mark {
                    Some(mark) => assert_eq!(mark_cell.symbol(), mark, "{name}"),
                    None => assert!(spinning(mark_cell), "{name}"),
                }
                let mark_colour = if mark.is_none() { theme::FAINT } else { colour };
                assert_eq!(mark_cell.fg, mark_colour, "{name}");
                assert_eq!(buf[(x, y)].fg, theme::DEFAULT, "{name}");
                assert_eq!(buf[(x + 12, y)].fg, theme::SECONDARY, "{name}");
                let line = &s[usize::from(y)];
                let at = find(std::slice::from_ref(line), status).expect(status).1;
                assert_eq!(buf[(at, y)].fg, colour, "{name}");
                let end = match name {
                    "Researcher" => {
                        let hint = find(std::slice::from_ref(line), &sign_in)
                            .expect("the sign-in key")
                            .1;
                        assert_eq!(buf[(hint, y)].fg, theme::DEFAULT, "{set:?}");
                        hint + sign_in.chars().count() as u16
                    }
                    _ => at + status.chars().count() as u16,
                };
                ends.push(end);
            }
            assert!(
                ends.windows(2).all(|two| two[0] == two[1]),
                "{set:?} {ends:?}"
            );
            let (y, x) = find(&s, "✓ 1 finished").expect("the finished row");
            for x in (x..).take("✓ 1 finished".chars().count()) {
                assert_eq!(buf[(x, y)].fg, theme::SUBTLE, "{set:?} {x}");
            }
        }
    }

    #[test]
    fn without_motion_spinners_are_ellipses() {
        let mut app = turn_of(Regular, vec![tool("run", "cargo test", ToolState::Running)]);
        app.tabs[0].running = crate::sample::running();
        app.motion = false;
        let (s, buf) = (screen(&app), buffer(&app));
        let (row, column) = find(&s, "run   cargo test").expect("the tool row");
        assert_eq!(buf[(column - 2, row)].symbol(), "…");
        let (row, column) = find(&s, "Reviewer    auth grouping").expect("a working agent row");
        assert_eq!(buf[(column - 2, row)].symbol(), "…");
    }

    #[test]
    fn the_current_match_uses_the_marker() {
        let mut app = App::new(Vim, 132, 36);
        app.tabs[0].lines = vec![line("probe one, probe two", Tone::Plain)];
        press(&mut app, "esc /");
        type_text(&mut app, "probe");
        let (s, buf) = (screen(&app), buffer(&app));
        let (row, column) = find(&s, "probe one").expect("the row");
        let marked = |x| {
            let cell = &buf[(x, row)];
            (cell.bg, cell.fg) == (theme::MARKER, theme::MARKER_INK)
        };
        let underlined = |x| buf[(x, row)].modifier.contains(Modifier::UNDERLINED);
        let (current, other) = match marked(column) {
            true => (column, column + 11),
            false => (column + 11, column),
        };
        assert!(marked(current) && !underlined(current));
        assert!(!marked(other) && underlined(other));
        assert_ne!(buf[(other, row)].bg, theme::MARKER);
        let (line, at) = find(&s, "search: probe").expect("the search line");
        assert_eq!(buf[(at, line)].fg, theme::SUBTLE);
        assert_eq!(buf[(at + 8, line)].fg, theme::DEFAULT);
    }

    #[test]
    fn a_reply_shows_headings_bullets_and_code_blocks() {
        let reply = "## Plan\n- one\n- two\n\n```rust\nlet x = 1;\n```\nDone.";
        let app = turn_of(Regular, vec![line(reply, Tone::Reply)]);
        let (s, buf) = (screen(&app), buffer(&app));
        let (row, column) = find(&s, "Plan").expect("the heading");
        assert_eq!(buf[(column, row)].fg, theme::HEADING);
        assert!(buf[(column, row)].modifier.contains(Modifier::BOLD));
        assert!(find(&s, "· one").is_some() && find(&s, "· two").is_some());
        let (code, x) = find(&s, "let x = 1;").expect("the code");
        let (text_edge, pane_edge) = right_edges(&app);
        for y in code - 1..=code + 1 {
            for at in x - 2..pane_edge {
                assert_eq!(buf[(at, y)].bg, theme::CODE, "{at},{y}");
            }
        }
        assert_eq!(buf[(x, code)].fg, theme::DEFAULT);
        let (label, at) = find(&s, "rust").expect("the language");
        assert_eq!((label, at + 4), (code - 1, text_edge));
        assert_eq!(buf[(at, label)].fg, theme::SUBTLE);
        assert_eq!(find(&s, "Done.").map(|at| at.0), Some(code + 2));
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

    /// `message` as your line, a blank and `replies` numbered reply lines in a `width` by
    /// `height` app, following.
    fn pinning(width: u16, height: u16, message: &str, replies: usize) -> App {
        let replies: Vec<String> = (0..replies).map(|n| format!("reply {n}")).collect();
        let mut lines = vec![(message, Tone::You), ("", Tone::Plain)];
        lines.extend(replies.iter().map(|reply| (reply.as_str(), Tone::Reply)));
        chat_sized(width, height, &lines)
    }

    /// The text of the conversation's first row on screen.
    fn first_row(app: &App) -> String {
        let rows = unpinned_rows(app);
        let row = &screen(app)[usize::from(rows.y)];
        let cells = row.chars().skip(usize::from(rows.x));
        cells.take(usize::from(rows.width)).collect()
    }

    #[test]
    fn the_pin_shows_your_message_on_the_first_conversation_row() {
        let app = pinning(40, 16, "Group the sign-in commands under one parent.", 20);
        let rows = unpinned_rows(&app);
        let (s, buf) = (screen(&app), buffer(&app));
        let (y, x) = find(&s, "Group the sign-in").expect("the pin");
        assert_eq!(y, rows.y, "{s:#?}");
        assert_eq!(buf[(rows.right() - 1, y)].symbol(), "…");
        for column in x - 2..rows.right() + PAD_X {
            assert_eq!(buf[(column, y)].bg, theme::FIELD, "column {column}");
        }
        assert!(s[usize::from(y) + 1].contains("reply"), "{s:#?}");
    }

    #[test]
    fn the_pin_shows_the_whole_message_when_it_fits() {
        let app = pinning(132, 36, "Sort the new\nissues by area.", 40);
        let shown = first_row(&app);
        assert!(shown.contains("Sort the new issues by area."), "{shown}");
        assert!(!shown.contains('…'), "{shown}");
    }

    #[test]
    fn a_long_word_is_cut_inside_the_pin() {
        let word = "crates/gents-shell/src/app/transcript.rs/and/more/of/it";
        let app = pinning(40, 16, word, 20);
        let (rows, shown, buf) = (unpinned_rows(&app), first_row(&app), buffer(&app));
        assert!(shown.ends_with('…'), "{shown}");
        let text = rows.x + shown.chars().take_while(|c| *c == ' ').count() as u16;
        let tinted: Vec<u16> = (rows.x - PAD_X..rows.right() + PAD_X)
            .filter(|&x| buf[(x, rows.y)].bg == theme::FIELD)
            .collect();
        assert_eq!(tinted.first(), Some(&(text - 2)), "{tinted:?}");
        assert!(tinted.windows(2).all(|w| w[1] == w[0] + 1), "{tinted:?}");
    }

    #[test]
    fn the_pin_leaves_out_the_not_sent_row() {
        let app = pinning(45, 21, "Ship it.\nnot sent   /retry   /discard", 30);
        let shown = first_row(&app);
        assert!(shown.contains("Ship it."), "{shown}");
        assert!(!shown.contains("not sent"), "{shown}");
    }

    #[test]
    fn no_pin_while_your_message_starts_on_screen() {
        let replies: Vec<String> = (0..23).map(|n| format!("reply {n}")).collect();
        let mut lines: Vec<(&str, Tone)> = replies[..20]
            .iter()
            .map(|reply| (reply.as_str(), Tone::Reply))
            .collect();
        lines.extend([
            ("", Tone::Plain),
            ("Ship it.", Tone::You),
            ("", Tone::Plain),
        ]);
        lines.extend(
            replies[20..]
                .iter()
                .map(|reply| (reply.as_str(), Tone::Reply)),
        );
        let s = screen(&chat_of(&lines));
        let shown: usize = s.iter().map(|row| row.matches("Ship it.").count()).sum();
        assert_eq!(shown, 1, "{s:#?}");
    }

    #[test]
    fn no_pin_when_a_panel_leaves_too_few_rows() {
        let mut app = pinning(40, 16, "Group the sign-in commands under one parent.", 20);
        app.tabs[0].prompts.push(asking("q1"));
        let s = screen(&app);
        assert!(find(&s, "q1 title").is_some(), "{s:#?}");
        assert!(find(&s, "Group the sign-in").is_none(), "{s:#?}");
    }
}
