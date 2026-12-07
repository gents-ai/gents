use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;

use super::theme;
use crate::app::layers::LayerKind;
use crate::app::{App, Mode};
use crate::jump::Group;
use crate::keys::KeySet;
use crate::sample::{Tone, View};
use crate::source::Connection;

fn right(connection: &Connection, branch: Option<&str>, width: u16) -> String {
    match (connection, branch) {
        (Connection::Sample, _) => "sample data ".to_string(),
        (Connection::Connecting, _) => "connecting ".to_string(),
        (Connection::Ready, Some(branch)) if width >= 80 => {
            format!("runtime ready · {branch} ")
        }
        (Connection::Ready, _) => "runtime ready ".to_string(),
        (Connection::NoAgent(_), _) => "no agent ready ".to_string(),
        (Connection::Lost(_), _) => "runtime lost ".to_string(),
    }
}

fn layer_hints(kind: LayerKind, set: KeySet) -> &'static str {
    match (kind, set) {
        (LayerKind::Jump, _) => "type to filter tabs, sessions, agents, menus and commands",
        (LayerKind::Picker, _) => "each tab keeps its own agent, side by side",
        (LayerKind::Setup, _) => "a provider, its connection and a model make one backend",
        (LayerKind::Form, _) => "shift-tab back a field · enter on an action runs it",
        (LayerKind::Menu(_), KeySet::Regular) => "esc back one layer · alt-o cycles layers",
        (LayerKind::Menu(_), KeySet::Vim) => "esc back one layer · ctrl-w h/j/k/l cycles layers",
        (LayerKind::Menu(_), KeySet::Emacs) => "ctrl-g back one layer · ctrl-x o cycles layers",
        (LayerKind::Keys, KeySet::Regular) => "up/down scroll · esc close",
        (LayerKind::Keys, KeySet::Vim) => "j/k scroll · esc close",
        (LayerKind::Keys, KeySet::Emacs) => "ctrl-n/ctrl-p scroll · ctrl-g close",
        (LayerKind::Sessions | LayerKind::Sidebar, KeySet::Regular) => {
            "esc close · up/down move · enter open"
        }
        (LayerKind::Sessions | LayerKind::Sidebar, KeySet::Vim) => {
            "esc close · j/k move · enter open"
        }
        (LayerKind::Sessions | LayerKind::Sidebar, KeySet::Emacs) => {
            "ctrl-g close · ctrl-n/ctrl-p move · enter open"
        }
    }
}

fn hints(app: &App) -> &'static str {
    match app.layers.last() {
        Some(top)
            if top.kind == LayerKind::Sidebar
                && matches!(app.view, View::Subagent | View::Mailbox) =>
        {
            return match app.keymap.set() {
                KeySet::Regular => "esc close · up/down scroll · pgup/pgdn page",
                KeySet::Vim => "esc close · j/k scroll · pgup/pgdn page",
                KeySet::Emacs => "ctrl-g close · ctrl-n/ctrl-p scroll · pgup/pgdn page",
            };
        }
        Some(top) if top.only == Some(Group::Sessions) => return "type to filter sessions",
        Some(top) => return layer_hints(top.kind, app.keymap.set()),
        None => {}
    }
    if let Some(search) = &app.search {
        return match (app.keymap.set(), search.committed) {
            (KeySet::Regular, _) => "down next · up previous · enter keep · esc cancel",
            (KeySet::Vim, false) => "enter keep · esc cancel",
            (KeySet::Vim, true) => "n next · N previous · esc clear",
            (KeySet::Emacs, _) => "ctrl-s next · ctrl-r previous · enter end · ctrl-g cancel",
        };
    }
    if app.in_running() {
        return match app.keymap.set() {
            KeySet::Regular => "enter open · up/down move · esc back",
            KeySet::Vim => "enter open · j/k move · esc back",
            KeySet::Emacs => "enter open · ctrl-n/ctrl-p move · ctrl-g back",
        };
    }
    if app.slash.is_some() {
        return match app.keymap.set() {
            KeySet::Regular => "tab complete · enter run · esc close",
            KeySet::Vim => "/ at the start of a message opens commands · esc closes the list",
            KeySet::Emacs => "tab complete · enter run · ctrl-g close",
        };
    }
    match (app.keymap.set(), app.mode) {
        (KeySet::Regular, _) => "ctrl-o sessions · ctrl-p jump · ? keys",
        (KeySet::Vim, Mode::Input) => "esc normal mode · / commands · enter send",
        (KeySet::Vim, Mode::Normal) => "h/l move · [ ] sidebars · : jump · ? keys",
        (KeySet::Emacs, _) => "ctrl-x o next pane · ctrl-x x jump · ctrl-x ? keys",
    }
}

