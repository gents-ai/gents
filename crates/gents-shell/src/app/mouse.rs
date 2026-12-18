use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::text::Span;

use super::layers::LayerKind;
use super::pin::scroll_to_message;
use super::selection::{Selection, SelectionSurface};
use super::{App, Pane};
use crate::draw::agent::{first_line, message_box_area, slash_area, slash_items, slash_rows};
use crate::draw::layers::{jump_rows, list_area};
use crate::draw::list::{self, row_at};
use crate::draw::panel;
use crate::draw::sessions::mailbox_lines;
use crate::draw::sidebar::{self, first_diff_row, scope_at, scope_y};
use crate::draw::status::node_at;
use crate::keys::Action;
use crate::layout::{inside, running_area, sidebar_rows_area, Right};
use crate::sample::{MenuId, Tone, View};

impl App {
    pub(super) fn handle_mouse(&mut self, mouse: MouseEvent) {
        let at = Position::new(mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.selection = None;
                if !self.grab_side(at) {
                    self.click(at);
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if !self.drag_side(at) {
                    self.drag(at);
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if !self.release_side() {
                    self.release();
                }
            }
            MouseEventKind::ScrollLeft => {
                self.wheel_sideways(at, false);
            }
            MouseEventKind::ScrollRight => {
                self.wheel_sideways(at, true);
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                if mouse.modifiers.contains(KeyModifiers::SHIFT)
                    && self.wheel_sideways(at, mouse.kind == MouseEventKind::ScrollDown) => {}
            MouseEventKind::ScrollUp => self.wheel(at, false),
            MouseEventKind::ScrollDown => self.wheel(at, true),
            _ => {}
        }
    }

    fn click(&mut self, at: Position) {
        let Some(panes) = self.panes() else {
            return;
        };
        if panes.status.contains(at) && node_at(self, panes.status, at.x) {
            self.push_layer(LayerKind::Menu(MenuId::Nodes));
        } else if !self.layers.is_empty() {
            self.click_layer(at);
        } else if let Some(rect) = panes.sessions.filter(|rect| rect.contains(at)) {
            self.focus_pane(Pane::Sessions);
            self.click_sessions(rect, at);
        } else if panes.agent.contains(at) {
            self.click_agent(panes.agent, at);
        } else {
            match panes.right {
                Right::Sidebar(rect) if rect.contains(at) => {
                    self.focus_pane(Pane::Sidebar);
                    self.click_sidebar(rect, at);
                }
                Right::Rail(rect) if rect.contains(at) => {
                    self.showing_right_pane(|app| app.push_layer(LayerKind::Sidebar));
                }
                _ => {}
            }
        }
    }

    fn click_layer(&mut self, at: Position) {
        let (Some(rect), Some(top)) = (self.top_layer_rect(), self.layers.last()) else {
            return;
        };
        if !rect.contains(at) {
            self.layers.pop();
            return;
        }
        match top.kind {
            LayerKind::Sessions => self.click_sessions(rect, at),
            LayerKind::Sidebar => self.click_sidebar(rect, at),
            LayerKind::Picker => self.click_picker(rect, at),
            LayerKind::Menu(id) => self.click_menu(id, rect, at),
            LayerKind::Jump => self.click_jump(rect, at),
            LayerKind::Keys | LayerKind::Setup | LayerKind::Form => {}
        }
    }

    fn click_picker(&mut self, rect: Rect, at: Position) {
        let list = list_area(LayerKind::Picker, rect);
        let Some(top) = self.layers.last().filter(|_| list.contains(at)) else {
            return;
        };
        let agents = self.picker_matches(top.filter.text());
        let texts: Vec<&str> = agents.iter().map(|agent| agent.text.as_str()).collect();
        if let Some(index) = row_at(&texts, list, Some(top.selected), at.y) {
            if let Some(top) = self.layers.last_mut() {
                top.selected = index;
            }
            self.submit_layer();
        }
    }

    fn click_menu(&mut self, id: MenuId, rect: Rect, at: Position) {
        let list = list_area(LayerKind::Menu(id), rect);
        let rows = self.menu_rows(id).0;
        let Some(top) = self.layers.last_mut().filter(|_| list.contains(at)) else {
            return;
        };
        let index = row_at(&rows, list, Some(top.selected), at.y);
        if let Some(index) = index.filter(|&index| rows[index].selectable()) {
            top.selected = index;
            self.submit_layer();
        }
    }

    /// Follows `draw_jump`: a group's header takes a row of its own.
    fn click_jump(&mut self, rect: Rect, at: Position) {
        let list = list_area(LayerKind::Jump, rect);
        let Some(top) = self.layers.last().filter(|_| list.contains(at)) else {
            return;
        };
        let rows = jump_rows(self, top.only, top.filter.text());
        let selected = rows.iter().position(|row| row.2 == Some(top.selected));
        let texts: Vec<&str> = rows.iter().map(|(text, ..)| text.as_str()).collect();
        let row = row_at(&texts, list, selected, at.y);
        if let Some(index) = row.and_then(|row| rows[row].2) {
            if let Some(top) = self.layers.last_mut() {
                top.selected = index;
            }
            self.submit_layer();
        }
    }

    /// Follows `sessions::draw`: each box's rows scroll with its selection.
    fn click_sessions(&mut self, rect: Rect, at: Position) {
        let (sessions, rows) = self.left_boxes(rect);
        if rows.contains(at) {
            let lines = mailbox_lines(self, rows.width);
            let shown = list::shown(&lines, rows.height, self.mailbox_sel);
            if let Some(line) = shown.get(usize::from(at.y - rows.y)) {
                self.show_item(line.row);
            }
            return;
        }
        let rows = self.visible_rows(Pane::Sessions, sessions);
        if !rows.contains(at) {
            return;
        }
        let session_rows = self.session_rows();
        let lines = list::clipped(&session_rows, rows.width);
        let shown = list::shown(&lines, rows.height, Some(self.sessions_sel));
        let row = shown.get(usize::from(at.y - rows.y)).map(|line| line.row);
        if let Some(row) = row.filter(|&row| session_rows[row].selectable()) {
            self.mailbox_sel = None;
            self.sessions_sel = row;
            self.activate_session_row();
        }
    }

    fn click_sidebar(&mut self, rect: Rect, at: Position) {
        if self.view == View::Diff && at.y == scope_y(rect) {
            if let Some(scope) = scope_at(rect, at.x) {
                self.set_scope(scope);
            }
            return;
        }
        let rows = sidebar_rows_area(rect, self.view);
        if !rows.contains(at) {
            return;
        }
        if let Some(file) = self.diff {
            let row = usize::from(at.y - rows.y);
            let height = self.visible_rows(Pane::Sidebar, rows).height;
            let total = self.diff_rows(file).len();
            if first_diff_row(self.diff_scroll, total, height) + row == total - 1 {
                self.diff = None;
            }
            return;
        }
        let shown = self.view_rows(self.view);
        let row = row_at(&shown, rows, sidebar::selected(self, &shown), at.y);
        if let Some(row) = row.filter(|&row| shown[row].selectable()) {
            self.view_sel[self.view as usize] = row;
            self.activate_view_row();
        }
    }

    fn click_agent(&mut self, pane: Rect, at: Position) {
        let (message_rows, pad) = (self.message_rows(pane), self.box_pad());
        let slash = slash_area(pane, message_rows, pad);
        if self.slash.is_some() && slash.contains(at) {
            self.click_slash(slash_rows(slash), at);
            return;
        }
        if let Some((panel, area)) = self.panel_area(pane).filter(|(_, area)| area.contains(at)) {
            self.focus_pane(Pane::Panel);
            if let Some(choice) = panel::choice_at(area, &panel, at.y) {
                self.choose(choice + 1);
            } else if inside(area).contains(at) {
                let point = panel_point(area, at);
                self.selection = Some(Selection {
                    surface: SelectionSurface::Panel,
                    anchor: point,
                    end: point,
                });
            }
            return;
        }
        let rows = self.tabs[self.active].strip_len() as u16;
        let running = running_area(self.above_message(pane), rows);
        if running.contains(at) {
            self.tabs[self.active].running_sel = Some(usize::from(at.y - running.y));
            self.activate_running();
            return;
        }
        self.tabs[self.active].running_sel = None;
        let rows = self.visible_rows(Pane::Agent, self.conversation_rect(pane));
        if at.y == rows.y && pane.contains(at) {
            if let (Some(start), _) = self.pinned(rows) {
                let total = self.conversation_rows(rows.width).len();
                self.tabs[self.active].scroll = scroll_to_message(total, rows.height, start);
                self.focus_pane(Pane::Agent);
                return;
            }
        }
        if let Some(file) = self.file_at(pane, at) {
            self.show_file(file);
            return;
        }
        self.focus_pane(Pane::Agent);
        if let Some(item) = self.opener_at(pane, at) {
            self.tabs[self.active].toggle(item);
            return;
        }
        if message_box_area(pane, message_rows, pad).contains(at) {
            self.act(Action::EnterInput);
        } else if self.conversation_area(pane).contains(at) {
            let point = self.conversation_point(pane, at);
            self.selection = Some(Selection {
                surface: SelectionSurface::Transcript,
                anchor: point,
                end: point,
            });
        }
    }

    fn drag(&mut self, at: Position) {
        let (Some(panes), Some(selection)) = (self.panes(), self.selection) else {
            return;
        };
        if selection.surface == SelectionSurface::Panel {
            let Some((_, area)) = self.panel_area(panes.agent) else {
                self.selection = None;
                return;
            };
            let end = panel_point(area, at);
            self.selection = Some(Selection { end, ..selection });
            return;
        }
        let end = self.conversation_point(panes.agent, at);
        self.selection = Some(Selection { end, ..selection });
    }

    fn release(&mut self) {
        let (Some(panes), Some(selection)) = (self.panes(), self.selection) else {
            return;
        };
        if selection.anchor == selection.end {
            self.selection = None;
            return;
        }
        if selection.surface == SelectionSurface::Panel {
            let Some((panel, area)) = self.panel_area(panes.agent) else {
                self.selection = None;
                return;
            };
            let text = panel::selection_text(&panel, area, selection);
            self.selection = None;
            if text.trim().is_empty() {
                return;
            }
            self.clipboard = Some(text);
            self.notice = Some("copied the selection".to_string());
            return;
        }
        let width = self.conversation_area(panes.agent).width;
        let mut rows = self.conversation_rows(width);
        let whole = self.conversation_text(width);
        let (anchor, mut end) = selection.ordered();
        let lead = self.welcome_rows().len();
        for at in self.tabs[self.active]
            .mark_rows(width)
            .into_iter()
            .map(|at| at + lead)
        {
            let shown = without_mark(&rows[at].0).to_string();
            let all = without_mark(&whole[at]);
            // A closed run's `…` stands for the rest of its first line: a selection over it copies that.
            let clip = Span::raw(shown.as_str()).width().saturating_sub(1);
            let clip = (at, u16::try_from(clip).unwrap_or(u16::MAX));
            let through = shown != all && anchor <= clip && clip <= end;
            if through && at == end.0 {
                end.1 = u16::MAX - 1;
            }
            rows[at].0 = if through { all.to_string() } else { shown };
        }
        let selection = Selection {
            surface: SelectionSurface::Transcript,
            anchor,
            end,
        };
        let text = selection.text(&rows, &self.conversation_joins(width));
        if text.trim().is_empty() {
            self.selection = None;
            return;
        }
        self.clipboard = Some(text);
        self.notice = Some("copied the selection".to_string());
    }

    /// The conversation's rows under the pin.
    fn conversation_area(&self, pane: Rect) -> Rect {
        self.pinned(self.visible_rows(Pane::Agent, self.conversation_rect(pane)))
            .1
    }

    /// `at` as a (row index, column) of the conversation's rows, held inside its area.
    fn conversation_point(&self, pane: Rect, at: Position) -> (usize, u16) {
        let area = self.conversation_area(pane);
        let total = self.conversation_rows(area.width).len();
        let first = first_line(total, area.height, self.tabs[self.active].scroll);
        let y = at.y.min(area.bottom().saturating_sub(1)).max(area.top());
        let x = at.x.min(area.right().saturating_sub(1)).max(area.left());
        (first + usize::from(y - area.y), x - area.x)
    }

    fn click_slash(&mut self, list: Rect, at: Position) {
        let Some(selected) = self.slash.filter(|_| list.contains(at)) else {
            return;
        };
        if let Some(index) = row_at(&slash_items(self), list, Some(selected), at.y) {
            self.slash = Some(index);
            self.run_slash();
        }
    }

    fn file_at(&self, pane: Rect, at: Position) -> Option<usize> {
        let area = self.conversation_area(pane);
        if !area.contains(at) {
            return None;
        }
        let rows = self.conversation_rows(area.width);
        let first = first_line(rows.len(), area.height, self.tabs[self.active].scroll);
        match rows.get(first + usize::from(at.y - area.y))?.1 {
            Tone::File(file) => Some(file),
            _ => None,
        }
    }

    /// The item a click at `at` opens or closes: a line that others open under.
    fn opener_at(&self, pane: Rect, at: Position) -> Option<String> {
        let area = self.conversation_area(pane);
        if !area.contains(at) {
            return None;
        }
        let tab = &self.tabs[self.active];
        let total = self.conversation_rows(area.width).len();
        let row = first_line(total, area.height, tab.scroll) + usize::from(at.y - area.y);
        tab.opener_at(area.width, row.checked_sub(self.welcome_rows().len())?)
    }

    fn wheel(&mut self, at: Position, down: bool) {
        let Some(panes) = self.panes() else {
            return;
        };
        if !self.layers.is_empty() {
            self.step_layer(down);
        } else if panes.agent.contains(at) {
            self.scroll_agent(!down, super::By::Row);
        } else if panes.sessions.is_some_and(|rect| rect.contains(at)) {
            self.step_session(down);
        } else if matches!(panes.right, Right::Sidebar(rect) if rect.contains(at)) {
            self.step_sidebar(down);
        }
    }
}

fn panel_point(area: Rect, at: Position) -> (usize, u16) {
    let inner = inside(area);
    let y = at.y.min(inner.bottom().saturating_sub(1)).max(inner.top());
    let x = at.x.min(inner.right().saturating_sub(1)).max(inner.left());
    (usize::from(y - inner.top()), x - inner.left())
}

/// A row without the open or closed mark that ends it.
fn without_mark(row: &str) -> &str {
    row.rfind(['▸', '▾'])
        .map_or(row, |mark| row[..mark].trim_end())
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Receiver;

    use ratatui::crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    use crate::app::layers::LayerKind;
    use crate::app::{App, Mode, Pane};
    use crate::keys::KeyCtx;
    use crate::keys::KeySet::{Emacs, Regular, Vim};
    use crate::sample::{MenuId, Scope, View};
    use crate::source::{Intent, NodeRef, Update};
    use crate::testing::{
        click_text, find, numbered, press, screen, session_row, type_text, with_right_pane,
        with_sample_session,
    };

    fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
        app.handle(Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    }

    fn click(app: &mut App, column: u16, row: u16) {
        mouse(app, MouseEventKind::Down(MouseButton::Left), column, row);
    }

    /// The sample session, its gate left for the message box.
    fn session_app(width: u16, height: u16) -> App {
        let mut app = App::new(Vim, width, height);
        app.open_session(session_row("pack registry"));
        press(&mut app, "shift-f6");
        app
    }

    fn top(app: &App) -> Option<LayerKind> {
        app.layers.last().map(|layer| layer.kind)
    }

    #[test]
    fn a_click_on_a_target_does_what_it_shows() {
        let fresh = || App::new(Vim, 132, 36);
        let session = || session_app(132, 36);
        let files = || with_right_pane(with_sample_session(App::new(Vim, 132, 36)));
        type Target = (fn() -> App, &'static str, &'static str, fn(&App) -> bool);
        let targets: [Target; 9] = [
            (fresh, "", "pack registry", |app| {
                (app.tabs[0].name.as_str(), app.focus) == ("packs", Pane::Panel)
            }),
            (fresh, "ctrl-p", "App settings", |app| {
                top(app) == Some(LayerKind::Menu(MenuId::AppSettings))
            }),
            (session, "", "Reviewer    auth", |app| {
                let shown = app.subagent.as_ref().map(|shown| shown.agent.as_str());
                (shown, app.tabs[0].agent.as_str()) == (Some("Reviewer"), "Engineer")
                    && (app.view, app.focus, app.ctx())
                        == (View::Subagent, Pane::Sidebar, KeyCtx::Normal)
            }),
            (session, "", "change unit", |app| {
                let tab = &app.tabs[0];
                app.view == View::Workflows && tab.sidebar && tab.running_sel.is_none()
            }),
            (session, "", "M cli/mod.rs", |app| {
                app.diff == Some(1) && app.tabs[0].sidebar && app.focus == Pane::Agent
            }),
            (files, "", "M cli/mod.rs", |app| app.diff == Some(1)),
            (session, "", "Message Engineer", |app| {
                (app.focus, app.mode) == (Pane::Agent, Mode::Input)
            }),
            (session, "h", "Moving them", |app| {
                app.focus == Pane::Agent && app.diff.is_none()
            }),
            (session, "j", "Moving them", |app| {
                app.tabs[0].running_sel.is_none()
            }),
        ];
        for (app, keys, target, done) in targets {
            let mut app = app();
            press(&mut app, keys);
            assert!(!done(&app), "{target} before the click");
            click_text(&mut app, target);
            assert!(done(&app), "{target}");
        }
    }

    #[test]
    fn a_file_click_follows_a_scrolled_conversation() {
        let mut app = session_app(132, 36);
        let lines = app.tabs[0].lines.clone();
        app.tabs[0].lines = numbered(40);
        app.tabs[0].lines.extend(lines);
        app.tabs[0].scroll = 1;
        click_text(&mut app, "A shell/mod.rs");
        assert_eq!(app.diff, Some(2));
    }

    #[test]
    fn clicking_working_tree_switches_scope_and_closes_a_diff() {
        let mut app = with_right_pane(with_sample_session(App::new(Vim, 132, 36)));
        app.show_file(1);
        assert_eq!(app.diff, Some(1));
        click_text(&mut app, "working tree");
        assert_eq!(app.scope, Scope::Tree);
        assert_eq!(app.diff, None);
        click(&mut app, 101, 3);
        assert_eq!(app.scope, Scope::Session);
        assert_eq!(app.view_sel[View::Diff as usize], 2, "the first file row");
    }

    #[test]
    fn rows_below_the_scope_line_take_their_clicks() {
        let mut app = with_right_pane(with_sample_session(App::new(Vim, 132, 36)));
        let s = screen(&app);
        let right = |y: usize| s[y].chars().skip(98).collect::<String>();
        assert!(
            right(7).starts_with("   A shell/mod.rs  +3"),
            "{}",
            right(7)
        );
        click(&mut app, 110, 7);
        assert_eq!(app.view_sel[View::Diff as usize], 2);
        assert_eq!(app.diff, Some(2));
        let s = screen(&app);
        let shown: String = s[5].chars().skip(100).collect();
        assert!(shown.starts_with(" A shell/mod.rs  +3"), "{shown}");
    }

    #[test]
    fn a_click_on_the_back_row_closes_the_diff() {
        let mut app = with_right_pane(with_sample_session(App::new(Vim, 132, 36)));
        click_text(&mut app, "M cli/mod.rs");
        click_text(&mut app, "esc back to files");
        assert_eq!(app.diff, None);
    }

    #[test]
    fn a_click_on_the_rail_opens_the_floating_sidebar() {
        let mut app = with_right_pane(with_sample_session(App::new(Vim, 104, 30)));
        click(&mut app, 100, 5);
        assert_eq!(top(&app), Some(LayerKind::Sidebar));
        let s = screen(&app);
        let row = s.iter().rposition(|row| row.contains("M cli/mod.rs"));
        let row = row.expect("the layer's row, under the conversation's");
        let (_, column) = find(&s[row..], "M cli/mod.rs").expect("the file");
        click(&mut app, column, row as u16);
        assert_eq!(app.diff, Some(1));
    }

    #[test]
    fn a_click_on_a_picker_row_opens_that_agent() {
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(LayerKind::Picker);
        click_text(&mut app, "Reviewer ");
        assert_eq!(app.tabs[app.active].agent, "Reviewer");
        assert!(app.layers.is_empty());
    }

    #[test]
    fn a_click_on_a_menu_row_acts_on_it() {
        let node = LayerKind::Menu(MenuId::NodeSettings);
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(node);
        click_text(&mut app, " Packs ");
        assert_eq!(top(&app), Some(LayerKind::Menu(MenuId::Packs)));
        press(&mut app, "esc");
        assert_eq!(top(&app), Some(node));
        click_text(&mut app, " Agents ");
        assert_eq!(top(&app), Some(LayerKind::Menu(MenuId::Agents)));
    }

    #[test]
    fn a_click_on_a_menu_header_does_nothing() {
        let node = LayerKind::Menu(MenuId::NodeSettings);
        let mut app = App::new(Vim, 132, 36);
        app.push_layer(node);
        click_text(&mut app, "AUTOMATION");
        assert_eq!(app.notice, None);
        assert_eq!(top(&app), Some(node));
    }

    #[test]
    fn a_click_on_a_scrolled_menu_row_hits_the_row_drawn_there() {
        let mut app = App::new(Vim, 60, 16);
        app.push_layer(LayerKind::Menu(MenuId::NodeSettings));
        press(&mut app, "j j j j j j j j j j j j j");
        click_text(&mut app, " Tools ");
        assert_eq!(top(&app), Some(LayerKind::Menu(MenuId::Tools)));
    }

    #[test]
    fn a_click_on_a_jump_header_does_nothing() {
        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "ctrl-p");
        click_text(&mut app, "SESSIONS");
        assert_eq!(top(&app), Some(LayerKind::Jump));
    }

    #[test]
    fn a_click_on_a_scrolled_jump_row_hits_the_row_drawn_there() {
        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "ctrl-p");
        for _ in 0..40 {
            press(&mut app, "ctrl-n");
        }
        click_text(&mut app, "Sidebar: This session's workflows");
        assert_eq!(app.view, View::Workflows);
        assert!(app.layers.is_empty());
    }

