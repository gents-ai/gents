use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;

use super::theme::{self, Theme};
use super::FOCUS_BAR;
use crate::app::layers::LayerKind;
use crate::app::transcript::{sample_chat, ChatLine, Tool, ToolState};
use crate::app::App;
use crate::keys::KeySet::{Emacs, Regular, Vim};
use crate::layout::{layout, Screen};
use crate::sample::{MenuId, Tone};
use crate::source::{Answer, Prompt, Update};
use crate::testing::{
    buffer, connected, entry, press, rows, type_text, with_mailbox, with_right_pane,
    with_sample_session,
};

const SIZES: [(u16, u16); 4] = [(132, 36), (80, 24), (60, 16), (40, 16)];

pub(super) const MENUS: [MenuId; 27] = {
    use MenuId::*;
    [
        Accounts,
        Agents,
        Tools,
        Tasks,
        Status,
        NodeSettings,
        AppSettings,
        Workflows,
        Skills,
        Triggers,
        Schedules,
        EventSources,
        RemoteTools,
        AllowedFolders,
        UxPlugins,
        Packs,
        Profiles,
        Usage,
        Nodes,
        Sharing,
        More,
        Ask,
        General,
        KeySets,
        Themes,
        Developer,
        Experimental,
    ]
};

fn screens(size: (u16, u16)) -> Vec<(String, App)> {
    use MenuId::*;
    // Exhaustive, so a new menu stops compiling until it joins `MENUS`.
    let _listed = |id: MenuId| match id {
        Accounts | Agents | Tools | Tasks | Status | NodeSettings | AppSettings | Workflows
        | Skills | Triggers | Schedules | EventSources | RemoteTools | AllowedFolders
        | UxPlugins | Packs | Profiles | Usage | Nodes | Sharing | More | Ask | General
        | KeySets | Themes | Developer | Experimental => {}
    };
    let (w, h) = size;
    let sample = |set| with_sample_session(App::new(set, w, h));
    let pressed = |mut app: App, keys: &str| {
        press(&mut app, keys);
        app
    };
    let layered = |kind| {
        let mut app = sample(Regular);
        app.push_layer(kind);
        app
    };
    let mut table = sample(Regular);
    table.tabs[table.active].lines.push(ChatLine {
        text: "| file | change |\n|---|---|\n| args.rs | `+3 -3` |\n\n```rust\nmod auth;\n```"
            .to_string(),
        tone: Tone::Reply,
        item: None,
        change: None,
        under: None,
        tool: None,
    });
    let mut search = pressed(sample(Vim), "esc /");
    type_text(&mut search, "probes");
    let mut drafted = sample(Regular);
    type_text(&mut drafted, "hel");
    let (mut running, _intents) = connected(Regular, w, h);
    running.tabs[0].session = Some("s1".to_string());
    running.apply(Update::Turn {
        session: "s1".to_string(),
        turn: "t1".to_string(),
    });
    let since = Instant::now();
    let tool = Tool {
        verb: "run".to_string(),
        subject: "cargo test -p gents-cli --all-targets".to_string(),
        state: ToolState::Running,
        since: Some(since),
        reason: None,
    };
    running.tabs[0].lines = [sample_chat(), vec![tool.line(None)]].concat();
    running.tick(since + Duration::from_secs(12));
    let waiting = || vec![entry("a", "gate"), entry("b", "ask")];
    let (mut question, _asked) = connected(Vim, w, h);
    question.tabs[0].session = Some("s1".to_string());
    question.apply(Update::Prompts {
        session: "s1".to_string(),
        prompts: vec![Prompt {
            answer: Answer::Choose {
                options: vec!["stable".to_string(), "beta".to_string()],
                multi_select: false,
                free_text: true,
                skip: false,
            },
            ..entry("q", "ask").prompt
        }],
    });
    let mut screens = vec![
        (
            "mailbox list",
            pressed(with_mailbox(Vim, (w, h), waiting()).0, "esc g m"),
        ),
        (
            "opened mailbox item",
            pressed(with_mailbox(Vim, (w, h), waiting()).0, "esc g m enter"),
        ),
        ("focused question", question),
        ("first run", {
            let mut app = App::new(Regular, w, h);
            app.sessions.clear();
            app.mailbox.clear();
            app
        }),
        ("regular start", App::new(Regular, w, h)),
        ("vim start", App::new(Vim, w, h)),
        ("emacs start", App::new(Emacs, w, h)),
        ("sample session, its gate focused", sample(Regular)),
        ("gate waiting behind a draft", drafted),
        ("reply table and code block", table),
        ("running tool", running),
        ("jump bar", layered(LayerKind::Jump)),
        ("picker", layered(LayerKind::Picker)),
        ("keys overlay", layered(LayerKind::Keys)),
        ("session switcher", pressed(sample(Vim), "esc g s")),
        ("search open", search),
        (
            "sessions list focused",
            pressed(sample(Vim), "esc ctrl-w h"),
        ),
        (
            "right panel focused",
            pressed(with_right_pane(sample(Vim)), "esc ctrl-w l"),
        ),
    ]
    .into_iter()
    .map(|(name, app)| (name.to_string(), app))
    .collect::<Vec<_>>();
    let menus = MENUS.map(|id| (format!("{id:?} menu"), layered(LayerKind::Menu(id))));
    screens.extend(menus);
    screens
}

