//! The right panel's size and sideways scroll: `z` expands it across the window, `<` `>` and a
//! drag on the gap before it resize it, and ← → home end scroll a diff past its pinned signs.

use ratatui::layout::{Position, Rect};
use ratatui::text::Span;

use super::layers::LayerKind;
use super::{App, Pane};
use crate::draw::sidebar::{diff_reach, scrolls, DIFF_PIN};
use crate::keys::{panel_action, Action, KeyCtx};
use crate::layout::{side_share, sidebar_can_dock, sidebar_rows_area, Right, GUTTER, SIDE_STEP};
use crate::sample::View;

/// Columns a sideways wheel or swipe moves a diff.
const WHEEL_COLUMNS: usize = 6;

/// How far a diff moves sideways.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Shift {
    /// A third of the columns in view, right when true.
    Step(bool),
    /// To the first column, or with true until the longest row's end is in view.
    Edge(bool),
    /// A wheel's or a swipe's `WHEEL_COLUMNS`, right when true.
    Wheel(bool),
}

impl App {
    /// The edit keys regular and emacs send while the docked right panel has the keys, read as
    /// the panel's own: there they would otherwise type into the message box.
    pub(super) fn panel_keys(&self, action: Action) -> Option<Action> {
        let docked = self.layers.is_empty() && self.focus == Pane::Sidebar;
        (docked && self.ctx() == KeyCtx::Input)
            .then(|| panel_action(action))
            .flatten()
    }

    /// Whether the right pane's layer is open across the window.
    pub fn expanded_open(&self) -> bool {
        self.expanded && self.sidebar_layer_open()
    }

    /// The docked right panel.
    fn docked_side(&self) -> Option<Rect> {
        match self.panes()?.right {
            Right::Sidebar(rect) => Some(rect),
            _ => None,
        }
    }

    /// The open diff's columns in view, past its pin, and the furthest it scrolls.
    fn diff_reach(&self) -> Option<(usize, usize)> {
        let file = self.diff.filter(|_| self.view != View::Subagent)?;
        let pane = self.sidebar_pane()?;
        let rows = self.visible_rows(Pane::Sidebar, sidebar_rows_area(pane, self.view));
        Some(diff_reach(&self.diff_rows(file), rows.width))
    }

    pub(super) fn shift_diff(&mut self, by: Shift) {
        let Some((room, most)) = self.diff_reach() else {
            return;
        };
        let x = self.diff_x.min(most);
        let (step, right) = match by {
            Shift::Step(right) => (room.div_ceil(3).max(1), right),
            Shift::Wheel(right) => (WHEEL_COLUMNS, right),
            Shift::Edge(end) => (most, end),
        };
        self.diff_x = match right {
            true => (x + step).min(most),
            false => x.saturating_sub(step),
        };
    }

    /// A search match on diff row `row`, characters `start` to `end`, scrolled into view: a third
    /// of the columns in view stay before it.
    pub(super) fn reveal_sideways(&mut self, row: usize, start: usize, end: usize) {
        let (Some(file), Some((room, most))) = (self.diff, self.diff_reach()) else {
            return;
        };
        let rows = self.diff_rows(file);
        let Some((text, _)) = rows.get(row).filter(|(_, tone)| scrolls(*tone)) else {
            return;
        };
        let cells = |chars: usize| {
            let before: String = text.chars().take(chars).collect();
            Span::raw(before).width().saturating_sub(DIFF_PIN)
        };
        let (from, to) = (cells(start), cells(end));
        let x = self.diff_x.min(most);
        // `‹` covers the first column in view once scrolled, and `›` the last while text goes on.
        let first = x + usize::from(x > 0);
        if from < first || to > x + room.saturating_sub(1) {
            self.diff_x = from.saturating_sub(room / 3).min(most);
        }
    }

    /// `z`: the right pane's layer across the window, or back to where it was: docked, or the
    /// popup it opens as where it cannot dock.
    pub(super) fn toggle_expand(&mut self) {
        let docks = sidebar_can_dock(self.size.0) && self.tabs[self.active].sidebar;
        match self.layers.last().map(|top| top.kind) {
            Some(LayerKind::Sidebar) if self.expanded && docks => {
                self.layers.pop();
                self.expanded = false;
                self.focus = Pane::Sidebar;
            }
            Some(LayerKind::Sidebar) => self.expanded = !self.expanded,
            None if self.focus == Pane::Sidebar && self.docked_side().is_some() => {
                self.push_layer(LayerKind::Sidebar);
                self.expanded = true;
            }
            _ => {}
        }
    }

