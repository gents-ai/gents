use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use super::theme;
use crate::app::layers::LayerKind;
use crate::app::prompt::{choices, several};
use crate::app::{App, Mode, Pane};
use crate::jump::Group;
use crate::keys::{in_key_set, KeyCtx, KeySet};
use crate::layout::NARROW_W;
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

/// A key, spelled as `in_key_set` spells it, and what it does; a key left empty leaves the
/// words alone.
type Hint = (&'static str, &'static str);

/// Keys that choose among `n` options, from one to nine.
const CHOICES: [&str; 9] = ["1", "1-2", "1-3", "1-4", "1-5", "1-6", "1-7", "1-8", "1-9"];

fn moves(set: KeySet) -> &'static str {
    match set {
        KeySet::Regular => "up/down",
        KeySet::Vim => "j/k",
        KeySet::Emacs => "ctrl-n/ctrl-p",
    }
}

/// The key that opens the jump bar from the conversation in `mode`.
pub(crate) fn jump(set: KeySet, mode: Mode) -> &'static str {
    match (set, mode) {
        (KeySet::Vim, Mode::Normal) => ":",
        (KeySet::Emacs, _) => "alt-x",
        _ => "ctrl-p",
    }
}

fn layer_hints(kind: LayerKind, set: KeySet) -> Vec<Hint> {
    let cycle = match set {
        KeySet::Regular => "F6",
        KeySet::Vim => "ctrl-w h/j/k/l",
        KeySet::Emacs => "ctrl-x o",
    };
    match kind {
        LayerKind::Jump => vec![("", "type to filter sessions, agents, menus and commands")],
        LayerKind::Picker => vec![("", "each session keeps its own agent, side by side")],
        LayerKind::Setup => vec![(
            "",
            "a provider, its connection and a model make one backend",
        )],
        LayerKind::Form => vec![
            ("shift-tab", "back a field"),
            ("enter", "on an action runs it"),
        ],
        LayerKind::Menu(_) => vec![("esc", "back one layer"), (cycle, "cycles layers")],
        LayerKind::Keys => vec![(moves(set), "scroll"), ("esc", "close")],
        LayerKind::Sessions | LayerKind::Sidebar => {
            vec![("esc", "close"), (moves(set), "move"), ("enter", "open")]
        }
    }
}

/// The keys of the panel whose choices have them: its choices, then the shown item's own keys,
/// then what esc does. Every key types an answer in words, so it then takes no digit, `o` or `d`.
fn panel_hints(app: &App) -> Vec<Hint> {
    let Some(prompt) = app.answered() else {
        return Vec::new();
    };
    let shown = choices(prompt);
    let keys = CHOICES[shown.len().min(CHOICES.len()) - 1];
    let letters = app.ctx() == KeyCtx::Panel;
    let mut hints = match shown.as_slice() {
        _ if !letters => vec![("", "type your answer")],
        [(_, word)] => vec![(keys, *word)],
        _ if several(prompt) => vec![(keys, "pick"), ("enter", "send")],
        _ => vec![(keys, "choose")],
    };
    if app.d_reads_diff() && letters {
        hints.push(("d", "full diff"));
    }
    match app.shown_entry().filter(|_| app.item_has_keys()) {
        Some(_) => {
            if app.item_opens() && letters {
                hints.push(("o", "open session"));
            }
            if app.mailbox.len() > 1 {
                hints.push(("] [", "next, previous"));
            }
        }
        None if app.focus == Pane::Panel => {
            if letters && app.d_dismisses() {
                hints.push(("d", "dismiss"));
            }
            hints.push(("esc", "back"));
            return hints;
        }
        None if app.d_dismisses() && letters => hints.push(("d", "dismiss")),
        None => {}
    }
    hints.push(("esc", "close"));
    hints
}

