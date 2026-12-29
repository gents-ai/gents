pub mod agent;
pub mod fields;
pub mod form;
pub mod layers;
pub mod list;
pub mod logo;
pub mod panel;
#[cfg(test)]
mod rules;
pub mod sessions;
pub mod setup;
pub mod sidebar;
pub mod spinner;
pub mod status;
pub mod theme;

use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Paragraph, Widget, Wrap};
use ratatui::Frame;

use crate::app::layers::LayerKind;
use crate::app::search::{matches, Match, Search};
use crate::app::{App, Pane};
use crate::keys::{in_key_set, KeyCtx};
use crate::layout::{inside, layout, titled_area, Right, Screen, MIN_H, MIN_W, PAD_X};
use crate::sample::{SidebarRow, Tone};

pub(crate) const FOCUS_BAR: &str = "▎";
const SEARCH_PREFIX: &str = "search: ";
const NO_MATCH: &str = " (no match)";

pub fn draw(app: &App, frame: &mut Frame) {
    let _ = draw_frame(app, frame);
}

/// Draws `app` into `frame`, resolving its theme, and returns the exact
/// approval prompt identities whose choice rows were rendered on screen.
pub fn draw_frame(app: &App, frame: &mut Frame) -> Vec<String> {
    let drawn = paint_frame(app, frame);
    theme::resolve(frame.buffer_mut(), app.theme);
    drawn
}

pub fn paint(app: &App, frame: &mut Frame) {
    let _ = paint_frame(app, frame);
}

/// Paints `app` into `frame` and returns every approval prompt identity whose
/// choice rows were actually rendered into the buffer.
pub fn paint_frame(app: &App, frame: &mut Frame) -> Vec<String> {
    let area = frame.area();
    let buf = frame.buffer_mut();
    buf.set_style(area, Style::new().fg(theme::DEFAULT).bg(theme::BG));
    let Screen::Shell(panes) = layout(area.width, area.height, app.wanted()) else {
        Paragraph::new(format!(
            "Window too small: need at least {MIN_W} by {MIN_H}"
        ))
        .wrap(Wrap { trim: true })
        .render(area, buf);
        return Vec::new();
    };
    let searching = app.ctx() == KeyCtx::SearchLine;
    let focused = |pane| app.focus == pane && !searching;
    if let Some(rect) = panes.sessions {
        sessions::draw(app, rect, focused(Pane::Sessions), buf);
    }
    let agent_prompt = agent::draw(app, panes.agent, focused(Pane::Agent), buf);
    let sidebar_prompt = match panes.right {
        Right::None => None,
        // Expanded, the pane's layer covers it; the edges and the status row would show it.
        Right::Sidebar(_) if app.expanded_open() => None,
        Right::Rail(rect) => {
            sidebar::draw_rail(app, rect, buf);
            None
        }
        Right::Sidebar(rect) => sidebar::draw(app, rect, focused(Pane::Sidebar), buf),
    };
    if let Some(search) = &app.search {
        draw_search(app, search, searching, buf);
    }
    let layer_prompt = layers::draw(app, panes.above_status(area.width), buf);
    status::draw(app, panes.status, buf);
    match (app.ctx(), &app.search) {
        (KeyCtx::Input, _) => {
            frame.set_cursor_position(agent::cursor(app, panes.agent));
        }
        (KeyCtx::SearchLine, Some(search)) => {
            if let Some(rows) = app.pane_rows(search.pane) {
                frame.set_cursor_position(search_cursor(app, search, rows));
            }
        }
        (KeyCtx::Filter, _) => {
            if let (Some(top), Some(rect)) = (app.layers.last(), app.top_layer_rect()) {
                let at = match top.kind {
                    LayerKind::Setup => app.setup.as_ref().and_then(|s| setup::cursor(s, rect)),
                    LayerKind::Form => app.form.as_ref().and_then(|f| form::cursor(f, rect)),
                    _ => Some(layers::cursor(&top.filter, rect)),
                };
                if let Some(at) = at {
                    frame.set_cursor_position(at);
                }
            }
        }
        _ => {}
    }
    let mut drawn = Vec::new();
    if app.layers.is_empty() {
        if let Some(id) = agent_prompt {
            drawn.push(id);
        }
        if let Some(id) = sidebar_prompt {
            if !drawn.contains(&id) {
                drawn.push(id);
            }
        }
    } else if let Some(id) = layer_prompt {
        drawn.push(id);
    }
    drawn
}

