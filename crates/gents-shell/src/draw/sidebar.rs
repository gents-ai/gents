use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;

use super::{agent, block, draw_row, draw_rows, panel, theme, Pick, FOCUS_BAR};
use crate::app::changes::rail_rows;
use crate::app::transcript::Tab;
use crate::app::{App, Pane};
use crate::layout::{inside, sidebar_rows_area, EDGE};
use crate::sample::{Scope, SidebarRow, Tone, View};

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
pub fn draw(app: &App, area: Rect, focused: bool, buf: &mut Buffer) -> Option<String> {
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
    };
    let list = match (app.view, &app.subagent, app.diff) {
        (View::Subagent, Some(_), _) | (.., Some(_)) => None,
        _ => Some(app.view_rows(app.view)),
    };
    let picked = list.as_ref().and_then(|shown| selected(app, shown));
    let inner = block(buf, area, theme::PANEL, false);
    // Down the panel when it shows no selected row, inside its first and last rows, which are
    // the window's blank edges while it is docked.
    if focused && picked.is_none() {
        for y in area.top() + 1..area.bottom().saturating_sub(1) {
            buf.set_string(area.x, y, FOCUS_BAR, Style::new().fg(theme::BRAND));
        }
    }
    let heading = theme::tone(Tone::Heading);
    buf.set_stringn(inner.x, inner.y, title, usize::from(inner.width), heading);
    if app.view == View::Diff {
        draw_scopes(buf, area, app.scope);
    }

    let rows = sidebar_rows_area(area, app.view);
    if let Some(shown) = list {
        let pick = if focused { Pick::Focused } else { Pick::Tinted };
        draw_rows(buf, rows, &shown, picked, pick);
        None
    } else if let (View::Subagent, Some(shown)) = (app.view, &app.subagent) {
        draw_subagent(app, shown, app.visible_rows(Pane::Sidebar, rows), buf)
    } else if let Some(file) = app.diff {
        draw_diff(app, app.visible_rows(Pane::Sidebar, rows), file, buf);
        None
    } else {
        None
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
    let (_, most) = diff_reach(&rows, area.width);
    let x = app.diff_x.min(most);
    for ((text, tone), y) in rows[first..].iter().zip(area.top()..area.bottom()) {
        let mut style = theme::tone(*tone);
        let tint = match tone {
            Tone::Add => Some(theme::ADD_BG),
            Tone::Del => Some(theme::DEL_BG),
            _ => None,
        };
        if let Some(tint) = tint {
            style = style.bg(tint);
            buf.set_style(
                Rect {
                    y,
                    height: 1,
                    ..area
                },
                style,
            );
        }
        let shown = diff_view(text, *tone, x, area.width);
        buf.set_stringn(area.x, y, &shown.text, usize::from(area.width), style);
        let mark = theme::tone(Tone::Label);
        if shown.before {
            buf.set_string(area.x + DIFF_PIN as u16, y, "‹", mark);
        }
        if shown.after {
            buf.set_string(area.right() - 1, y, "›", mark);
        }
    }
}

/// Cells at the start of a diff row that stay put while it scrolls sideways: its leading space
/// and its `+` or `-`.
pub const DIFF_PIN: usize = 2;

/// How a diff row looks scrolled `x` columns sideways in `width`.
#[derive(Debug, PartialEq, Eq)]
pub struct DiffView {
    pub text: String,
    /// Text is hidden before the scrolled part: `‹` covers its first cell.
    pub before: bool,
    /// Text goes on past the last cell: `›` covers it.
    pub after: bool,
}

/// Whether a row of `tone` scrolls sideways: headings, prompts and the back row stay put.
pub fn scrolls(tone: Tone) -> bool {
    tone != Tone::Label
}

/// The columns a diff's scrolled part shows in `width`, and the furthest it scrolls: until its
/// longest row's end is in view.
pub fn diff_reach(rows: &[(String, Tone)], width: u16) -> (usize, usize) {
    let room = usize::from(width).saturating_sub(DIFF_PIN);
    let cells = |text: &str| Span::raw(text).width();
    let longest = rows.iter().filter(|(_, tone)| scrolls(*tone));
    let longest = longest
        .map(|(text, _)| cells(text).saturating_sub(DIFF_PIN))
        .max();
    (room, longest.unwrap_or(0).saturating_sub(room))
}