    /// `>` or `<`: the docked, focused right panel `SIDE_STEP` columns wider or narrower, as far
    /// as the layout lets it, kept for the next start.
    pub(super) fn widen(&mut self, wider: bool) {
        let focused = self.layers.is_empty() && self.focus == Pane::Sidebar;
        let Some(rect) = self.docked_side().filter(|_| focused) else {
            return;
        };
        let columns = match wider {
            true => rect.width + SIDE_STEP,
            false => rect.width.saturating_sub(SIDE_STEP),
        };
        self.side = Some(side_share(self.size.0, columns));
        self.save_prefs();
    }

    /// `=`: the right panel back to its default width.
    pub(super) fn reset_width(&mut self) {
        let focused = self.layers.is_empty() && self.focus == Pane::Sidebar;
        if focused && self.side.is_some() {
            self.side = None;
            self.save_prefs();
        }
    }

    /// A press on the gap before the docked right panel starts resizing it.
    pub(super) fn grab_side(&mut self, at: Position) -> bool {
        let Some(rect) = self.docked_side().filter(|_| self.layers.is_empty()) else {
            return false;
        };
        let gap = Rect::new(rect.x.saturating_sub(GUTTER), rect.y, GUTTER, rect.height);
        if !gap.contains(at) {
            return false;
        }
        self.resizing = Some(rect.x - at.x);
        true
    }

    /// While resizing, the panel's left edge follows the pointer.
    pub(super) fn drag_side(&mut self, at: Position) -> bool {
        let Some(offset) = self.resizing else {
            return false;
        };
        let left = at.x.saturating_add(offset).min(self.size.0);
        self.side = Some(side_share(self.size.0, self.size.0 - left));
        true
    }

    /// The end of a resize keeps the width for the next start.
    pub(super) fn release_side(&mut self) -> bool {
        if self.resizing.take().is_none() {
            return false;
        }
        self.save_prefs();
        true
    }