/// Renders `app` into a scratch frame at `app.size` and returns the approval
/// prompt identities whose choice rows were drawn.
pub(crate) fn rendered_prompts(app: &App) -> Vec<String> {
    let backend = ratatui::backend::TestBackend::new(app.size.0, app.size.1);
    let mut terminal = ratatui::Terminal::new(backend).expect("in-memory TestBackend");
    let mut drawn = Vec::new();
    let _ = terminal.draw(|frame| drawn = paint_frame(app, frame));
    drawn
}

fn search_miss(app: &App, search: &Search) -> &'static str {
    let lines = app.search_lines(search.pane);
    if !search.query.is_empty() && matches(&lines, search.query.text()).is_empty() {
        NO_MATCH
    } else {
        ""
    }
}

/// The search line under `rows`, barred where `pane` bars its focus: the conversation at its
/// blocks' edge, a list in its rows' leading cell. Also the column its text starts on.
fn search_line(pane: Pane, rows: Rect) -> (Rect, u16) {
    let line = Rect {
        y: rows.bottom() - 1,
        height: 1,
        ..rows
    };
    match pane {
        Pane::Agent | Pane::Panel => (line.outer(Margin::new(PAD_X, 0)), rows.x),
        Pane::Sessions | Pane::Sidebar => (line, rows.x + 1),
    }
}

fn search_room(rows: Rect, x: u16, miss: &str) -> u16 {
    rows.right()
        .saturating_sub(x)
        .saturating_sub((SEARCH_PREFIX.len() + miss.len()) as u16)
}

fn search_cursor(app: &App, search: &Search, rows: Rect) -> Position {
    let (line, x) = search_line(search.pane, rows);
    let room = search_room(rows, x, search_miss(app, search));
    let (_, column) = search.query.view(room);
    Position::new(x + SEARCH_PREFIX.len() as u16 + column, line.y)
}

/// Over rows already drawn: the matches in view, then the line in the last row, with the focus
/// bar while it `has_keys`.
fn draw_search(app: &App, search: &Search, has_keys: bool, buf: &mut Buffer) {
    let Some(rows) = app.pane_rows(search.pane) else {
        return;
    };
    // `rows` follows `app.size`; the buffer can already follow a resize whose event is queued.
    if rows.bottom() > buf.area.bottom() {
        return;
    }
    let lines = app.search_lines(search.pane);
    let found = matches(&lines, search.query.text());
    // A closed run shows its first line clipped: a match the clip hides has no cells to light.
    let visible = app.visible_rows(search.pane, rows);
    let shown: Option<Vec<String>> = match search.pane {
        Pane::Agent => Some(
            app.conversation_rows(rows.width)
                .into_iter()
                .map(|(row, _)| row)
                .collect(),
        ),
        Pane::Sessions => Some(
            list::clipped(&lines, visible.width)
                .into_iter()
                .map(|line| line.text)
                .collect(),
        ),
        _ => None,
    };
    let visible = match search.pane {
        Pane::Agent => app.pinned(visible).1,
        _ => visible,
    };
    let (drawn, top, area) = search_view(app, search.pane, &lines, rows, visible);
    let starts = list::starts(&lines, &drawn);
    // A diff scrolled sideways: its columns and rows, to move each match with its row.
    let sideways = match (search.pane, app.diff) {
        (Pane::Sidebar, Some(file)) if app.diff_x > 0 => {
            let rows = app.diff_rows(file);
            let x = app.diff_x.min(sidebar::diff_reach(&rows, area.width).1);
            Some((x, rows))
        }
        _ => None,
    };
    for (index, found) in found.iter().enumerate() {
        let to_end = |row: &String| row.chars().take(found.end).collect::<String>();
        let hidden = shown
            .as_ref()
            .is_some_and(|shown| to_end(&shown[found.row]) != to_end(&lines[found.row]));
        if hidden {
            continue;
        }
        let style = match index == search.current {
            true => Style::new().fg(theme::MARKER_INK).bg(theme::MARKER),
            false => Style::new().add_modifier(Modifier::UNDERLINED),
        };
        for (at, y) in (top..drawn.len()).zip(area.top()..area.bottom()) {
            let Some(cells) = line_cells(&drawn[at], starts[at], found, area.x, y) else {
                continue;
            };
            let cells = match &sideways {
                Some((x, rows)) if sidebar::scrolls(rows[drawn[at].row].1) => {
                    sidebar::scrolled_cells(cells, *x, area)
                }
                _ => Some(cells),
            };
            if let Some(cells) = cells {
                buf.set_style(cells.intersection(visible), style);
            }
        }
    }

    let (line, x) = search_line(search.pane, rows);
    block(buf, line, theme::FIELD, has_keys);
    let miss = search_miss(app, search);
    let (query, _) = search.query.view(search_room(rows, x, miss));
    let mut x = x;
    for (text, tone) in [
        (SEARCH_PREFIX, Tone::Label),
        (query, Tone::Plain),
        (miss, Tone::Label),
    ] {
        let room = usize::from(rows.right().saturating_sub(x));
        x = buf.set_stringn(x, line.y, text, room, theme::tone(tone)).0;
    }
}