/// A match's `cells` on a row of `area` scrolled `x` columns: moved left with the row, cut where
/// the pin covers it, and none once it is all off the left.
pub fn scrolled_cells(cells: Rect, x: usize, area: Rect) -> Option<Rect> {
    let pin = area.x + DIFF_PIN as u16;
    if cells.x < pin {
        return Some(cells);
    }
    let x = u16::try_from(x).unwrap_or(u16::MAX);
    let (left, right) = (cells.x.saturating_sub(x), cells.right().saturating_sub(x));
    let left = left.max(pin);
    (right > left).then(|| Rect::new(left, cells.y, right - left, 1))
}

/// `text` with the cells past its pin starting `x` columns in; a wide character cut by the left
/// edge shows as a space.
pub fn diff_view(text: &str, tone: Tone, x: usize, width: u16) -> DiffView {
    let width = usize::from(width);
    let x = if scrolls(tone) { x } else { 0 };
    let mut shown = String::new();
    let (mut at, mut used) = (0, 0);
    let mut after = false;
    for c in text.chars() {
        let cells = Span::raw(c.to_string()).width();
        let start = at;
        at += cells;
        let pinned = start < DIFF_PIN;
        if !pinned && start < DIFF_PIN + x {
            if at > DIFF_PIN + x {
                shown.push_str(&" ".repeat(at - DIFF_PIN - x));
                used += at - DIFF_PIN - x;
            }
            continue;
        }
        if used + cells > width {
            after = true;
            break;
        }
        shown.push(c);
        used += cells;
    }
    let before = x > 0 && Span::raw(text).width() > DIFF_PIN;
    DiffView {
        text: shown,
        before,
        after: after && used >= width,
    }
}

/// Its first prompt's panel at the top, then its conversation, drawn as the tab draws one, but
/// for its changed files: they open nothing here, so their paths draw plain.
fn draw_subagent(app: &App, shown: &Tab, area: Rect, buf: &mut Buffer) -> Option<String> {
    let mut drawn_prompt = None;
    let (asked, below) = app.subagent_panel(area);
    if let Some(asked) = asked {
        let height = (below.top() - area.top()).saturating_sub(1);
        if panel::draw(buf, Rect { height, ..area }, &asked, false) {
            drawn_prompt = shown.prompts.first().map(|p| p.item.clone());
        }
    }
    let (rows, mut marks, tools) = shown.marked_rows(below.width);
    for ((_, tone), marks) in rows.iter().zip(&mut marks) {
        if matches!(tone, Tone::File(_)) {
            marks.clear();
        }
    }
    agent::chat(&rows, &marks, shown.scroll, below, buf);
    let first = agent::first_line(rows.len(), below.height, shown.scroll);
    agent::running_tools(app, &tools, None, first, below, buf);
    drawn_prompt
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

#[cfg(test)]
mod tests {
    use super::*;

    fn view(text: &str, x: usize, width: u16) -> (String, bool, bool) {
        let shown = diff_view(text, Tone::Add, x, width);
        (shown.text, shown.before, shown.after)
    }

    #[test]
    fn a_row_scrolls_past_its_sign_and_marks_what_is_hidden() {
        let row = " +let total = items.iter().sum();";
        assert_eq!(view(row, 0, 12), (" +let total ".into(), false, true));
        assert_eq!(view(row, 4, 12), (" +total = it".into(), true, true));
        assert_eq!(view(row, 22, 12), (" +().sum();".into(), true, false));
        let label = diff_view(" @@ -1,2 +1,3 @@", Tone::Label, 4, 12);
        assert_eq!((label.text.as_str(), label.before), (" @@ -1,2 +1,", false));
    }

    #[test]
    fn a_wide_character_cut_by_the_left_edge_shows_as_a_space() {
        assert_eq!(view(" +日本語", 1, 10), (" + 本語".into(), true, false));
    }

    #[test]
    fn a_diff_scrolls_until_its_longest_row_ends_in_view() {
        let rows = vec![
            (" +short".to_string(), Tone::Add),
            (" -a much longer removed line".to_string(), Tone::Del),
            (
                " a heading longer than every other row here".to_string(),
                Tone::Label,
            ),
        ];
        assert_eq!(diff_reach(&rows, 12), (10, 16));
        assert_eq!(diff_reach(&rows, 40), (38, 0));
    }
}