    /// A sideways wheel or swipe, or shift with the wheel, over the right pane while it shows a
    /// diff: true when it moved the diff.
    pub(super) fn wheel_sideways(&mut self, at: Position, right: bool) -> bool {
        let over = match self.layers.last() {
            Some(top) => {
                top.kind == LayerKind::Sidebar
                    && self.top_layer_rect().is_some_and(|rect| rect.contains(at))
            }
            None => self.docked_side().is_some_and(|rect| rect.contains(at)),
        };
        if !over || self.diff.is_none() {
            return false;
        }
        self.shift_diff(Shift::Wheel(right));
        true
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Receiver;

    use ratatui::crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    use super::*;
    use crate::app::transcript::ChatLine;
    use crate::keys::KeySet::{self, Emacs, Regular, Vim};
    use crate::sample::Tone;
    use crate::source::{Change, ChangeKind, Intent, Prefs, Update};
    use crate::testing::{connected, drain, find, kinds, line, press, right_pane, screen};

    const LONG: &str = "let total = items.iter().map(|item| item.price * item.count).sum::<u64>(); // the tail end";

    /// A 132 by 36 app whose focused right pane shows an added file with one `LONG` line.
    fn showing(set: KeySet) -> (App, Receiver<Intent>) {
        showing_line(set, LONG)
    }

    /// The same, its one line `text`.
    fn showing_line(set: KeySet, text: &str) -> (App, Receiver<Intent>) {
        let (mut app, intents) = connected(set, 132, 36);
        app.tabs[0].session = Some("s1".to_string());
        let kind = ChangeKind::Add;
        let change = Change::new("t1".into(), "long.rs".into(), kind, format!("{text}\n"));
        let edit = ChatLine {
            change: Some(change),
            ..line("  ✓ edit  long.rs", Tone::Label)
        };
        app.apply(Update::Opened {
            session: "s1".to_string(),
            name: None,
            lines: vec![edit],
        });
        app.show_file(0);
        app.focus_pane(Pane::Sidebar);
        (app, intents)
    }

    fn mouse(app: &mut App, kind: MouseEventKind, (column, row): (u16, u16), shift: bool) {
        let modifiers = if shift {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        };
        app.handle(Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers,
        }));
    }

    fn side(app: &App) -> Rect {
        app.docked_side().expect("the docked right panel")
    }

    #[test]
    fn a_long_diff_line_scrolls_sideways_in_every_key_set() {
        let sets = [
            (Regular, "right", "left"),
            (Vim, "right", "left"),
            (Emacs, "ctrl-x <", "ctrl-x >"),
        ];
        for (set, right, left) in sets {
            let (mut app, _intents) = showing(set);
            assert!(find(&right_pane(&app), "+let total").is_some(), "{set:?}");
            assert!(find(&right_pane(&app), "tail end").is_none(), "{set:?}");
            press(&mut app, right);
            assert!(app.diff_x > 0, "{set:?}");
            let shown = right_pane(&app);
            assert!(find(&shown, "+‹").is_some(), "{set:?}: {shown:#?}");
            assert!(
                find(&shown, "long.rs").is_some(),
                "the heading stays: {shown:#?}"
            );
            press(&mut app, "end");
            assert!(find(&right_pane(&app), "tail end").is_some(), "{set:?}");
            press(&mut app, &format!("{left} home"));
            assert_eq!(app.diff_x, 0, "{set:?}");
            assert!(app.tabs[0].input.is_empty(), "{set:?}: nothing typed");
        }
    }

    #[test]
    fn a_new_file_opens_at_its_first_column() {
        let (mut app, _intents) = showing(Regular);
        press(&mut app, "end");
        assert!(app.diff_x > 0);
        app.show_file(0);
        assert_eq!(app.diff_x, 0);
    }

    #[test]
    fn arrows_move_the_message_box_cursor_while_the_box_has_the_keys() {
        let (mut app, _intents) = showing(Regular);
        app.focus_pane(Pane::Agent);
        press(&mut app, "a b left");
        assert_eq!(app.diff_x, 0);
        assert_eq!(app.tabs[0].input.text(), "ab");
        press(&mut app, "c");
        assert_eq!(app.tabs[0].input.text(), "acb");
    }

    #[test]
    fn a_sideways_wheel_or_shift_wheel_over_the_diff_scrolls_it() {
        let (mut app, _intents) = showing(Regular);
        let rect = side(&app);
        let over = (rect.x + 4, rect.y + 8);
        mouse(&mut app, MouseEventKind::ScrollRight, over, false);
        assert_eq!(app.diff_x, WHEEL_COLUMNS);
        mouse(&mut app, MouseEventKind::ScrollDown, over, true);
        assert_eq!(app.diff_x, 2 * WHEEL_COLUMNS);
        mouse(&mut app, MouseEventKind::ScrollLeft, over, false);
        assert_eq!(app.diff_x, WHEEL_COLUMNS);
        mouse(&mut app, MouseEventKind::ScrollLeft, (10, 8), false);
        assert_eq!(app.diff_x, WHEEL_COLUMNS, "off the panel");
    }

    #[test]
    fn z_expands_the_right_pane_across_the_window_and_back() {
        for (set, back) in [(Regular, "z"), (Vim, "z"), (Emacs, "z"), (Vim, "esc esc")] {
            let (mut app, _intents) = showing(set);
            let docked = side(&app).width;
            press(&mut app, "z");
            assert_eq!(kinds(&app), [LayerKind::Sidebar], "{set:?}");
            let bottom = screen(&app)[35].clone();
            assert!(
                !bottom.contains('▎'),
                "{set:?}: the docked pane is not drawn under it"
            );
            let rect = app.top_layer_rect().expect("the expanded pane");
            assert_eq!(rect.width, 132 - 4, "{set:?}");
            let (room, _) = app.diff_reach().expect("the diff");
            assert!(room > usize::from(docked), "{set:?}");
            assert!(find(&screen(&app), "tail end").is_some(), "{set:?}");
            press(&mut app, back);
            assert!(app.layers.is_empty(), "{set:?} {back}");
            assert_eq!(app.focus, Pane::Sidebar, "{set:?}");
            assert!(app.tabs[0].input.is_empty(), "{set:?}: nothing typed");
        }
    }

    #[test]
    fn in_vim_h_and_l_scroll_the_expanded_pane_and_move_focus_while_docked() {
        let wider = LONG.repeat(3);
        let (mut app, _intents) = showing_line(Vim, &wider);
        press(&mut app, "l");
        assert_eq!(
            (app.diff_x, app.focus),
            (0, Pane::Sidebar),
            "docked: no pane to its right"
        );
        press(&mut app, "z l l");
        assert!(app.diff_x > 0);
        assert!(
            screen(&app)[34].contains("h l sideways"),
            "{}",
            screen(&app)[34]
        );
        press(&mut app, "h h");
        assert_eq!(app.diff_x, 0);
        assert_eq!(kinds(&app), [LayerKind::Sidebar], "still expanded");
        press(&mut app, "z h");
        assert!(app.layers.is_empty());
        assert_eq!(app.focus, Pane::Agent, "docked again, h moves left");
        // In regular and emacs a layer reads h and l as nothing, and the box is not typed into.
        for set in [Regular, Emacs] {
            let (mut app, _intents) = showing_line(set, &wider);
            press(&mut app, "z l");
            assert_eq!(app.diff_x, 0, "{set:?}");
            assert!(app.tabs[0].input.is_empty(), "{set:?}");
        }
    }

    #[test]
    fn the_expanded_pane_stays_through_a_resize() {
        let (mut app, _intents) = showing(Regular);
        press(&mut app, "z");
        app.handle(Event::Resize(150, 40));
        assert_eq!(kinds(&app), [LayerKind::Sidebar]);
        assert_eq!(app.top_layer_rect().map(|rect| rect.width), Some(150 - 4));
    }

    #[test]
    fn the_narrow_popup_expands_and_shrinks_back() {
        let (mut app, _intents) = showing(Vim);
        app.handle(Event::Resize(100, 30));
        app.focus_pane(Pane::Agent);
        app.push_layer(LayerKind::Sidebar);
        let popup = app.top_layer_rect().expect("the popup");
        press(&mut app, "z");
        assert_eq!(app.top_layer_rect().map(|rect| rect.width), Some(100 - 4));
        press(&mut app, "z");
        assert_eq!(app.top_layer_rect(), Some(popup));
    }

    #[test]
    fn angle_brackets_resize_the_docked_pane_and_the_width_is_kept() {
        for set in [Regular, Vim, Emacs] {
            let (mut app, intents) = showing(set);
            drain(&intents);
            let before = side(&app).width;
            press(&mut app, "> >");
            assert_eq!(side(&app).width, before + 2 * SIDE_STEP, "{set:?}");
            press(&mut app, "<");
            assert_eq!(side(&app).width, before + SIDE_STEP, "{set:?}");
            let saved = drain(&intents);
            let Some(Intent::SavePrefs(Prefs { side: Some(_), .. })) = saved.last() else {
                panic!("{set:?}: {saved:?}");
            };
            press(&mut app, "=");
            assert_eq!(side(&app).width, before, "{set:?}");
            assert_eq!(app.side, None, "{set:?}");
            assert!(app.tabs[0].input.is_empty(), "{set:?}: nothing typed");
        }
    }

    #[test]
    fn a_widened_pane_leaves_the_conversation_its_columns() {
        let (mut app, _intents) = showing(Regular);
        press(&mut app, &"> ".repeat(60));
        assert_eq!(side(&app).width, 132 / 5 * 3, "three fifths at most");
        let agent = app.panes().expect("panes").agent;
        assert!(agent.width >= crate::layout::CONVERSATION_MIN_W);
        press(&mut app, &"< ".repeat(60));
        assert_eq!(side(&app).width, crate::layout::SIDE_MIN_W);
    }

    #[test]
    fn dragging_the_gap_before_the_pane_resizes_it_and_keeps_the_width() {
        let (mut app, intents) = showing(Regular);
        drain(&intents);
        let rect = side(&app);
        let grab = (rect.x - 1, 10);
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            grab,
            false,
        );
        let to = (grab.0 - 10, 12);
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), to, false);
        assert_eq!(side(&app).x, rect.x - 10);
        assert!(drain(&intents).is_empty(), "saved once, on release");
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), to, false);
        assert_eq!(side(&app).width, rect.width + 10);
        assert!(matches!(
            drain(&intents).as_slice(),
            [Intent::SavePrefs(Prefs { side: Some(_), .. })]
        ));
        assert!(app.selection.is_none());
    }

    #[test]
    fn a_search_match_past_the_edge_scrolls_into_view() {
        let (mut app, _intents) = showing(Vim);
        press(&mut app, "/ t a i l enter");
        assert!(app.diff_x > 0);
        assert!(find(&right_pane(&app), "tail end").is_some());
    }

    #[test]
    fn the_status_row_names_the_panels_keys() {
        let (mut app, _intents) = showing(Regular);
        let status = |app: &App| screen(app)[34].clone();
        assert!(status(&app).contains("← → sideways"), "{}", status(&app));
        assert!(status(&app).contains("z expand"));
        assert!(status(&app).contains("< > width"));
        press(&mut app, "z");
        assert!(status(&app).contains("z restore"), "{}", status(&app));
    }
}