/// The lines `pane` draws of its search `lines`, the first in view, and the area they fill: a
/// list as `draw_rows` lays it out, any other pane a line per row.
fn search_view(
    app: &App,
    pane: Pane,
    lines: &[String],
    rows: Rect,
    visible: Rect,
) -> (Vec<list::Line>, usize, Rect) {
    let wrapped = |area: Rect, selected: Option<usize>| {
        let drawn = list::lines(lines, area.width);
        let top = list::top(&drawn, area.height, selected);
        (drawn, top, area)
    };
    let unwrapped = |top: usize| {
        let drawn = lines.iter().cloned().enumerate();
        let drawn = drawn.map(|(row, text)| list::Line { row, text }).collect();
        (drawn, top, visible)
    };
    match (pane, app.diff) {
        (Pane::Agent | Pane::Panel, _) => {
            let scroll = app.tabs[app.active].scroll;
            unwrapped(agent::first_line(lines.len(), visible.height, scroll))
        }
        (Pane::Sidebar, Some(_)) => {
            let first = sidebar::first_diff_row(app.diff_scroll, lines.len(), visible.height);
            unwrapped(first)
        }
        (Pane::Sessions, _) => {
            let drawn = list::clipped(lines, visible.width);
            let top = list::top(&drawn, visible.height, Some(app.sessions_sel));
            (drawn, top, visible)
        }
        (Pane::Sidebar, None) => wrapped(rows, sidebar::selected(app, &app.view_rows(app.view))),
    }
}

/// The cells of `found` on `line`, which takes up its row at character `start`, `indent` cells in.
fn line_cells(
    line: &list::Line,
    (start, indent): (usize, usize),
    found: &Match,
    x: u16,
    y: u16,
) -> Option<Rect> {
    let end = start + line.text.chars().count() - indent;
    let (from, to) = (found.start.max(start), found.end.min(end));
    (line.row == found.row && from < to).then(|| {
        let (start, end) = (from + indent - start, to + indent - start);
        let on_line = Match {
            start,
            end,
            ..*found
        };
        match_cells(&line.text, &on_line, x, y)
    })
}

fn match_cells(line: &str, found: &Match, x: u16, y: u16) -> Rect {
    let before: String = line.chars().take(found.start).collect();
    let text: String = line
        .chars()
        .skip(found.start)
        .take(found.end - found.start)
        .collect();
    let width = |text: &str| Span::raw(text.to_string()).width() as u16;
    Rect::new(x.saturating_add(width(&before)), y, width(&text), 1)
}

/// Fills `area`, with the focus bar down its first column when `focused`, and gives its inside.
pub(crate) fn block(buf: &mut Buffer, area: Rect, fill: Color, focused: bool) -> Rect {
    buf.set_style(area, Style::new().bg(fill));
    if focused {
        for y in area.top()..area.bottom() {
            buf.set_string(area.x, y, FOCUS_BAR, Style::new().fg(theme::BRAND));
        }
    }
    inside(area)
}

/// A `FIELD` block with `title` on its first row, giving the rows under the blank row after it.
fn titled_block(buf: &mut Buffer, rect: Rect, title: &str, focused: bool) -> Rect {
    let area = block(buf, rect, theme::FIELD, focused);
    let heading = theme::tone(Tone::Heading);
    buf.set_stringn(area.x, area.y, title, usize::from(area.width), heading);
    titled_area(rect)
}

/// How a list shows its selected row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pick {
    No,
    /// `›` and the row's leading space, in brand bold: a choice in a menu, picker or bar.
    Chosen,
    /// A tinted row: the selection of a list without focus.
    Tinted,
    /// A tinted row behind the focus bar: the selection of the focused list.
    Focused,
}