/// The right pane's keys while it shows a diff or is expanded: `layer` when it is a layer.
fn side_hints(app: &App, layer: bool) -> Vec<Hint> {
    let mut hints = Vec::new();
    if app.diff.is_some() {
        let set = app.keymap.set();
        hints.push((moves(set), "scroll"));
        let vim_layer = layer && set == KeySet::Vim;
        hints.push((if vim_layer { "h l" } else { "← →" }, "sideways"));
    }
    hints.push(("z", if app.expanded { "restore" } else { "expand" }));
    if !layer {
        hints.push(("< >", "width"));
    }
    hints.push(("esc", if app.diff.is_some() { "files" } else { "close" }));
    hints
}

fn hints(app: &App) -> Vec<Hint> {
    let set = app.keymap.set();
    match app.layers.last() {
        Some(top) if top.kind == LayerKind::Sidebar && app.view == View::Subagent => {
            let answer = app.answered().filter(|_| app.layer_answers());
            let accept = answer.and_then(|prompt| choices(prompt).first().map(|&(_, word)| word));
            let mut hints: Vec<Hint> = accept.map(|word| ("1/enter", word)).into_iter().collect();
            if app.d_reads_diff() {
                hints.push(("d", "full diff"));
            }
            hints.extend([
                ("esc", "close"),
                (moves(set), "scroll"),
                ("pgup/pgdn", "page"),
            ]);
            return hints;
        }
        Some(top) if top.kind == LayerKind::Sidebar && (app.expanded || app.diff.is_some()) => {
            return side_hints(app, true);
        }
        None if app.focus == Pane::Sidebar && app.diff.is_some() && app.search.is_none() => {
            return side_hints(app, false);
        }
        Some(top) if top.only == Some(Group::Sessions) => {
            return vec![("", "type to filter sessions")];
        }
        Some(top) if app.listed_entry().is_none() => return layer_hints(top.kind, set),
        _ => {}
    }
    if let Some(search) = &app.search {
        return match (set, search.committed) {
            (KeySet::Regular, _) => {
                vec![
                    ("enter", "next"),
                    ("shift-enter", "previous"),
                    ("esc", "close"),
                ]
            }
            (KeySet::Vim, false) => vec![("enter", "keep"), ("esc", "close")],
            (KeySet::Vim, true) => vec![("n N", "next, previous"), ("esc", "close")],
            (KeySet::Emacs, _) => {
                vec![
                    ("enter", "keep"),
                    ("ctrl-s / ctrl-r", "next, previous"),
                    ("esc", "close"),
                ]
            }
        };
    }
    if app.in_running() {
        let selected = app.tabs[app.active].selected_row();
        let enter = selected.map_or("open", |row| row.enter_hint());
        return vec![("enter", enter), (moves(set), "move"), ("esc", "back")];
    }
    if app.slash.is_some() {
        return vec![("tab", "complete"), ("enter", "run"), ("esc", "close")];
    }
    if app.choices_have_keys() {
        return panel_hints(app);
    }
    if let Some(entry) = app.listed_entry() {
        let mut hints = vec![(moves(set), "move"), ("enter", "answer")];
        if entry.opens.is_some() {
            hints.push(("o", "open session"));
        }
        hints.push(("esc", "back"));
        return hints;
    }
    if app.in_shell() && app.ctx() == KeyCtx::Input {
        return shell_hints(app);
    }
    let (mut hints, stop) = match (set, app.mode) {
        (KeySet::Regular, _) if app.switches_agent() => {
            let mut hints = vec![
                ("enter", "send"),
                ("tab", "agent"),
                (jump(set, app.mode), "jump"),
            ];
            if !app.sessions.is_empty() {
                hints.push(("ctrl-b", "sessions"));
            }
            hints.push(("?", "keys"));
            (hints, Some("esc"))
        }
        (KeySet::Regular, _) => (
            vec![
                (jump(set, app.mode), "jump"),
                ("ctrl-o", "sessions"),
                ("F6", "next pane"),
                ("?", "keys"),
            ],
            Some("esc"),
        ),
        (KeySet::Vim, Mode::Normal) => (
            vec![
                ("i", "type"),
                ("j k", "scroll"),
                ("/", "search"),
                ("?", "keys"),
            ],
            Some("s"),
        ),
        (KeySet::Vim, Mode::Input) => (
            vec![
                ("esc", "normal"),
                ("enter", "send"),
                (jump(set, app.mode), "jump"),
            ],
            None,
        ),
        (KeySet::Emacs, _) => (
            vec![
                ("ctrl-x o", "next pane"),
                (jump(set, app.mode), "jump"),
                ("ctrl-x ?", "keys"),
            ],
            Some("esc"),
        ),
    };
    if app.switches_agent() {
        match (set, app.mode) {
            (KeySet::Vim, Mode::Input) => hints.insert(2, ("tab", "agent")),
            (KeySet::Emacs, _) => hints.insert(0, ("tab", "agent")),
            _ => {}
        }
    }
    let stops = match stop {
        Some("esc") => app.esc_stops(),
        _ => app.turn_runs(),
    };
    if let Some(stop) = stop.filter(|_| stops) {
        hints.insert(0, (stop, "stop"));
    }
    if app.ctx() == KeyCtx::Input && app.enters_shell() && app.focus == Pane::Agent {
        hints.push(("!", "shell"));
    }
    hints
}

