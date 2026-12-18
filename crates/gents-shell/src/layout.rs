use ratatui::layout::{Margin, Rect};

use crate::keys::KeySet;
use crate::sample::{key_rows, MenuId, View};

pub const MIN_W: u16 = 40;
pub const KEYS_FULL_W: u16 = 84;
pub const MIN_H: u16 = 16;
pub const RAIL_W: u16 = 7;
pub const EDGE: u16 = 2;
pub const SIDEBAR_W: u16 = 26;
pub const GUTTER: u16 = 2;
pub const PAD_X: u16 = 2;
pub const PAD_Y: u16 = 1;
pub const SIDEBAR_DOCK_W: u16 = 110;
pub const HEADER_FULL_W: u16 = 100;
pub const NARROW_W: u16 = 60;
pub const SHORT_H: u16 = 20;
const DOCK_W: u16 = 90;
const WIDE_W: u16 = 120;
/// The docked right panel is never narrower, unless the conversation would get less than
/// `CONVERSATION_MIN_W`.
pub const SIDE_MIN_W: u16 = 24;
/// Columns the conversation keeps beside a widened right panel.
pub const CONVERSATION_MIN_W: u16 = 40;
/// Columns `<` and `>` narrow or widen the docked right panel by.
pub const SIDE_STEP: u16 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wanted {
    pub sessions: bool,
    pub sidebar: bool,
    /// The docked right panel's share of the window in thousandths; its default without one.
    pub side: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Right {
    None,
    Rail(Rect),
    Sidebar(Rect),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Panes {
    pub sessions: Option<Rect>,
    pub agent: Rect,
    pub right: Right,
    pub status: Rect,
}

impl Panes {
    /// Where layers float: above the status row, inside the screen's blank edges.
    pub fn above_status(&self, width: u16) -> Rect {
        Rect::new(EDGE, 1, width - 2 * EDGE, self.status.y - 1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    TooSmall,
    Shell(Panes),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerKind {
    Jump,
    Picker,
    Menu(MenuId),
    Keys,
    Sessions,
    Sidebar,
    Setup,
    Form,
}

pub fn sessions_can_dock(width: u16) -> bool {
    width >= SIDEBAR_DOCK_W
}

pub fn sidebar_can_dock(width: u16) -> bool {
    width >= WIDE_W
}

fn sidebar_width(width: u16) -> u16 {
    ((26 * u32::from(width) + 50) / 100) as u16
}

/// The docked right panel's width in a window `width` wide whose conversation starts on `left`:
/// `share` thousandths of the window, else 26%. Never past three fifths of the window or past
/// what leaves the conversation `CONVERSATION_MIN_W`, and never under `SIDE_MIN_W` while that
/// fits.
pub fn side_width(width: u16, left: u16, share: Option<u16>) -> u16 {
    let wanted = match share {
        Some(share) => ((u32::from(share) * u32::from(width) + 500) / 1000) as u16,
        None => sidebar_width(width),
    };
    let room = width.saturating_sub(left + CONVERSATION_MIN_W + GUTTER);
    let most = (width / 5 * 3).min(room);
    wanted.min(most).max(SIDE_MIN_W.min(most))
}

/// The share of a window `width` wide that a docked right panel `columns` wide takes, in
/// thousandths.
pub fn side_share(width: u16, columns: u16) -> u16 {
    ((u32::from(columns) * 1000 + u32::from(width) / 2) / u32::from(width.max(1))) as u16
}

/// Full-height side lists; between them the conversation column, a status row near its foot and
/// blank rows above and below.
pub fn layout(width: u16, height: u16, wanted: Wanted) -> Screen {
    if width < MIN_W || height < MIN_H {
        return Screen::TooSmall;
    }
    let pane = |x, w| Rect::new(x, 0, w, height);
    let sessions = (wanted.sessions && sessions_can_dock(width)).then(|| pane(0, SIDEBAR_W));
    let left = sessions.map_or(EDGE, |rect| rect.right() + GUTTER);
    let right = if !wanted.sidebar || width < DOCK_W {
        Right::None
    } else if sidebar_can_dock(width) {
        let w = side_width(width, left, wanted.side);
        Right::Sidebar(pane(width - w, w))
    } else {
        Right::Rail(pane(width - RAIL_W, RAIL_W))
    };
    let right_x = match right {
        Right::None => width - EDGE,
        Right::Rail(rect) | Right::Sidebar(rect) => rect.x - GUTTER,
    };
    let column = |y, h| Rect::new(left, y, right_x - left, h);
    Screen::Shell(Panes {
        sessions,
        agent: column(1, height - 3),
        right,
        status: column(height - 2, 1),
    })
}

/// A block's inside, within its padding.
pub fn inside(rect: Rect) -> Rect {
    rect.inner(Margin::new(PAD_X, PAD_Y))
}

/// A titled block's inside, below its title and the blank row after it.
pub fn titled_area(rect: Rect) -> Rect {
    let area = inside(rect);
    let top = 2.min(area.height);
    Rect {
        y: area.y + top,
        height: area.height - top,
        ..area
    }
}

/// The sessions list's rows above its mailbox's, which take a row per item under a blank row and
/// the mailbox's label, at most two fifths of the list, and nothing with no items.
pub fn left_boxes(pane: Rect, lines: usize) -> (Rect, Rect) {
    let most = (usize::from(pane.height) * 2 / 5).max(3);
    let height = match lines {
        0 => 0,
        lines => (lines + 2).min(most).min(usize::from(pane.height)) as u16,
    };
    let sessions = Rect {
        height: pane.height - height,
        ..pane
    };
    let top = 2.min(height);
    let mailbox = Rect {
        y: sessions.bottom() + top,
        height: height - top,
        ..pane
    };
    (sessions, mailbox)
}

/// Its text two columns in, under the header and a blank row. No rows tall when the rows under it
/// take the pane.
pub fn conversation_area(pane: Rect) -> Rect {
    Rect::new(
        pane.x + 2,
        pane.y + 2,
        pane.width - 4,
        pane.height.saturating_sub(6),
    )
}

/// Above the message box, and below the header however many rows there are.
pub fn running_area(pane: Rect, rows: u16) -> Rect {
    let bottom = pane.y + pane.height - 4;
    let top = bottom.saturating_sub(rows).max(pane.y + 2);
    Rect::new(pane.x + 2, top, pane.width - 4, bottom - top)
}

/// The panel's inside, below its title and the Diff view's scope line, each with a blank row after.
pub fn sidebar_rows_area(pane: Rect, view: View) -> Rect {
    let inner = titled_area(pane);
    let top = (2 * u16::from(view == View::Diff)).min(inner.height);
    Rect {
        y: inner.y + top,
        height: inner.height - top,
        ..inner
    }
}

/// Under the title, its blank row and the key set's name.
pub fn keys_rows_area(rect: Rect) -> Rect {
    let area = inside(rect);
    Rect {
        y: area.y + 3,
        height: area.height - 5,
        ..area
    }
}

fn size_of(kind: LayerKind, on_top: bool) -> (u16, u16) {
    match kind {
        LayerKind::Jump if on_top => (72, 21),
        LayerKind::Jump => (40, 17),
        LayerKind::Picker => (66, 18),
        LayerKind::Menu(MenuId::NodeSettings) => (50, 26),
        LayerKind::Menu(MenuId::Nodes | MenuId::Sharing) => (76, 22),
        // As wide as a form, so the desktop's empty copy and footers fit.
        LayerKind::Menu(
            MenuId::Skills
            | MenuId::Triggers
            | MenuId::Schedules
            | MenuId::EventSources
            | MenuId::RemoteTools
            | MenuId::AllowedFolders
            | MenuId::UxPlugins
            | MenuId::Packs
            | MenuId::Profiles
            | MenuId::More
            | MenuId::Ask
            | MenuId::General
            | MenuId::Themes
            | MenuId::Developer
            | MenuId::Experimental,
        ) => (76, 22),
        LayerKind::Menu(_) => (50, 15),
        LayerKind::Keys => (KEYS_FULL_W, keys_height()),
        LayerKind::Sessions => (36, 15),
        LayerKind::Sidebar => (40, 20),
        LayerKind::Setup => (72, 20),
        LayerKind::Form => (76, 30),
    }
}

/// The longest key set's rows and the 7 rows `keys_rows_area` keeps around them.
fn keys_height() -> u16 {
    let sets = [KeySet::Regular, KeySet::Vim, KeySet::Emacs];
    let rows = sets
        .iter()
        .map(|&set| key_rows(set).len())
        .max()
        .unwrap_or_default();
    rows as u16 + 7
}

/// Each step of depth moves by (4, 2), and a window too small for that keeps the layer inside it.
/// A layer is wide enough for its `widest` row inside its padding.
pub fn layer_rect(kind: LayerKind, area: Rect, depth: u16, on_top: bool, widest: u16) -> Rect {
    let (want_w, want_h) = size_of(kind, on_top);
    let want_w = want_w.max(widest.saturating_add(2 * PAD_X));
    // Four rows short of the terminal, which is one more than `area`.
    let want_h = match kind {
        LayerKind::Form => want_h.min(area.height.saturating_sub(1)),
        _ => want_h,
    };
    let (w, h) = (want_w.min(area.width), want_h.min(area.height));
    let center_x = area.x + (area.width - w) / 2;
    let center_y = ((area.bottom() - h) / 2).min(5);
    let (x, y) = match kind {
        LayerKind::Sessions => (3, 2),
        LayerKind::Picker | LayerKind::Setup | LayerKind::Form => {
            (center_x.saturating_sub(1), center_y + 2)
        }
        LayerKind::Menu(_) => (center_x + 11, center_y + 3),
        LayerKind::Jump if !on_top => (center_x.saturating_sub(20), center_y.saturating_sub(1)),
        _ => (center_x, center_y),
    };
    Rect {
        x: x.saturating_add(depth.saturating_mul(4)),
        y: y.saturating_add(depth.saturating_mul(2)),
        width: w,
        height: h,
    }
    .clamp(area)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: Wanted = Wanted {
        sessions: true,
        sidebar: true,
        side: None,
    };
    const NO_SIDEBAR: Wanted = Wanted {
        sessions: true,
        sidebar: false,
        side: None,
    };
    const NO_SESSIONS: Wanted = Wanted {
        sessions: false,
        sidebar: true,
        side: None,
    };

    #[test]
    fn a_resized_right_panel_keeps_its_bounds() {
        // The default stays 26% at every docking width.
        for width in [120, 132, 200] {
            assert_eq!(side_width(width, 28, None), sidebar_width(width));
        }
        // Beside the sessions list at 120 the conversation keeps its 40 columns.
        assert_eq!(side_width(120, 28, Some(900)), 120 - 28 - 40 - GUTTER);
        // Without it, three fifths of the window.
        assert_eq!(side_width(200, EDGE, Some(900)), 120);
        assert_eq!(side_width(132, 28, Some(10)), SIDE_MIN_W);
        assert_eq!(side_share(132, 66), 500);
        let Screen::Shell(panes) = layout(
            132,
            36,
            Wanted {
                side: Some(500),
                ..ON
            },
        ) else {
            panic!("132x36 fits");
        };
        // Half the window would leave the conversation beside the sessions list 36 columns.
        assert_eq!(panes.right, Right::Sidebar(Rect::new(70, 0, 62, 36)));
        assert_eq!(panes.agent.width, CONVERSATION_MIN_W);
        assert_eq!(panes.agent.right() + GUTTER, 70);
    }

    enum Side {
        Nothing,
        Rail(u16),
        Sidebar(u16),
    }

    /// Side lists take every row at the screen's edges; the conversation column, `(x, width)`,
    /// takes the rows from 1 above the status row and a blank row, and the last row is blank.
    fn check(
        width: u16,
        height: u16,
        wanted: Wanted,
        sessions: bool,
        column: (u16, u16),
        side: Side,
    ) {
        let Screen::Shell(panes) = layout(width, height, wanted) else {
            panic!("{width}x{height} should fit");
        };
        let right = match side {
            Side::Nothing => Right::None,
            Side::Rail(w) => Right::Rail(Rect::new(width - w, 0, w, height)),
            Side::Sidebar(w) => Right::Sidebar(Rect::new(width - w, 0, w, height)),
        };
        let (x, w) = column;
        assert_eq!(
            panes.sessions,
            sessions.then(|| Rect::new(0, 0, 26, height))
        );
        assert_eq!(panes.agent, Rect::new(x, 1, w, height - 3));
        assert_eq!(panes.right, right);
        assert_eq!(panes.status, Rect::new(x, height - 2, w, 1));
    }

    #[test]
    fn docks_at_the_boundaries() {
        check(120, 30, ON, true, (28, 59), Side::Sidebar(31));
        check(119, 30, ON, true, (28, 82), Side::Rail(7));
        check(110, 30, ON, true, (28, 73), Side::Rail(7));
        check(109, 30, ON, false, (2, 98), Side::Rail(7));
        check(90, 30, ON, false, (2, 79), Side::Rail(7));
        check(89, 30, ON, false, (2, 85), Side::Nothing);
        assert!(matches!(layout(40, 16, ON), Screen::Shell(_)));
        assert!(matches!(layout(39, 16, ON), Screen::TooSmall));
        assert!(matches!(layout(40, 15, ON), Screen::TooSmall));
        assert!(!sessions_can_dock(109) && sessions_can_dock(110));
        assert!(!sidebar_can_dock(119) && sidebar_can_dock(120));
    }

    #[test]
    fn follows_what_is_wanted() {
        check(132, 36, NO_SIDEBAR, true, (28, 102), Side::Nothing);
        check(132, 36, NO_SESSIONS, false, (2, 94), Side::Sidebar(34));
        check(112, 30, NO_SIDEBAR, true, (28, 82), Side::Nothing);
        check(104, 30, NO_SESSIONS, false, (2, 93), Side::Rail(7));
    }

    #[test]
    fn the_mailbox_takes_a_row_per_item_up_to_two_fifths() {
        let pane = Rect::new(0, 0, 28, 35);
        assert_eq!(
            left_boxes(pane, 0),
            (Rect::new(0, 0, 28, 35), Rect::new(0, 35, 28, 0))
        );
        assert_eq!(
            left_boxes(pane, 2),
            (Rect::new(0, 0, 28, 31), Rect::new(0, 33, 28, 2))
        );
        assert_eq!(
            left_boxes(pane, 50),
            (Rect::new(0, 0, 28, 21), Rect::new(0, 23, 28, 12))
        );
    }

    #[test]
    fn the_widest_window_does_not_overflow() {
        assert!(matches!(layout(u16::MAX, u16::MAX, ON), Screen::Shell(_)));
    }

    const KINDS: [LayerKind; 9] = [
        LayerKind::Jump,
        LayerKind::Picker,
        LayerKind::Menu(MenuId::Accounts),
        LayerKind::Menu(MenuId::Skills),
        LayerKind::Keys,
        LayerKind::Sessions,
        LayerKind::Sidebar,
        LayerKind::Setup,
        LayerKind::Form,
    ];

    #[test]
    fn every_layer_fits_every_size_and_depth() {
        for (w, h) in [(60, 16), (70, 24), (104, 30), (132, 36), (168, 48)] {
            let area = Rect::new(0, 0, w, h - 1);
            for depth in (0..20).chain([u16::MAX]) {
                for kind in KINDS {
                    for on_top in [true, false] {
                        let r = layer_rect(kind, area, depth, on_top, 0);
                        assert_eq!(r.intersection(area), r, "{kind:?} {w}x{h} {depth}");
                        assert!(r.width > 0 && r.height > 0);
                    }
                }
            }
        }
    }

    #[test]
    fn a_layer_steps_with_depth_and_fits_a_short_window() {
        let area = Rect::new(0, 0, 132, 35);
        let accounts = LayerKind::Menu(MenuId::Accounts);
        let (top, under) = (
            layer_rect(accounts, area, 0, true, 0),
            layer_rect(accounts, area, 1, true, 0),
        );
        assert_eq!((under.x, under.y), (top.x + 4, top.y + 2));
        let short = Rect::new(EDGE, 1, 128, 22);
        assert_eq!(layer_rect(LayerKind::Form, short, 0, true, 0).height, 21);
        let small = Rect::new(0, 0, 60, 15);
        assert_eq!(layer_rect(LayerKind::Keys, small, 0, true, 0), small);
    }

    #[test]
    fn a_section_menu_is_as_wide_as_a_form() {
        let area = Rect::new(0, 0, 132, 35);
        for id in [
            MenuId::Skills,
            MenuId::AllowedFolders,
            MenuId::Packs,
            MenuId::More,
        ] {
            let rect = layer_rect(LayerKind::Menu(id), area, 0, true, 0);
            assert_eq!(rect, Rect::new(39, 8, 76, 22), "{id:?}");
        }
        let tasks = layer_rect(LayerKind::Menu(MenuId::Tasks), area, 0, true, 0);
        assert_eq!((tasks.width, tasks.height), (50, 15));
    }

    #[test]
    fn keys_table_has_room_for_every_row_when_the_layer_is_full_size() {
        let full = layer_rect(LayerKind::Keys, Rect::new(0, 0, 168, 47), 0, true, 0);
        let rows = keys_rows_area(full);
        for set in [KeySet::Regular, KeySet::Vim, KeySet::Emacs] {
            let keys = crate::sample::key_rows(set);
            assert!(keys.len() <= usize::from(rows.height), "{set:?}");
        }
    }
}