/// Rows lead with a space, so `Chosen` puts its `›` in the cell before the row, the block's
/// padding, and the row keeps its columns.
fn draw_row(buf: &mut Buffer, area: Rect, y: u16, text: &str, tone: Tone, pick: Pick) {
    let width = usize::from(area.width);
    let row = Rect {
        y,
        height: 1,
        ..area
    };
    match pick {
        Pick::No => {
            buf.set_stringn(area.x, y, text, width, theme::tone(tone));
        }
        Pick::Chosen => {
            let style = Style::new().fg(theme::BRAND).add_modifier(Modifier::BOLD);
            buf.set_stringn(area.x, y, text, width, style);
            buf.set_string(area.x.saturating_sub(1), y, "›", style);
        }
        Pick::Tinted | Pick::Focused => {
            buf.set_style(row, theme::SELECTED);
            buf.set_stringn(area.x, y, text, width, theme::SELECTED);
            if pick == Pick::Focused {
                buf.set_string(area.x, y, FOCUS_BAR, Style::new().fg(theme::BRAND));
            }
        }
    }
}

/// Each row wrapped to the width, scrolled to keep the selected row in view.
fn draw_rows(
    buf: &mut Buffer,
    area: Rect,
    rows: &[SidebarRow],
    selected: Option<usize>,
    pick: Pick,
) {
    let lines = list::lines(rows, area.width);
    let shown = list::shown(&lines, area.height, selected);
    draw_lines(buf, area, rows, shown, selected, pick);
}

/// `shown` from the top of `area`, the selected row picked: every line of it, or only its first
/// when `Chosen`.
fn draw_lines(
    buf: &mut Buffer,
    area: Rect,
    rows: &[SidebarRow],
    shown: &[list::Line],
    selected: Option<usize>,
    pick: Pick,
) {
    for (at, (line, y)) in shown.iter().zip(area.top()..area.bottom()).enumerate() {
        let first = at == 0 || shown[at - 1].row != line.row;
        let pick = match (selected == Some(line.row), pick) {
            (true, Pick::Chosen) if !first => Pick::No,
            (true, pick) => pick,
            (false, _) => Pick::No,
        };
        draw_row(buf, area, y, &line.text, rows[line.row].tone, pick);
    }
}

fn draw_footer(app: &App, area: Rect, y: u16, text: &str, buf: &mut Buffer) {
    let label = theme::tone(Tone::Label);
    let text = in_key_set(app.keymap.set(), text);
    buf.set_stringn(area.x, y, text, area.width as usize, label);
}

