use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Rect};

use super::{agent, draw_row, draw_rows, pane_box, theme};
use crate::app::changes::rail_rows;
use crate::app::transcript::Tab;
use crate::app::{App, Pane};
use crate::layout::sidebar_rows_area;
use crate::sample::{note, Scope, SidebarRow, Tone, View};

const SCOPES: [(Scope, &str); 2] = [(Scope::Session, "session"), (Scope::Tree, "working tree")];

/// Each chip's left column, two in from the pane's edge, a gap apart when the row has room.
fn chip_lefts(area: Rect) -> Vec<(u16, &'static str)> {
    let inner = area.inner(Margin::new(1, 1));
    let width: u16 = SCOPES.iter().map(|(_, name)| name.len() as u16 + 2).sum();
    let gap = u16::from(inner.width > width + 2);
    let mut left = area.x + 2;
    SCOPES
        .iter()
        .map(|&(_, name)| {
            let at = left;
            left += name.len() as u16 + 2 + gap;
            (at, name)
        })
        .collect()
}

fn draw_chips(buf: &mut Buffer, area: Rect, y: u16, shown: Scope) {
    let right = area.inner(Margin::new(1, 1)).right();
    for (&(scope, _), (x, name)) in SCOPES.iter().zip(chip_lefts(area)) {
        let style = if scope == shown {
            theme::SELECTED
        } else {
            theme::TAB_OFF
        };
        let room = right.saturating_sub(x) as usize;
        buf.set_stringn(x, y, format!(" {name} "), room, style);
    }
}

pub fn draw(app: &App, area: Rect, focused: bool, buf: &mut Buffer) {
    let title = match app.view {
        View::Diff => "Diff".to_string(),
        View::Workflows => "Workflows".to_string(),
        View::Agents => "Background agents".to_string(),
        View::Subagent => {
            let name = app
                .subagent
                .as_ref()
                .map_or("", |shown| shown.agent.as_str());
            format!("Subagent: {name}")
        }
        View::Mailbox => "Mailbox".to_string(),
    };
    pane_box(buf, area, &title, focused);
    if app.view == View::Diff {
        let inner = area.inner(Margin::new(1, 1));
        draw_chips(buf, area, inner.y, app.scope);
        let rule = "─".repeat(inner.width as usize);
        buf.set_string(inner.x, inner.y + 1, rule, theme::edge(false));
    }

    let rows = sidebar_rows_area(area, app.view);
    if let (View::Subagent, Some(shown)) = (app.view, &app.subagent) {
        draw_subagent(app, shown, app.visible_rows(Pane::Sidebar, rows), buf);
    } else if app.view == View::Mailbox {
        draw_item(app, app.visible_rows(Pane::Sidebar, rows), buf);
    } else if let Some(file) = app.diff {
        draw_diff(app, app.visible_rows(Pane::Sidebar, rows), file, buf);
    } else {
        let shown = app.view_rows(app.view);
        draw_rows(buf, rows, &shown, selected(app, &shown));
    }
}

/// The view's selected row among its `rows`, when that row can be selected.
pub fn selected(app: &App, rows: &[SidebarRow]) -> Option<usize> {
    let selected = Some(app.view_sel[app.view as usize]);
    selected.filter(|&index| rows.get(index).is_some_and(SidebarRow::selectable))
}

/// The scope whose chip on the Diff view's scope line covers column `x`, where `draw_chips`
/// draws it.
pub fn scope_at(area: Rect, x: u16) -> Option<Scope> {
    let lefts = chip_lefts(area);
    let hit = lefts.iter().position(|&(left, name)| {
        let right = left + name.len() as u16 + 2;
        (left..right).contains(&x)
    });
    hit.map(|index| SCOPES[index].0)
}

pub fn first_diff_row(scroll: usize, total: usize, height: u16) -> usize {
    scroll.min(total.saturating_sub(usize::from(height)))
}

fn draw_diff(app: &App, area: Rect, file: usize, buf: &mut Buffer) {
    let rows = app.diff_rows(file);
    let first = first_diff_row(app.diff_scroll, rows.len(), area.height);
    for ((text, tone), y) in rows[first..].iter().zip(area.top()..area.bottom()) {
        let style = theme::tone(*tone);
        buf.set_stringn(area.x, y, text, usize::from(area.width), style);
    }
}

/// The shown item's rows from its scroll, as a diff draws from its own.
fn draw_item(app: &App, area: Rect, buf: &mut Buffer) {
    let Some(entry) = app.shown_entry() else {
        draw_rows(buf, area, &[note(" nothing waiting", Tone::Label)], None);
        return;
    };
    let rows = app.item_rows(entry, area.width);
    let first = first_diff_row(app.item_scroll, rows.len(), area.height);
    for ((text, tone), y) in rows[first..].iter().zip(area.top()..area.bottom()) {
        draw_row(buf, area, y, text, *tone, false);
    }
}

/// Its first prompt at the top, then its conversation, drawn as the tab draws one.
fn draw_subagent(app: &App, shown: &Tab, area: Rect, buf: &mut Buffer) {
    let (prompt, below) = app.subagent_rows(area);
    for ((text, tone), y) in prompt.iter().zip(area.top()..below.top()) {
        draw_row(buf, area, y, text, *tone, false);
    }
    let (rows, marks) = shown.marked_rows(below.width);
    agent::chat(&rows, &marks, shown.scroll, below, buf);
}

pub fn draw_rail(app: &App, area: Rect, buf: &mut Buffer) {
    pane_box(buf, area, "", false);
    let rows = rail_rows(&app.tabs[app.active].files());
    let area = area.inner(Margin::new(1, 1));
    for (row, y) in rows.iter().zip(area.top()..area.bottom()) {
        draw_row(buf, area, y, &row.text, row.tone, false);
    }
}