    #[test]
    fn a_click_on_the_slash_list_runs_that_command_not_a_row_beneath() {
        let mut app = session_app(132, 36);
        press(&mut app, "i");
        crate::testing::type_text(&mut app, "/");
        click_text(&mut app, "tab complete · enter run");
        assert_eq!(app.tabs[0].agent, "Engineer", "the footer is not a row");
        assert_eq!(app.tabs[0].running_sel, None);
        assert!(app.slash.is_some());
        click_text(&mut app, "/clear");
        assert!(app.tabs[0].lines.is_empty());
        assert_eq!(app.slash, None);
        assert_eq!(app.tabs[0].agent, "Engineer");
    }

    #[test]
    fn a_click_outside_a_layer_closes_it() {
        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "ctrl-p");
        click(&mut app, 0, 0);
        assert!(app.layers.is_empty());
        assert_eq!(app.tabs[0].name, "new session");
    }

    #[test]
    fn a_click_inside_an_empty_row_does_nothing() {
        let mut app = App::new(Vim, 132, 36);
        click(&mut app, 5, 25);
        assert_eq!(app.focus, Pane::Sessions);
        assert_eq!(app.tabs[0].name, "new session");

        let mut app = with_right_pane(App::new(Vim, 132, 36));
        click(&mut app, 110, 30);
        assert_eq!(app.focus, Pane::Sidebar);
        assert_eq!(app.diff, None);

        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "esc ?");
        click(&mut app, 66, 15);
        assert_eq!(top(&app), Some(LayerKind::Keys));
    }

    fn on_studio(width: u16, height: u16) -> (App, Receiver<Intent>) {
        let (mut app, intended) = crate::testing::connected(Vim, width, height);
        app.apply(Update::Node(NodeRef {
            did: "did:key:studio".to_string(),
            name: "studio".to_string(),
            local: true,
        }));
        (app, intended)
    }

    #[test]
    fn a_click_on_the_node_name_opens_nodes() {
        for (width, height) in [(132, 36), (60, 16)] {
            for offset in [0, 5] {
                let (mut app, _intended) = on_studio(width, height);
                let (row, column) = find(&screen(&app), "studio · ").expect("the node");
                click(&mut app, column + offset, row);
                let nodes = Some(LayerKind::Menu(MenuId::Nodes));
                assert_eq!(top(&app), nodes, "{width} {offset}");
            }
        }
    }

    #[test]
    fn a_click_on_the_node_name_opens_nodes_over_a_layer() {
        let (mut app, _intended) = on_studio(132, 36);
        press(&mut app, "ctrl-p");
        click_text(&mut app, "studio · ");
        let kinds: Vec<_> = app.layers.iter().map(|layer| layer.kind).collect();
        assert_eq!(kinds, [LayerKind::Jump, LayerKind::Menu(MenuId::Nodes)]);
    }

    #[test]
    fn a_click_beside_the_node_name_leaves_nodes_closed() {
        let (mut app, _intended) = on_studio(132, 36);
        let (row, column) = find(&screen(&app), "studio · ").expect("the node");
        let connecting = column + "studio · ".chars().count() as u16;
        for x in [column + 6, connecting, 0] {
            click(&mut app, x, row);
            assert!(app.layers.is_empty(), "{x}");
        }

        press(&mut app, "ctrl-p");
        click(&mut app, connecting, row);
        assert!(app.layers.is_empty(), "a click outside the bar closes it");

        app.apply(Update::Notice(
            "a notice that takes the whole row ".repeat(4),
        ));
        click(&mut app, column, row);
        assert!(app.layers.is_empty(), "the notice hides the node");

        let mut app = App::new(Vim, 132, 36);
        click_text(&mut app, "sample data");
        assert!(app.layers.is_empty());
    }

    #[test]
    fn clicks_on_the_too_small_screen_do_nothing() {
        let mut app = App::new(Vim, 40, 10);
        let before = app.tabs.clone();
        click(&mut app, 5, 5);
        mouse(&mut app, MouseEventKind::ScrollDown, 5, 5);
        assert_eq!(app.tabs, before);
        assert_eq!(app.notice, None);
    }

    #[test]
    fn clicks_past_the_window_do_nothing() {
        let mut app = session_app(132, 36);
        let before = app.tabs.clone();
        click(&mut app, u16::MAX, u16::MAX);
        assert_eq!(app.tabs, before);
    }

    #[test]
    fn other_buttons_do_nothing() {
        let mut app = session_app(132, 36);
        let (row, column) = find(&screen(&app), "Reviewer    auth").expect("a row");
        for kind in [
            MouseEventKind::Down(MouseButton::Right),
            MouseEventKind::Up(MouseButton::Left),
            MouseEventKind::Moved,
        ] {
            mouse(&mut app, kind, column, row);
            assert_eq!(app.subagent, None);
        }
    }

    /// Presses the left button at `from`, drags to `to` and releases there, as (row, column).
    fn drag(app: &mut App, from: (u16, u16), to: (u16, u16)) {
        mouse(app, MouseEventKind::Down(MouseButton::Left), from.1, from.0);
        mouse(app, MouseEventKind::Drag(MouseButton::Left), to.1, to.0);
        mouse(app, MouseEventKind::Up(MouseButton::Left), to.1, to.0);
    }

    /// The sample reply's first character and its last.
    fn reply_ends(app: &App) -> ((u16, u16), (u16, u16)) {
        let shown = screen(app);
        let start = find(&shown, "Moving them under").expect("the reply");
        let (row, column) = find(&shown, "beside them.").expect("its second row");
        (start, (row, column + "beside them.".len() as u16 - 1))
    }

    const REPLY: &str = "Moving them under gents auth, one subcommand per provider,\n and folding the probes in beside them.";

    #[test]
    fn a_drag_across_rows_copies_their_text() {
        let mut app = session_app(132, 36);
        let (start, end) = reply_ends(&app);
        drag(&mut app, start, end);
        assert_eq!(app.take_clipboard().as_deref(), Some(REPLY));
        assert_eq!(app.notice.as_deref(), Some("copied the selection"));
    }

    #[test]
    fn a_drag_over_a_wrapped_reply_copies_its_lines_whole() {
        use crate::app::transcript::ChatLine;
        use crate::sample::Tone;
        let mut app = session_app(132, 36);
        let words: Vec<String> = (0..60).map(|at| format!("word{at}")).collect();
        let text = format!("{}\nnext line", words.join(" "));
        app.tabs[0].lines = vec![ChatLine {
            text: text.clone(),
            tone: Tone::Reply,
            item: None,
            change: None,
            under: None,
            tool: None,
            request: None,
        }];
        let shown = screen(&app);
        let start = find(&shown, "word0").expect("the reply");
        let (row, column) = find(&shown, "next line").expect("its last line");
        assert!(row > start.0 + 1, "the first line wraps");
        drag(&mut app, start, (row, column + 8));
        assert_eq!(app.take_clipboard().as_deref(), Some(text.as_str()));
    }

    #[test]
    fn a_drag_upward_copies_the_same_text() {
        let mut app = session_app(132, 36);
        let (start, end) = reply_ends(&app);
        drag(&mut app, end, start);
        assert_eq!(app.take_clipboard().as_deref(), Some(REPLY));
    }

    #[test]
    fn a_drag_onto_the_pin_starts_under_it() {
        use crate::draw::agent::first_line;
        use crate::sample::Tone;
        use crate::testing::{line, unpinned_rows};
        let mut app = App::new(Vim, 45, 21);
        let mut lines = vec![line("Ship it.", Tone::You), line("", Tone::Plain)];
        lines.extend((0..30).map(|n| line(&format!("reply {n}"), Tone::Reply)));
        app.tabs[0].lines = lines;
        let rows = unpinned_rows(&app);
        let shown = app.conversation_rows(rows.width);
        let top = first_line(shown.len(), rows.height, 0);
        let row = |at: usize| shown[at].0.trim().to_string();
        let (covered, under, next) = (row(top), row(top + 1), row(top + 2));
        let hidden = app.tabs[0]
            .lines
            .iter_mut()
            .find(|line| line.text == covered);
        hidden.expect("the row the pin covers").text = "hidden row".to_string();
        drag(&mut app, (rows.y + 2, rows.right() - 1), (rows.y, rows.x));
        let copied = app.take_clipboard().expect("a copy");
        assert_eq!(copied.lines().count(), 2, "{copied}");
        assert!(
            copied.contains(&under) && copied.contains(&next),
            "{copied}"
        );
        assert!(!copied.contains("hidden row"), "{copied}");
    }

    /// A reply, your message and 30 replies at 45x21, following: the message is pinned.
    fn pinned_app() -> App {
        use crate::sample::Tone;
        use crate::testing::line;
        let mut app = App::new(Vim, 45, 21);
        app.tabs[0].lines = vec![
            line("Done.", Tone::Reply),
            line("", Tone::Plain),
            line("Sort the new issues by area.", Tone::You),
            line("", Tone::Plain),
        ];
        let replies = (0..30).map(|n| line(&format!("reply {n}"), Tone::Reply));
        app.tabs[0].lines.extend(replies);
        app
    }

    #[test]
    fn clicking_the_pin_scrolls_to_its_message() {
        use crate::draw::theme;
        use crate::testing::{buffer, shows_words, unpinned_rows};
        let mut app = pinned_app();
        click_text(&mut app, "Sort the new issues");
        let rows = unpinned_rows(&app);
        let (s, buf) = (screen(&app), buffer(&app));
        let (y, x) = find(&s, "Sort the new issues").expect("the message");
        assert_eq!(y, rows.y + 1, "{s:#?}");
        assert_eq!(buf[(x - 2, rows.y)].bg, theme::FIELD);
        let below = &s[usize::from(y)..];
        assert!(shows_words(below, "Sort the new issues by area."), "{s:#?}");
        let shown: usize = s
            .iter()
            .map(|row| row.matches("Sort the new").count())
            .sum();
        assert_eq!(shown, 1, "{s:#?}");
    }

    #[test]
    fn clicking_the_pin_over_a_file_row_opens_no_file() {
        use crate::draw::agent::first_line;
        use crate::sample::Tone;
        use crate::testing::unpinned_rows;
        let mut app = pinned_app();
        let rows = unpinned_rows(&app);
        let shown = app.conversation_rows(rows.width);
        let covered = shown[first_line(shown.len(), rows.height, 0)]
            .0
            .trim()
            .to_string();
        let hidden = app.tabs[0]
            .lines
            .iter_mut()
            .find(|line| line.text == covered);
        hidden.expect("the row the pin covers").tone = Tone::File(0);
        click_text(&mut app, "Sort the new issues");
        assert_ne!(app.tabs[0].scroll, 0, "the jump");
        assert_eq!(app.diff, None);
    }

    #[test]
    fn clicking_the_pin_with_a_search_open_keeps_the_search() {
        use crate::testing::unpinned_rows;
        let mut app = pinned_app();
        press(&mut app, "esc /");
        click_text(&mut app, "Sort the new issues");
        let (rows, s) = (unpinned_rows(&app), screen(&app));
        let message = find(&s, "Sort the new issues").map(|at| at.0);
        assert_eq!(message, Some(rows.y + 1), "{s:#?}");
        assert!(app.search.is_some());
        assert!(s[usize::from(rows.bottom())].contains("search:"), "{s:#?}");
    }

    #[test]
    fn a_drag_past_the_conversation_clamps() {
        let mut app = session_app(132, 36);
        app.tabs[0].lines = numbered(100);
        app.tabs[0].scroll = 10;
        let shown = screen(&app);
        let shows = |n: &usize| find(&shown, &format!("message {n}")).is_some();
        let first = (10..100).find(shows).expect("the top shown row");
        let last = (10..99).rev().find(shows).expect("rows hidden below");
        let messages = |from: usize, to: usize| {
            let rows = (from..=to).map(|n| format!("message {n}"));
            rows.collect::<Vec<_>>().join("\n")
        };
        let (row, column) = find(&shown, "message 80").expect("a shown row");
        drag(&mut app, (row, column), (35, 200));
        assert_eq!(app.take_clipboard(), Some(messages(80, last)));
        drag(&mut app, (row, column + 9), (0, 0));
        assert_eq!(app.take_clipboard(), Some(messages(first, 80)));
    }

    #[test]
    fn copying_a_command_leaves_out_its_open_mark() {
        let mut app = session_app(132, 36);
        command_tab(&mut app);
        let shown = screen(&app);
        let command = find(&shown, "✓ run").expect("the command");
        let (row, column) = find(&shown, "All good.").expect("the reply");
        drag(&mut app, (row, column + 8), command);
        assert_eq!(
            app.take_clipboard().as_deref(),
            Some("✓ run   cargo check\n\nAll good.")
        );
    }

    #[test]
    fn a_click_copies_nothing_and_a_key_ends_the_selection() {
        let mut app = session_app(132, 36);
        let (start, end) = reply_ends(&app);
        drag(&mut app, start, start);
        assert_eq!((app.take_clipboard(), app.selection), (None, None));
        drag(&mut app, start, end);
        assert!(app.selection.is_some());
        press(&mut app, "j");
        assert_eq!(app.selection, None);
    }

    #[test]
    fn a_drag_over_blank_space_copies_nothing() {
        let mut app = session_app(132, 36);
        let (start, _) = reply_ends(&app);
        let blank = (start.0 + 1, start.1 + 80);
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            blank.1,
            blank.0,
        );
        let further = (blank.1 + 4, blank.0);
        mouse(
            &mut app,
            MouseEventKind::Drag(MouseButton::Left),
            further.0,
            further.1,
        );
        assert!(app.selection.is_some(), "the press started a selection");
        mouse(
            &mut app,
            MouseEventKind::Up(MouseButton::Left),
            further.0,
            further.1,
        );
        let notice = app.notice.clone();
        assert_eq!(
            (app.take_clipboard(), notice, app.selection),
            (None, None, None)
        );
    }

    #[test]
    fn a_drag_from_a_file_row_opens_the_file() {
        let mut app = session_app(132, 36);
        let start = find(&screen(&app), "M cli/mod.rs").expect("a file row");
        drag(&mut app, start, (start.0 + 1, start.1 + 4));
        assert_eq!((app.diff, app.selection), (Some(1), None));
    }

    /// A command's line `c1`, a reply, and the command's output under it arriving after the
    /// reply, each followed by a blank.
    fn command_tab(app: &mut App) {
        use crate::app::transcript::ChatLine;
        use crate::sample::Tone;
        let line = |text: &str, item: &str, under: Option<&str>| ChatLine {
            text: text.to_string(),
            tone: Tone::Label,
            item: Some(item.to_string()),
            change: None,
            under: under.map(str::to_string),
            tool: None,
            request: None,
        };
        let tab = &mut app.tabs[0];
        tab.lines.clear();
        tab.put(line("  ✓ run   cargo check", "c1", None));
        tab.put(line("All good.", "m2", None));
        tab.put(line("Finished in 41s", "c1/output", Some("c1")));
    }

    #[test]
    fn a_command_opens_its_output_on_click() {
        let mut app = session_app(132, 36);
        command_tab(&mut app);
        let rows = |app: &App| {
            let shown = app.tabs[0].wrapped_rows(80);
            shown.into_iter().map(|(text, _)| text).collect::<Vec<_>>()
        };
        assert_eq!(
            rows(&app),
            [
                "  ✓ run   cargo check  ▸\u{a0}1\u{a0}line",
                "",
                "All good.",
                ""
            ]
        );
        click_text(&mut app, "cargo check");
        let open = [
            "  ✓ run   cargo check  ▾\u{a0}hide",
            "",
            "Finished in 41s",
            "",
            "All good.",
            "",
        ];
        assert_eq!(rows(&app), open);
        assert_eq!(
            app.selection, None,
            "the click opened the line, no selection"
        );
        click_text(&mut app, "cargo check");
        assert_eq!(
            rows(&app),
            [
                "  ✓ run   cargo check  ▸\u{a0}1\u{a0}line",
                "",
                "All good.",
                ""
            ]
        );
    }

    #[test]
    fn a_closed_run_keeps_to_one_row_and_an_open_one_shows_it_all() {
        let mut app = session_app(132, 36);
        command_tab(&mut app);
        let rows = |app: &App| {
            let shown = app.tabs[0].wrapped_rows(26);
            shown.into_iter().map(|(text, _)| text).collect::<Vec<_>>()
        };
        assert_eq!(
            rows(&app),
            ["  ✓ run   cargo…  ▸\u{a0}1\u{a0}line", "", "All good.", ""]
        );
        assert_eq!(app.tabs[0].mark_rows(26), [0]);
        app.tabs[0].toggle("c1".to_string());
        assert_eq!(rows(&app)[..2], ["  ✓ run   cargo check", "▾\u{a0}hide"]);
        assert_eq!(app.tabs[0].mark_rows(26), [1]);
    }

    #[test]
    fn a_closed_run_is_searched_and_copied_by_its_whole_first_line() {
        use crate::app::search::matches;
        use crate::draw::theme;
        use crate::testing::{buffer, type_text};
        let mut app = session_app(132, 36);
        command_tab(&mut app);
        let at = app.tabs[0].item_line("c1").expect("the run");
        let long = format!("  ✓ run   cargo test {}", "x".repeat(200));
        app.tabs[0].lines[at].text = long.clone();
        let shown = screen(&app);
        let start = find(&shown, "✓ run").expect("the run");
        let clip = shown[usize::from(start.0)].chars().position(|c| c == '…');
        let clip = u16::try_from(clip.expect("the command is clipped")).expect("a column");
        let kept = usize::from(clip - (start.1 - 2));
        let hidden: String = long.chars().take(kept).chain("needle".chars()).collect();
        let command = format!("{hidden} {}", "y".repeat(100));
        app.tabs[0].lines[at].text = command.clone();

        let (row, column) = find(&shown, "All good.").expect("the reply");
        let reply = (row, column + 8);
        drag(&mut app, reply, start);
        let whole = format!("{}\n\nAll good.", command.trim_start());
        assert_eq!(app.take_clipboard(), Some(whole));
        drag(&mut app, reply, (start.0, clip + 2));
        assert_eq!(
            app.take_clipboard().as_deref(),
            Some("\n\nAll good."),
            "a selection from past the `…` takes none of the command"
        );

        press(&mut app, "/");
        type_text(&mut app, "needle");
        let lines = app.search_lines(Pane::Agent);
        assert_eq!(matches(&lines, "needle").len(), 1);
        assert_ne!(
            buffer(&app)[(clip, start.0)].bg,
            theme::MARKER,
            "the clip hides the match, so its `…` is not lit"
        );
    }

    #[test]
    fn a_folded_tool_run_is_searched_and_copied_with_every_subject() {
        use crate::app::transcript::{Tool, ToolState};
        let tool = |subject: &str, item: &str| {
            Tool {
                verb: "run".to_string(),
                subject: subject.to_string(),
                state: ToolState::Done,
                since: None,
                reason: None,
            }
            .line(Some(item.to_string()))
        };
        let mut app = session_app(132, 36);
        app.tabs[0].lines = vec![
            tool("cargo check", "t1"),
            tool("cargo test -p gents-shell", "t2"),
        ];
        let shown = screen(&app);
        let start = find(&shown, "✓ run").expect("the folded run");
        let (row, column) = find(&shown, "2 commands").expect("its count");
        drag(
            &mut app,
            start,
            (row, column + "2 commands".len() as u16 - 1),
        );
        let copied = app.take_clipboard().expect("copied subjects");
        assert!(
            copied.contains("cargo check") && copied.contains("cargo test -p gents-shell"),
            "{copied}"
        );

        press(&mut app, "/");
        type_text(&mut app, "cargo test -p gents-shell");
        let lines = app.search_lines(Pane::Agent);
        assert_eq!(
            crate::app::search::matches(&lines, "cargo test -p gents-shell").len(),
            1
        );
        assert!(
            find(&screen(&app), "2 commands").is_some(),
            "search reaches a folded subject without changing the drawn row"
        );
    }

    #[test]
    fn a_drag_over_a_panel_copies_its_title() {
        let mut app = with_sample_session(App::new(Vim, 132, 36));
        let shown = screen(&app);
        let start = find(&shown, "Allow Engineer").expect("the panel title");
        let (row, column) = find(&shown, "1 allow").expect("the first choice");
        drag(&mut app, start, (row, column + "1 allow".len() as u16 - 1));
        let copied = app.take_clipboard().expect("the panel text");
        assert!(
            copied.contains("Allow Engineer to run `cargo test -p gents-cli`?"),
            "{copied}"
        );
        assert!(copied.contains("1 allow"), "{copied}");
    }

    #[test]
    fn copying_a_fenced_code_block_omits_its_language_label() {
        use crate::app::transcript::ChatLine;
        use crate::sample::Tone;
        let mut app = session_app(132, 36);
        app.tabs[0].lines = vec![ChatLine {
            text: "```rust\nfn main() {}\n```".to_string(),
            tone: Tone::Reply,
            item: Some("m1".to_string()),
            change: None,
            under: None,
            tool: None,
            request: None,
        }];
        let shown = screen(&app);
        let start = find(&shown, "rust").expect("the language label");
        let (row, column) = find(&shown, "fn main() {}").expect("the code");
        drag(
            &mut app,
            start,
            (row, column + "fn main() {}".len() as u16 - 1),
        );
        assert_eq!(app.take_clipboard().as_deref(), Some("fn main() {}"));
    }

    #[test]
    fn ctrl_l_opens_and_closes_the_newest_run() {
        use crate::app::transcript::ChatLine;
        use crate::sample::Tone;
        for set in [Regular, Vim, Emacs] {
            let mut app = App::new(set, 132, 36);
            app.open_session(session_row("pack registry"));
            command_tab(&mut app);
            let line = |text: &str, item: &str, under: Option<&str>| ChatLine {
                text: text.to_string(),
                tone: Tone::Label,
                item: Some(item.to_string()),
                change: None,
                under: under.map(str::to_string),
                tool: None,
                request: None,
            };
            app.tabs[0].put(line("  ✓ run   ls", "c2", None));
            app.tabs[0].put(line("Cargo.toml", "c2/output", Some("c2")));
            press(&mut app, "ctrl-l");
            let open = |app: &App| app.tabs[0].open.iter().cloned().collect::<Vec<_>>();
            assert_eq!(open(&app), ["c2"], "{set:?}");
            press(&mut app, "ctrl-l");
            assert!(open(&app).is_empty(), "{set:?}");
        }
    }

    #[test]
    fn the_wheel_scrolls_the_pane_under_the_pointer() {
        let mut app = with_right_pane(session_app(132, 36));
        let lines = app.tabs[0].lines.clone();
        app.tabs[0].lines = numbered(100);
        app.tabs[0].lines.extend(lines);
        mouse(&mut app, MouseEventKind::ScrollUp, 60, 10);
        assert_eq!(app.tabs[0].scroll, 1);
        mouse(&mut app, MouseEventKind::ScrollDown, 60, 10);
        assert_eq!(app.tabs[0].scroll, 0);
        assert_eq!(
            app.tabs[0].running_sel, None,
            "the wheel never selects a row"
        );

        let before = app.sessions_sel;
        mouse(&mut app, MouseEventKind::ScrollDown, 5, 10);
        assert_ne!(app.sessions_sel, before);
        assert_eq!(app.tabs[0].scroll, 0);

        let before = app.view_sel[View::Diff as usize];
        mouse(&mut app, MouseEventKind::ScrollDown, 110, 10);
        assert_ne!(app.view_sel[View::Diff as usize], before);
    }

    #[test]
    fn the_wheel_moves_within_the_top_layer() {
        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "ctrl-p");
        mouse(&mut app, MouseEventKind::ScrollDown, 60, 10);
        assert_eq!(app.layers[0].selected, 1);
        mouse(&mut app, MouseEventKind::ScrollUp, 60, 10);
        assert_eq!(app.layers[0].selected, 0);
    }

    #[test]
    fn emacs_takes_the_same_clicks() {
        let mut app = App::new(Emacs, 132, 36);
        click_text(&mut app, "pack registry");
        click_text(&mut app, "Reviewer    auth");
        assert!(find(&screen(&app), "Subagent: Reviewer").is_some());
        assert_eq!(app.tabs[0].agent, "Engineer");
    }
}