fn draw_no_matches(area: Rect, buf: &mut Buffer) {
    let label = theme::tone(Tone::Label);
    buf.set_stringn(area.x, area.y, " no matches", area.width as usize, label);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::transcript::{sample_chat, Tab};
    use crate::app::Mode;
    use crate::draw::theme::Theme;
    use crate::keys::KeySet::{Emacs, Regular, Vim};
    use crate::sample::{approval, note, MenuId, View};
    use crate::source::{Doc, FormRef};
    use crate::testing::{
        buffer, find, press, resolved, rows, screen, type_text, with_right_pane,
        with_sample_session,
    };
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::crossterm::event::Event;
    use ratatui::layout::Rect;
    use ratatui::style::Color;
    use ratatui::Terminal;

    #[test]
    fn a_focused_block_has_a_bar_and_padding() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 5));
        assert_eq!(
            block(&mut buf, Rect::new(0, 0, 20, 5), theme::FIELD, true),
            Rect::new(2, 1, 16, 3)
        );
        for y in 0..5 {
            assert_eq!(buf[(0, y)].symbol(), "▎");
            assert_eq!(buf[(0, y)].fg, theme::BRAND);
            assert_eq!(buf[(5, y)].bg, theme::FIELD);
        }
    }

    #[test]
    fn an_unfocused_block_has_no_bar() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 5));
        block(&mut buf, Rect::new(0, 0, 20, 5), theme::FIELD, false);
        for y in 0..5 {
            assert_eq!(buf[(0, y)].symbol(), " ");
            assert_eq!(buf[(0, y)].bg, theme::FIELD);
        }
    }

    #[test]
    fn the_sessions_list_is_26_columns_and_blocks_start_on_28() {
        let app = App::new(Regular, 132, 36);
        let Screen::Shell(panes) = layout(132, 36, app.wanted()) else {
            panic!("132x36 fits");
        };
        assert_eq!(panes.sessions.map(|r| (r.x, r.width)), Some((0, 26)));
        assert_eq!(panes.agent.x, 28);
        assert!(matches!(layout(109, 36, app.wanted()), Screen::Shell(p) if p.sessions.is_none()));
    }

    #[test]
    fn menus_mark_the_selected_row_with_a_chevron() {
        let mut app = App::new(Regular, 132, 36);
        app.push_layer(LayerKind::Menu(MenuId::General));
        let (row, column) = find(&screen(&app), "› Keys").expect("the selected row");
        let cell = &buffer(&app)[(column + 2, row)];
        assert_eq!(cell.fg, theme::BRAND);
        assert!(cell.modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn overlays_dim_text_to_the_themes_faint() {
        let mut app = with_sample_session(App::new(Regular, 132, 36));
        app.theme = Theme::Light;
        press(&mut app, "ctrl-p");
        let name = app.tabs[app.active].name.clone();
        let (row, column) = find(&screen(&app), &name).expect("the header");
        let jump = app.top_layer_rect().expect("the jump bar");
        assert!(!jump.contains(Position::new(column, row)));
        assert_eq!(buffer(&app)[(column, row)].fg, theme::FAINT);
        assert_eq!(resolved(&app)[(column, row)].fg, Color::from_u32(0xa3a3a3));
        assert_eq!(buffer(&app)[(0, 0)].bg, theme::PANEL);
    }

    #[test]
    fn panes_at_each_width() {
        let s = screen(&with_right_pane(App::new(Vim, 168, 48)));
        assert_eq!(find(&s, "TODAY"), Some((1, 3)));
        assert_eq!(find(&s, "Diff"), Some((1, 126)));
        assert_eq!(find(&s, "sample data"), Some((46, 110)));
        let s = screen(&with_right_pane(App::new(Vim, 132, 36)));
        assert_eq!(find(&s, "Diff"), Some((1, 100)));
        assert_eq!(find(&s, "session   working tree"), Some((3, 100)));
        assert_eq!(find(&s, "no changes in this session"), Some((5, 101)));
        assert_eq!(find(&s, "cli ux redesign"), Some((2, 5)));
        assert_eq!(find(&s, "INSERT"), Some((34, 28)));
        assert_eq!(find(&s, "sample data"), Some((34, 84)));
        let s = screen(&with_right_pane(with_sample_session(App::new(
            Vim, 104, 30,
        ))));
        assert_eq!(find(&s, "+8"), Some((3, 98)));
        assert_eq!(find(&s, "Workflows"), None);
        let s = screen(&with_right_pane(App::new(Vim, 70, 24)));
        assert_eq!(find(&s, "TODAY"), None);
        assert_eq!(find(&s, "Diff"), None);
        assert_eq!(find(&s, "sample data"), Some((22, 56)));
        let s = screen(&with_right_pane(App::new(Vim, 39, 24)));
        let text: Vec<&str> = s.iter().map(|row| row.trim_end()).collect();
        assert!(text
            .join(" ")
            .contains("Window too small: need at least 40 by 16"));
        assert_eq!(find(&s, "sample data"), None);
        let s = screen(&with_right_pane(App::new(Vim, 40, 24)));
        assert_eq!(find(&s, "Window too small"), None);
    }

    #[test]
    fn every_layer_draws_at_phone_sizes() {
        use std::panic::{catch_unwind, AssertUnwindSafe};
        use LayerKind::*;
        let kinds = [Jump, Picker, Keys, Sessions, Sidebar, Setup, Form];
        // Exhaustive, so a new layer kind stops compiling until it joins the list above.
        let _listed = |kind: LayerKind| match kind {
            Jump | Picker | Keys | Sessions | Sidebar | Setup | Form | Menu(_) => {}
        };
        let mut failed = Vec::new();
        for (w, h) in (MIN_W..60).flat_map(|w| [(w, MIN_H), (w, 21)]) {
            for kind in kinds.into_iter().chain(rules::MENUS.map(Menu)) {
                let drawn = catch_unwind(AssertUnwindSafe(|| {
                    let mut app = with_sample_session(App::new(Regular, w, h));
                    app.push_layer(kind);
                    screen(&app);
                }));
                if drawn.is_err() {
                    failed.push(format!("{kind:?} at {w}x{h}"));
                }
            }
        }
        assert_eq!(failed, Vec::<String>::new());
    }

    #[test]
    fn resize_redraws() {
        let mut app = App::new(Vim, 132, 36);
        let mut terminal = Terminal::new(TestBackend::new(132, 36)).unwrap();
        terminal.draw(|frame| draw(&app, frame)).unwrap();
        assert!(find(&rows(terminal.backend().buffer()), "TODAY").is_some());

        terminal.backend_mut().resize(70, 24);
        app.handle(Event::Resize(70, 24));
        terminal.draw(|frame| draw(&app, frame)).unwrap();
        let s = rows(terminal.backend().buffer());
        assert_eq!(find(&s, "TODAY"), None);
        assert_eq!(find(&s, "sample data"), Some((22, 56)));
    }

    #[test]
    fn draws_at_one_by_one() {
        screen(&App::new(Vim, 1, 1));
        screen(&App::new(Vim, 10, 3));
    }

    #[test]
    fn rows_clip_inside_the_padding() {
        // The real panes are wider than their sample rows, so the sessions list draws narrower.
        let mut buf = Buffer::empty(Rect::new(0, 0, 14, 20));
        let app = App::new(Vim, 90, 30);
        sessions::draw(&app, Rect::new(0, 0, 12, 20), false, &mut buf);
        for y in 0..20 {
            for x in 10..14 {
                assert_eq!(buf[(x, y)].symbol(), " ", "sessions row {y} column {x}");
            }
        }
        for view in [View::Diff, View::Workflows, View::Agents] {
            let mut app = with_right_pane(with_sample_session(App::new(Vim, 120, 30)));
            app.view = view;
            let buf = buffer(&app);
            for y in 0..30 {
                for x in 118..120 {
                    assert_eq!(buf[(x, y)].symbol(), " ", "{view:?} row {y} column {x}");
                }
            }
        }
    }

    #[test]
    fn long_rows_stop_at_the_width() {
        let long = [note("0123456789", Tone::Plain)];
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 2));
        draw_rows(
            &mut buf,
            Rect::new(1, 1, 4, 1),
            &long,
            Some(0),
            Pick::Tinted,
        );
        assert_eq!(rows(&buf)[1], " 0123     ");
        assert_eq!(buf[(4, 1)].bg, theme::FIELD);
        assert_ne!(buf[(5, 1)].bg, theme::FIELD);
    }

    #[test]
    fn a_focused_list_bars_its_selected_row() {
        let mut app = with_sample_session(App::new(Vim, 132, 36));
        assert_eq!(app.focus, Pane::Panel);
        let (y, _) = find(&screen(&app), "cli ux redesign").expect("the selected session");
        assert_eq!(buffer(&app)[(2, y)].symbol(), " ");
        app.focus = Pane::Sessions;
        let buf = buffer(&app);
        assert_eq!(buf[(2, y)].symbol(), FOCUS_BAR);
        assert_eq!(buf[(2, y)].fg, theme::BRAND);
        assert_eq!(buf[(2, y)].bg, theme::FIELD);
    }

    /// The panel's selected row carries the bar, or the panel does when it shows no such row.
    #[test]
    fn a_focused_panel_shows_one_focus_bar() {
        let mut app = with_right_pane(with_sample_session(App::new(Vim, 132, 36)));
        app.focus = Pane::Sidebar;
        let bars = |app: &App| {
            let buf = buffer(app);
            let cells = (0..36).flat_map(|y| (0..132).map(move |x| (x, y)));
            let bar = |&(x, y): &(u16, u16)| {
                buf[(x, y)].symbol() == FOCUS_BAR && buf[(x, y)].fg == theme::BRAND
            };
            cells.filter(bar).collect::<Vec<_>>()
        };
        let (y, _) = find(&screen(&app), "A shell/mod.rs").expect("the selected file");
        assert_eq!(bars(&app), [(100, y)]);
        app.show_file(1);
        // Down the panel, inside the window's blank first and last rows.
        assert_eq!(bars(&app), (1..35).map(|y| (98, y)).collect::<Vec<_>>());
    }

    #[test]
    fn each_view_shows_its_rows() {
        let mut app = with_right_pane(with_sample_session(App::new(Vim, 132, 36)));
        app.view = View::Workflows;
        assert!(find(&screen(&app), "2 running").is_some());
        app.view = View::Agents;
        let s = screen(&app);
        assert!(find(&s, "3 background").is_some());
        assert!(find(&s, "finished 2m ago").is_some());
    }

    #[test]
    fn a_view_with_no_selectable_row_highlights_none() {
        let mut app = with_right_pane(with_sample_session(App::new(Vim, 132, 36)));
        app.view = View::Agents;
        let (y, x) = find(&screen(&app), "3 background").expect("the count header");
        assert_ne!(buffer(&app)[(x, y)].bg, theme::FIELD);
    }

    #[test]
    fn selected_rows_fill_their_width() {
        let buf = buffer(&with_right_pane(with_sample_session(App::new(
            Vim, 132, 36,
        ))));
        for x in 2..24 {
            assert_eq!(buf[(x, 2)].bg, theme::FIELD, "sessions col {x}");
        }
        assert_eq!(buf[(5, 2)].fg, theme::HEADING);
        assert_eq!(buf[(1, 2)].bg, theme::PANEL);
        assert_eq!(buf[(2, 3)].bg, theme::PANEL);
        for x in 100..130 {
            assert_eq!(buf[(x, 7)].bg, theme::FIELD, "diff col {x}");
        }
        assert_eq!(buf[(130, 7)].bg, theme::PANEL);
    }

    #[test]
    fn the_shown_scope_is_a_heading_and_the_other_a_plain_word() {
        let buf = buffer(&with_right_pane(App::new(Vim, 132, 36)));
        let (session, tree) = (&buf[(100, 3)], &buf[(110, 3)]);
        assert_eq!((session.symbol(), tree.symbol()), ("s", "w"));
        assert_eq!(session.fg, theme::HEADING);
        assert!(session.modifier.contains(Modifier::BOLD));
        assert_eq!(tree.fg, theme::SECONDARY);
        assert_eq!((session.bg, tree.bg), (theme::PANEL, theme::PANEL));
    }

    #[test]
    fn status_row_follows_the_mode() {
        let mut app = App::new(Vim, 132, 36);
        assert_eq!(find(&screen(&app), "INSERT   esc normal"), Some((34, 28)));

        app.mode = Mode::Normal;
        assert_eq!(find(&screen(&app), "NORMAL   i type"), Some((34, 28)));

        app.notice = Some("not wired yet".to_string());
        let s = screen(&app);
        assert_eq!(find(&s, "NORMAL   not wired yet"), Some((34, 28)));
        assert_eq!(find(&s, "i type"), None);
    }

    #[test]
    fn hints_clip_before_sample_data() {
        let s = screen(&App::new(Emacs, 60, 16));
        assert_eq!(find(&s, "sample data"), Some((14, 46)));
        assert!(find(&s, "ctrl-x o next pane   alt-x jump").is_some());
        assert!(!s[14].contains("ctrl-x ?"));
        assert_eq!(s[14].chars().nth(45), Some(' '));

        let s = screen(&App::new(Vim, 60, 16));
        assert!(find(&s, "esc normal   enter send").is_some());
        assert!(!s[14].contains("ctrl-p"));
    }

    #[test]
    fn the_emacs_hint_holds_whatever_is_focused() {
        for focus in [Pane::Sessions, Pane::Agent, Pane::Sidebar] {
            let mut app = App::new(Emacs, 132, 36);
            app.focus = focus;
            let s = screen(&app);
            assert!(s[34].contains("ctrl-x o next pane"), "{focus:?}");
            assert!(!s[34].contains("enter send"), "{focus:?}");
        }
    }

    #[test]
    fn a_pending_chord_shows_in_the_status_row() {
        for (set, open, prefix, shown) in [
            (Vim, "esc", "ctrl-w", "ctrl-w ..."),
            (Vim, "esc", "g", "g ..."),
            (Emacs, "", "ctrl-x", "ctrl-x ..."),
        ] {
            let mut app = App::new(set, 132, 36);
            press(&mut app, open);
            assert_eq!(find(&screen(&app), shown), None);
            press(&mut app, prefix);
            assert_eq!(find(&screen(&app), shown).map(|(row, _)| row), Some(34));
            press(&mut app, "z");
            assert_eq!(find(&screen(&app), shown), None);
        }

        let mut app = App::new(Vim, 132, 36);
        app.push_layer(LayerKind::Menu(MenuId::Accounts));
        press(&mut app, "ctrl-w");
        assert_eq!(
            find(&screen(&app), "ctrl-w ...").map(|(row, _)| row),
            Some(34)
        );
    }

    #[test]
    fn search_never_lights_the_pin() {
        use crate::testing::{line, unpinned_rows};
        let mut app = App::new(Vim, 45, 21);
        let mut lines = vec![line("alpha", Tone::You), line("", Tone::Plain)];
        lines.extend((0..20).map(|n| match n {
            8 | 11 => line(&format!("reply {n} needle"), Tone::Reply),
            _ => line(&format!("reply {n}"), Tone::Reply),
        }));
        app.tabs[0].lines = lines;
        press(&mut app, "esc /");
        type_text(&mut app, "needle");
        press(&mut app, "enter");
        let area = unpinned_rows(&app);
        let shown = app.conversation_rows(area.width);
        let first = shown
            .iter()
            .position(|(row, _)| row.contains("reply 8 needle"));
        let first = first.expect("the needle the pin covers");
        app.tabs[0].scroll = shown.len() - usize::from(area.height) - first;
        let buf = buffer(&app);
        let lit = |x: u16, y: u16| {
            let cell = &buf[(x, y)];
            cell.bg == theme::MARKER || cell.modifier.contains(Modifier::UNDERLINED)
        };
        assert!((area.left()..area.right()).all(|x| !lit(x, area.y)));
        let (y, x) = find(&rows(&buf), "11 needle").expect("the needle below");
        assert!((x + 3..x + 9).all(|x| lit(x, y)));
    }

    #[test]
    fn the_search_line_survives_a_buffer_behind_the_app_size() {
        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "esc /");
        type_text(&mut app, "x");
        let mut terminal = Terminal::new(TestBackend::new(70, 24)).unwrap();
        terminal.draw(|frame| draw(&app, frame)).unwrap();
        assert!(find(&rows(terminal.backend().buffer()), "sample data").is_some());
    }

    #[test]
    fn the_whole_frame_is_painted() {
        for (width, height) in [(132, 36), (40, 24)] {
            let buf = buffer(&App::new(Vim, width, height));
            let unpainted = buf
                .content()
                .iter()
                .position(|cell| cell.bg == Color::Reset);
            assert_eq!(unpainted, None, "{width}x{height}");
            assert_eq!(buf[(width - 1, height - 2)].bg, theme::BG);
        }
    }

    #[test]
    fn status_mode_and_right_side_use_their_colours() {
        let buf = buffer(&App::new(Vim, 132, 36));
        assert_eq!(buf[(28, 34)].symbol(), "I");
        assert_eq!(
            (buf[(28, 34)].fg, buf[(28, 34)].bg),
            (theme::DEFAULT, theme::BG)
        );
        assert_eq!(buf[(118, 34)].symbol(), "s");
        assert_eq!(buf[(118, 34)].fg, theme::SUBTLE);
    }

    #[test]
    fn the_right_pane_shows_only_the_view_asked_for() {
        for (view, title, others) in [
            (View::Diff, "Diff", [" Workflows ", " Background agents "]),
            (
                View::Workflows,
                "Workflows",
                [" Diff ", " Background agents "],
            ),
            (View::Agents, "Background agents", [" Diff ", " Workflows "]),
        ] {
            let mut app = with_right_pane(App::new(Vim, 132, 30));
            app.set_view(view);
            let buf = buffer(&app);
            let rows = rows(&buf);
            let pane: Vec<String> = rows
                .iter()
                .map(|row| row.chars().skip(98).collect())
                .collect();
            assert!(pane[1].starts_with(&format!("  {title}")), "{}", pane[1]);
            for other in others {
                assert!(
                    pane.iter().all(|row| !row.contains(other)),
                    "{other} in {view:?}"
                );
            }
        }
    }

    #[test]
    fn draws_at_every_size_that_fits() {
        let kinds = [
            LayerKind::Jump,
            LayerKind::Picker,
            LayerKind::Menu(MenuId::Accounts),
            LayerKind::Keys,
            LayerKind::Sessions,
            LayerKind::Sidebar,
            LayerKind::Setup,
            LayerKind::Form,
        ];
        for width in [
            60, 61, 89, 90, 91, 104, 119, 120, 121, 124, 125, 132, 168, 300,
        ] {
            for height in [16, 17, 18, 19, 20, 24, 30, 36, 48, 100] {
                let mut app = App::new(Vim, width, height);
                let size = format!("{width}x{height}");
                assert!(find(&screen(&app), "sample data").is_some(), "{size}");

                app.tabs[0].lines = sample_chat();
                app.diff = Some(0);
                app.open_form(FormRef::Edit(Doc::Schedule, "nightly".to_string()));
                for focus in [Pane::Sessions, Pane::Agent, Pane::Sidebar] {
                    app.focus = focus;
                    assert!(find(&screen(&app), "sample data").is_some(), "{size}");
                }
                for kind in kinds {
                    app.push_layer(kind);
                    assert!(find(&screen(&app), "sample data").is_some(), "{size}");
                }

                let mut shown = Tab::new_session();
                shown.lines = sample_chat();
                shown.prompts = vec![approval("Engineer")];
                app.subagent = Some(shown);
                app.view = View::Subagent;
                app.tabs[0].sidebar = true;
                assert!(find(&screen(&app), "sample data").is_some(), "{size}");
            }
        }
    }
}