fn focus_bars(buf: &Buffer) -> usize {
    let area = buf.area;
    let bar = |x, y| buf[(x, y)].symbol() == FOCUS_BAR && buf[(x, y)].fg == theme::BRAND;
    let cells =
        (area.top()..area.bottom()).flat_map(|y| (area.left()..area.right()).map(move |x| (x, y)));
    cells
        .filter(|&(x, y)| bar(x, y) && (y == area.top() || !bar(x, y - 1)))
        .count()
}

#[test]
fn no_box_drawing_anywhere() {
    for size in SIZES {
        for (name, app) in screens(size) {
            let buf = buffer(&app);
            let boxed = |ch: char| ('\u{2500}'..='\u{257f}').contains(&ch);
            assert!(
                buf.content().iter().all(|c| !c.symbol().chars().any(boxed)),
                "{name} {size:?}"
            );
        }
    }
}

#[test]
fn every_screen_has_exactly_one_focus_bar() {
    for size in SIZES {
        for (name, app) in screens(size) {
            assert_eq!(focus_bars(&buffer(&app)), 1, "{name} {size:?}");
        }
    }
}

#[test]
fn the_edges_stay_blank() {
    for (w, h) in SIZES {
        for (name, app) in screens((w, h)) {
            let buf = buffer(&app);
            let columns = (0..h).flat_map(|y| [0, 1, w - 2, w - 1].map(|x| (x, y)));
            let rows = (0..w).flat_map(|x| [0, h - 1].map(|y| (x, y)));
            for (x, y) in columns.chain(rows) {
                assert_eq!(buf[(x, y)].symbol(), " ", "{name} {w}x{h} at {x},{y}");
            }
        }
    }
}

#[test]
fn blocks_start_on_column_28_beside_the_sessions_list() {
    let size = (132, 36);
    for (name, app) in screens(size) {
        let Screen::Shell(panes) = layout(size.0, size.1, app.wanted()) else {
            panic!("{size:?} fits");
        };
        if panes.sessions.is_none() || !app.layers.is_empty() {
            continue;
        }
        let buf = buffer(&app);
        let agent = panes.agent;
        let tinted = |x, y| matches!(buf[(x, y)].bg, theme::FIELD | theme::CODE);
        for y in agent.top()..agent.bottom() {
            let mut x = agent.left();
            while x < agent.right() {
                if !tinted(x, y) {
                    x += 1;
                    continue;
                }
                let start = x;
                while x < agent.right() && tinted(x, y) {
                    x += 1;
                }
                assert!(
                    start == agent.left() || x == agent.right(),
                    "{name}: row {y} tinted from {start} to {x}"
                );
            }
        }
    }
}

/// The General and Themes menus show the theme setting: only the rows whose text names it may
/// change with it.
#[test]
fn drawing_does_not_read_the_theme() {
    for (name, mut app) in screens((132, 36)) {
        let top = app.layers.last().map(|top| top.kind);
        let setting = matches!(top, Some(LayerKind::Menu(MenuId::General | MenuId::Themes)));
        app.theme = Theme::Dark;
        let dark = buffer(&app);
        app.theme = Theme::Light;
        let light = buffer(&app);
        let (dark_rows, light_rows) = (rows(&dark), rows(&light));
        let names_it = |y: u16| setting && dark_rows[usize::from(y)] != light_rows[usize::from(y)];
        let differs = (0..dark.content().len())
            .map(|at| dark.pos_of(at))
            .find(|&(x, y)| dark[(x, y)] != light[(x, y)] && !names_it(y));
        assert_eq!(differs, None, "{name}");
    }
}

#[test]
fn no_screen_shows_a_mode_chip() {
    for size in SIZES {
        for (name, app) in screens(size) {
            for row in rows(&buffer(&app)) {
                let chip = ["INPUT", "EMACS", "MENU", "JUMP"]
                    .into_iter()
                    .find(|chip| row.split_whitespace().any(|word| word == *chip));
                assert_eq!(chip, None, "{name} {size:?}: {row}");
            }
        }
    }
}