/// Drops whole hints from the end, because a key cut in half reads as another key.
fn whole_hints(mut text: &str, room: usize) -> &str {
    while Span::raw(text).width() > room {
        let Some((kept, _)) = text.rsplit_once(" · ") else {
            break;
        };
        text = kept;
    }
    text
}

struct Bar<'a> {
    chip: String,
    hints_x: u16,
    room: usize,
    text: &'a str,
    /// Absent when a message takes the whole row.
    right: Option<(u16, String)>,
    node_width: u16,
}

fn bar(app: &App, area: Rect) -> Bar<'_> {
    let chip = format!(" {} ", app.chip());
    let hints_x = area.x + chip.len() as u16 + 1;
    let available = usize::from(area.right().saturating_sub(hints_x));
    let status = right(&app.connection, app.branch.as_deref(), area.width);
    let status = match app.voice {
        Some(voice) => format!("voice: {} · {status}", voice.label()),
        None => status,
    };
    let status_width = Span::raw(&status).width();
    let name_room = available.saturating_sub(status_width + 3);
    let name = app
        .node
        .as_ref()
        .filter(|_| name_room > 0)
        .map(|node| crate::app::transcript::clip(&node.name, name_room))
        .unwrap_or_default();
    let node_width = Span::raw(&name).width() as u16;
    let right = if name.is_empty() {
        status
    } else {
        format!("{name} · {status}")
    };
    let right_x = area
        .right()
        .saturating_sub(Span::raw(&right).width() as u16)
        .max(hints_x);
    let room = right_x.saturating_sub(hints_x + 1) as usize;
    let lost = match &app.connection {
        Connection::Lost(message) | Connection::NoAgent(message) => Some(message.as_str()),
        _ => None,
    };
    let message = app.keymap.pending().or(app.notice.as_deref()).or(lost);
    let wide = message.is_some_and(|message| Span::raw(message).width() > room);
    let room = if wide {
        area.right().saturating_sub(hints_x) as usize
    } else {
        room
    };
    Bar {
        text: message.unwrap_or_else(|| whole_hints(hints(app), room)),
        chip,
        hints_x,
        room,
        right: (!wide).then_some((right_x, right)),
        node_width,
    }
}

pub fn draw(app: &App, area: Rect, buf: &mut Buffer) {
    let bar = bar(app, area);
    let chip_style = Style::new().fg(theme::CHIP_FG).bg(theme::ACCENT);
    buf.set_string(area.x, area.y, &bar.chip, chip_style);
    let label = theme::tone(Tone::Label);
    buf.set_stringn(bar.hints_x, area.y, bar.text, bar.room, label);
    if let Some((x, right)) = &bar.right {
        buf.set_string(*x, area.y, right, theme::tone(Tone::Accent));
    }
}

/// Whether column `x` of the status row shows the node's name, which leads the right side.
pub fn node_at(app: &App, area: Rect, x: u16) -> bool {
    let bar = bar(app, area);
    bar.right
        .is_some_and(|(start, _)| (start..start.saturating_add(bar.node_width)).contains(&x))
}

#[cfg(test)]
mod tests {
    use crate::app::App;
    use crate::keys::KeySet::Vim;
    use crate::source::{Connection, Update};
    use crate::testing::{find, screen};