/// The box runs a command: enter runs it, and esc on an empty one leaves, after ctrl-c, which
/// stops the commands still running.
fn shell_hints(app: &App) -> Vec<Hint> {
    let tab = &app.tabs[app.active];
    let empty = tab.input.is_empty();
    let mut hints = vec![("enter", "run")];
    match (empty, app.keymap.set()) {
        (true, _) => hints.push(("esc", "leave")),
        (false, KeySet::Vim) => hints.push(("esc", "normal")),
        (false, _) => {}
    }
    if empty && tab.shell_running() {
        hints.insert(0, ("ctrl-c", "stop"));
    }
    hints
}

/// How wide `hints` draw, three spaces apart.
fn hints_width(hints: &[(String, &str)]) -> usize {
    let widths = hints.iter().map(|(key, action)| match key.is_empty() {
        true => Span::raw(*action).width(),
        false => Span::raw(key.as_str()).width() + 1 + Span::raw(*action).width(),
    });
    widths.sum::<usize>() + 3 * hints.len().saturating_sub(1)
}

/// Drops whole hints from the end, because a key cut in half reads as another key.
fn whole_hints(mut hints: Vec<(String, &'static str)>, room: usize) -> Vec<(String, &'static str)> {
    while hints.len() > 1 && hints_width(&hints) > room {
        hints.pop();
    }
    hints
}

/// A narrow window's hints: the first two, then the keys overlay's, kept as the others drop.
fn narrow_hints(
    mut hints: Vec<(String, &'static str)>,
    room: usize,
) -> Vec<(String, &'static str)> {
    let help = hints
        .iter()
        .skip(2)
        .find(|(_, action)| *action == "keys")
        .cloned();
    hints.truncate(2);
    let Some(help) = help else {
        return whole_hints(hints, room);
    };
    let help_width = hints_width(std::slice::from_ref(&help)) + 3;
    let mut hints = whole_hints(hints, room.saturating_sub(help_width));
    hints.push(help);
    hints
}

struct Bar<'a> {
    /// Vim's mode, which leads the row.
    mode: Option<&'static str>,
    hints_x: u16,
    room: usize,
    /// What takes the hints' place.
    message: Option<&'a str>,
    hints: Vec<(String, &'static str)>,
    /// Absent in a narrow window, and when a message takes the whole row.
    right: Option<(u16, String)>,
    node_width: u16,
}

fn bar(app: &App, area: Rect) -> Bar<'_> {
    let set = app.keymap.set();
    let mode = match (set, app.ctx()) {
        (KeySet::Vim, KeyCtx::Normal) => Some("NORMAL"),
        (KeySet::Vim, KeyCtx::Input) => Some("INSERT"),
        _ => None,
    };
    let hints_x = area.x + mode.map_or(0, |mode| mode.len() as u16 + 3);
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
    let narrow = app.size.0 < NARROW_W;
    let wide = narrow || message.is_some_and(|message| Span::raw(message).width() > room);
    let room = if wide {
        area.right().saturating_sub(hints_x) as usize
    } else {
        room
    };
    let spelled = hints(app)
        .into_iter()
        .map(|(key, action)| (in_key_set(set, key), action));
    let hints = match narrow {
        true => narrow_hints(spelled.collect(), room),
        false => whole_hints(spelled.collect(), room),
    };
    Bar {
        mode,
        hints_x,
        room,
        message,
        hints,
        right: (!wide).then_some((right_x, right)),
        node_width,
    }
}

pub fn draw(app: &App, area: Rect, buf: &mut Buffer) {
    let bar = bar(app, area);
    if let Some(mode) = bar.mode {
        let bold = Style::new().fg(theme::DEFAULT).add_modifier(Modifier::BOLD);
        buf.set_string(area.x, area.y, mode, bold);
    }
    let (key, words) = (
        Style::new().fg(theme::DEFAULT),
        Style::new().fg(theme::SUBTLE),
    );
    let end = bar.hints_x.saturating_add(bar.room as u16);
    let mut x = bar.hints_x;
    let mut write = |text: &str, style| {
        let room = usize::from(end.saturating_sub(x));
        x = buf.set_stringn(x, area.y, text, room, style).0;
    };
    match bar.message {
        Some(message) => write(message, words),
        None => {
            for (at, (k, action)) in bar.hints.iter().enumerate() {
                if at > 0 {
                    write("   ", words);
                }
                if !k.is_empty() {
                    write(k, key);
                    write(" ", words);
                }
                write(action, words);
            }
        }
    }
    if let Some((x, right)) = &bar.right {
        buf.set_string(*x, area.y, right, theme::tone(Tone::Label));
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
            let last = height - 2;
            let at = |text: &str| Some((last, width - text.len() as u16 - 3));
            assert_eq!(
                find(&screen(&App::new(Vim, width, height)), "sample data"),
                at("sample data")
            );

            let (mut app, _receiver) = crate::testing::connected(Vim, width, height);
            assert_eq!(find(&screen(&app), "connecting"), at("connecting"));
            app.apply(Update::Connection(Connection::Ready));
            let s = screen(&app);
            assert_eq!(find(&s, "runtime ready"), at("runtime ready"));
            assert!(s[usize::from(last)].contains("esc normal"), "{width}");

            let lost = "check gents status";
            app.apply(Update::Connection(Connection::Lost(lost.to_string())));
            let s = screen(&app);
            assert_eq!(find(&s, "runtime lost"), at("runtime lost"));
            assert_eq!(find(&s, lost).map(|(row, _)| row), Some(last), "{width}");
            assert!(!s[usize::from(last)].contains("esc normal"), "{width}");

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
            Some((34, 132 - text.chars().count() as u16 - 3))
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
            Some((34, 132 - text.chars().count() as u16 - 3))
        );
        app.apply(Update::Connection(Connection::Lost("gone".to_string())));
        assert!(find(&screen(&app), "studio · runtime lost").is_some());

        let (mut narrow, _receiver) = on_studio(80, 24);
        narrow.node.as_mut().unwrap().name = "界".repeat(81);
        narrow.apply(Update::Connection(Connection::Ready));
        let last = &screen(&narrow)[22];
        assert!(last.contains("… · runtime ready"), "{last}");
        assert!(last.contains("INSERT"), "{last}");

        let (mut app, _receiver) = on_studio(79, 24);
        app.apply(Update::Connection(Connection::Ready));
        app.apply(Update::Branch("main".to_string()));
        let s = screen(&app);
        assert!(find(&s, "studio · runtime ready").is_some());
        assert!(find(&s, "· main").is_none());
    }
}
