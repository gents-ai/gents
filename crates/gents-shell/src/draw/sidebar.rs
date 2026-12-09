use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::{agent, block, draw_row, draw_rows, theme, Pick};
use crate::app::changes::rail_rows;
use crate::app::transcript::Tab;
use crate::app::{App, Pane};
use crate::layout::{inside, sidebar_rows_area, EDGE};
use crate::sample::{note, Scope, SidebarRow, Tone, View};

const SCOPES: [(Scope, &str); 2] = [(Scope::Session, "session"), (Scope::Tree, "working tree")];
const SCOPE_GAP: u16 = 3;

/// The Diff view's scope line, under the title and its blank row.
pub fn scope_y(area: Rect) -> u16 {
    inside(area).y + 2
}

/// Each scope's left column, from the panel's text column, a gap apart.
fn scope_lefts(area: Rect) -> Vec<(u16, &'static str)> {
    let mut left = inside(area).x;
    SCOPES
        .iter()
        .map(|&(_, name)| {
            let at = left;
            left += name.len() as u16 + SCOPE_GAP;
            (at, name)
        })
        .collect()
}

fn draw_scopes(buf: &mut Buffer, area: Rect, shown: Scope) {
    let right = inside(area).right();
    for (&(scope, _), (x, name)) in SCOPES.iter().zip(scope_lefts(area)) {
        let tone = if scope == shown {
            Tone::Heading
        } else {
            Tone::Secondary
        };
        let room = right.saturating_sub(x) as usize;
        buf.set_stringn(x, scope_y(area), name, room, theme::tone(tone));
    }
}

/// While focused, the focus bar is on its selected row, or down the panel when it shows none.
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
    let list = match (app.view, &app.subagent, app.diff) {
        (View::Subagent, Some(_), _) | (View::Mailbox, ..) | (.., Some(_)) => None,
        _ => Some(app.view_rows(app.view)),
    };
    let picked = list.as_ref().and_then(|shown| selected(app, shown));
    let inner = block(buf, area, theme::PANEL, focused && picked.is_none());
    let heading = theme::tone(Tone::Heading);
    buf.set_stringn(inner.x, inner.y, title, usize::from(inner.width), heading);
    if app.view == View::Diff {
        draw_scopes(buf, area, app.scope);
    }

    let rows = sidebar_rows_area(area, app.view);
    if let Some(shown) = list {
        let pick = if focused { Pick::Focused } else { Pick::Tinted };
        draw_rows(buf, rows, &shown, picked, pick);
    } else if let (View::Subagent, Some(shown)) = (app.view, &app.subagent) {
        draw_subagent(app, shown, app.visible_rows(Pane::Sidebar, rows), buf);
    } else if app.view == View::Mailbox {
        draw_item(app, app.visible_rows(Pane::Sidebar, rows), buf);
    } else if let Some(file) = app.diff {
        draw_diff(app, app.visible_rows(Pane::Sidebar, rows), file, buf);
    }
}

/// The view's selected row among its `rows`, when that row can be selected.
pub fn selected(app: &App, rows: &[SidebarRow]) -> Option<usize> {
    let selected = Some(app.view_sel[app.view as usize]);
    selected.filter(|&index| rows.get(index).is_some_and(SidebarRow::selectable))
}

/// The scope whose name on the Diff view's scope line covers column `x`, where `draw_scopes`
/// draws it.
pub fn scope_at(area: Rect, x: u16) -> Option<Scope> {
    let lefts = scope_lefts(area);
    let hit = lefts.iter().position(|&(left, name)| {
        let right = left + name.len() as u16;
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
        draw_rows(
            buf,
            area,
            &[note(" nothing waiting", Tone::Label)],
            None,
            Pick::No,
        );
        return;
    };
    let rows = app.item_rows(entry, area.width);
    let first = first_diff_row(app.item_scroll, rows.len(), area.height);
    for ((text, tone), y) in rows[first..].iter().zip(area.top()..area.bottom()) {
        draw_row(buf, area, y, text, *tone, Pick::No);
    }
}

/// Its first prompt at the top, then its conversation, drawn as the tab draws one.
fn draw_subagent(app: &App, shown: &Tab, area: Rect, buf: &mut Buffer) {
    let (prompt, below) = app.subagent_rows(area);
    for ((text, tone), y) in prompt.iter().zip(area.top()..below.top()) {
        draw_row(buf, area, y, text, *tone, Pick::No);
    }
    let (rows, marks, tools) = shown.marked_rows(below.width);
    agent::chat(&rows, &marks, shown.scroll, below, buf);
    let first = agent::first_line(rows.len(), below.height, shown.scroll);
    agent::running_tools(app, &tools, None, first, below, buf);
}

/// Its rows start at its first column: they lead with a space, and seven columns hold a count
/// like ` +100` only so.
pub fn draw_rail(app: &App, area: Rect, buf: &mut Buffer) {
    block(buf, area, theme::PANEL, false);
    let area = Rect {
        x: area.x,
        width: area.width - EDGE,
        ..inside(area)
    };
    let rows = rail_rows(&app.tabs[app.active].files());
    for (row, y) in rows.iter().zip(area.top()..area.bottom()) {
        draw_row(buf, area, y, &row.text, row.tone, Pick::No);
    }
}