    #[test]
    fn the_status_bar_shows_the_connection() {
        for (width, height) in [(132, 36), (60, 16)] {
            let last = height - 1;
            let at = |text: &str| Some((last, width - text.len() as u16 - 1));
            assert_eq!(
                find(&screen(&App::new(Vim, width, height)), "sample data"),
                at("sample data")
            );

            let (mut app, _receiver) = crate::testing::connected(Vim, width, height);
            assert_eq!(find(&screen(&app), "connecting"), at("connecting"));
            app.apply(Update::Connection(Connection::Ready));
            let s = screen(&app);
            assert_eq!(find(&s, "runtime ready"), at("runtime ready"));
            assert!(s[usize::from(last)].contains("esc normal mode"), "{width}");

            let lost = "check gents status";
            app.apply(Update::Connection(Connection::Lost(lost.to_string())));
            let s = screen(&app);
            assert_eq!(find(&s, "runtime lost"), at("runtime lost"));
            assert_eq!(find(&s, lost).map(|(row, _)| row), Some(last), "{width}");
            assert!(!s[usize::from(last)].contains("esc normal mode"), "{width}");

            app.apply(Update::Notice("a notice".to_string()));
            assert!(find(&screen(&app), "a notice").is_some(), "{width}");
        }
    }

    #[test]
    fn the_status_bar_shows_the_branch_from_80_columns() {
        let ready = |width, height| {
            let (mut app, _receiver) = crate::testing::connected(Vim, width, height);
            app.apply(Update::Connection(Connection::Ready));
            app.apply(Update::Branch("main".to_string()));
            app
        };
        let text = "runtime ready · main";
        let s = screen(&ready(132, 36));
        assert_eq!(
            find(&s, text),
            Some((35, 132 - text.chars().count() as u16 - 1))
        );
        let s = screen(&ready(79, 24));
        assert!(find(&s, "runtime ready").is_some());
        assert!(find(&s, "· main").is_none());

        let mut app = ready(132, 36);
        app.apply(Update::Connection(Connection::Lost("gone".to_string())));
        let s = screen(&app);
        assert!(find(&s, "runtime lost").is_some());
        assert!(find(&s, "· main").is_none());

        assert!(find(&screen(&App::new(Vim, 132, 36)), "· main").is_none());
    }

    #[test]
    fn the_status_bar_names_the_node() {
        let studio = crate::source::NodeRef {
            did: "did:key:studio".to_string(),
            name: "studio".to_string(),
            local: true,
        };
        let on_studio = |width, height| {
            let (mut app, receiver) = crate::testing::connected(Vim, width, height);
            app.apply(Update::Node(studio.clone()));
            (app, receiver)
        };
        let (mut app, _receiver) = on_studio(132, 36);
        assert!(find(&screen(&app), "studio · connecting").is_some());
        app.apply(Update::Connection(Connection::Ready));
        app.apply(Update::Branch("main".to_string()));
        let text = "studio · runtime ready · main";
        assert_eq!(
            find(&screen(&app), text),
            Some((35, 132 - text.chars().count() as u16 - 1))
        );
        app.apply(Update::Connection(Connection::Lost("gone".to_string())));
        assert!(find(&screen(&app), "studio · runtime lost").is_some());

        let (mut narrow, _receiver) = on_studio(80, 24);
        narrow.node.as_mut().unwrap().name = "界".repeat(81);
        narrow.apply(Update::Connection(Connection::Ready));
        let last = &screen(&narrow)[23];
        assert!(last.contains("… · runtime ready"), "{last}");
        assert!(last.contains(narrow.chip()), "{last}");

        let (mut app, _receiver) = on_studio(79, 24);
        app.apply(Update::Connection(Connection::Ready));
        app.apply(Update::Branch("main".to_string()));
        let s = screen(&app);
        assert!(find(&s, "studio · runtime ready").is_some());
        assert!(find(&s, "· main").is_none());
    }
}
