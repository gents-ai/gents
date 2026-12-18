use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::Event;

use super::spinner::SPIN;
use super::theme::{self, Theme};
use super::FOCUS_BAR;
use crate::app::layers::LayerKind;
use crate::app::transcript::{sample_chat, ChatLine, Tool, ToolState};
use crate::app::{App, Pane};
use crate::keys::KeySet::{Emacs, Regular, Vim};
use crate::layout::{layout, sidebar_can_dock, Screen};
use crate::sample::{MenuId, Opens, RunState, Running, Tone, View};
use crate::source::{
    Answer, Context, Doc, FormRef, Intent, ItemSession, JobEnd, MailboxEntry, Prompt, ShellEnd,
    Update,
};
use crate::testing::{
    buffer, connected, entry, find, line, press, request_of, rows, screen, sent, type_text,
    with_mailbox, with_right_pane, with_sample_session,
};

/// Each side of each breakpoint: the sessions list's, the header's, the narrow drops' and the
/// short layout's.
const SIZES: [(u16, u16); 8] = [
    (132, 36),
    (109, 36),
    (99, 24),
    (80, 24),
    (80, 19),
    (60, 16),
    (59, 24),
    (40, 16),
];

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
        request: None,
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
    let long = "stable, once the nightly soak is green and the notes are reviewed";
    question.apply(Update::Prompts {
        session: "s1".to_string(),
        prompts: vec![Prompt {
            answer: Answer::Choose {
                options: vec![long.to_string(), "beta".to_string()],
                multi_select: false,
                free_text: true,
                skip: false,
            },
            ..entry("q", "ask").prompt
        }],
    });
    let beside = |view, diff| {
        let mut app = with_right_pane(sample(Regular));
        app.set_view(view);
        app.diff = diff;
        app.jobs[1].ended = Some(JobEnd::Done);
        app
    };
    // The right pane has the focus only where it docks.
    let focused_beside = || {
        let mut app = beside(View::Diff, Some(0));
        if sidebar_can_dock(w) {
            app.focus = Pane::Sidebar;
        }
        app
    };
    let worker = |name: &str, state, session: &str| Running {
        name: name.to_string(),
        job: format!("{name} job"),
        status: "working".to_string(),
        state,
        opens: Opens::Agent(session.to_string()),
    };
    let folded = || {
        let (mut app, _intents) = connected(Regular, w, h);
        app.tabs[0].session = Some("s1".to_string());
        app.apply(Update::Running {
            session: "s1".to_string(),
            rows: vec![
                worker("researcher", RunState::Working, "c1"),
                worker("triage", RunState::Done, "c2"),
                worker("scout", RunState::Failed, "c3"),
                worker("auditor", RunState::Done, "c4"),
            ],
        });
        app
    };
    let (mut unsent, sends) = connected(Regular, w, h);
    unsent.agents = crate::sample::agents();
    type_text(&mut unsent, "hi");
    press(&mut unsent, "enter");
    unsent.apply(Update::StartFailed {
        tab: unsent.tabs[0].id,
        message: "refused".to_string(),
        request: Some(request_of(&sent(&sends))),
    });
    let mut pasted = sample(Regular);
    pasted.handle(Event::Paste("a\nb\nc\nd\ne\nf".to_string()));
    let mut form = sample(Regular);
    form.open_form(FormRef::Edit(Doc::Schedule, "nightly".to_string()));
    let command = |end: Option<ShellEnd>| {
        let (mut app, intents) = connected(Regular, w, h);
        press(&mut app, "!");
        type_text(&mut app, "cargo test -p gents-shell");
        press(&mut app, "enter");
        let id = sent(&intents)
            .into_iter()
            .find_map(|intent| match intent {
                Intent::RunShell { id, .. } => Some(id),
                _ => None,
            })
            .expect("a run");
        let lines: String = (0..24).map(|n| format!("test case_{n} ... ok\n")).collect();
        app.apply(Update::ShellOutput {
            id,
            bytes: lines.into_bytes(),
        });
        app.tick(Instant::now() + Duration::from_secs(12));
        if let Some(end) = end {
            app.apply(Update::ShellEnded {
                id,
                cwd: Some("/work/tree".to_string()),
                end,
                duration_ms: 1_200,
            });
        }
        app
    };
    let mut pinned = App::new(Regular, w, h);
    let message = "Group the sign-in commands under one parent.";
    let mut lines = vec![line(message, Tone::You), line("", Tone::Plain)];
    lines.extend((0..40).map(|n| line(&format!("reply {n}"), Tone::Reply)));
    pinned.tabs[pinned.active].lines = lines;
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
        ("a session waiting on you", waiting_on(sample(Regular))),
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
        (
            "theme menu, another theme selected",
            pressed(layered(LayerKind::Menu(Themes)), "down"),
        ),
        (
            "keys menu, another set selected",
            pressed(layered(LayerKind::Menu(KeySets)), "down"),
        ),
        ("a finished job", beside(View::Workflows, None)),
        ("a finished background agent", beside(View::Agents, None)),
        ("a file's diff by turn", beside(View::Diff, Some(0))),
        ("a diff scrolled sideways", {
            let mut app = focused_beside();
            app.diff_x = 6;
            app
        }),
        ("the right pane expanded", pressed(focused_beside(), "z")),
        ("a widened right pane", {
            let mut app = beside(View::Diff, Some(0));
            app.side = Some(450);
            app
        }),
        ("schedule form", form),
        ("pasted text in the box", pasted),
        ("unsent message", unsent),
        ("pinned message", pinned),
        ("finished workers folded in the strip", folded()),
        (
            "the box in shell mode",
            pressed(App::new(Regular, w, h), "!"),
        ),
        ("vim's box in shell mode", pressed(App::new(Vim, w, h), "!")),
        ("a running command", command(None)),
        (
            "a finished command with its badge in the box",
            command(Some(ShellEnd::Exited(Some(1)))),
        ),
        (
            "a failed worker's menu",
            pressed(folded(), "ctrl-up up enter"),
        ),
        ("the finished menu", pressed(folded(), "ctrl-up enter")),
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

/// Rule 3: a cell drawn in brand is the focus bar, an open session's `•`, a `›` and the label after
/// it on its row, a spinner, Thinking, or a focused list's label. The first that is not, if any.
fn brand_misused(buf: &Buffer) -> Option<(u16, u16)> {
    let area = buf.area;
    let brand = |x: u16, y: u16| buf[(x, y)].fg == theme::BRAND;
    let symbol = |x: u16, y: u16| buf[(x, y)].symbol();
    let run = |x: u16, y: u16| {
        let start = (area.left()..=x).rev().take_while(|&x| brand(x, y)).last();
        let end = (x..area.right()).take_while(|&x| brand(x, y)).last();
        let cells = start.unwrap_or(x)..=end.unwrap_or(x);
        (
            cells.clone().map(|x| symbol(x, y)).collect::<String>(),
            cells,
        )
    };
    let allowed = |x: u16, y: u16| {
        let (text, cells) = run(x, y);
        let after_chevron = (*cells.start()..x).any(|x| symbol(x, y) == "›");
        let label = text.trim();
        let listed =
            label.chars().any(char::is_uppercase) && !label.chars().any(char::is_lowercase);
        let spins = symbol(x, y).chars().all(|c| SPIN.contains(&c));
        let thinking = text.contains("Thinking");
        [FOCUS_BAR, "•", "›"].contains(&symbol(x, y))
            || spins
            || after_chevron
            || listed
            || thinking
    };
    (area.top()..area.bottom())
        .flat_map(|y| (area.left()..area.right()).map(move |x| (x, y)))
        .find(|&(x, y)| brand(x, y) && symbol(x, y) != " " && !allowed(x, y))
}

#[test]
fn brand_only_marks_interaction() {
    for size in SIZES {
        for (name, app) in screens(size) {
            let buf = buffer(&app);
            let misused =
                brand_misused(&buf).map(|(x, y)| (x, y, rows(&buf)[usize::from(y)].clone()));
            assert_eq!(misused, None, "{name} {size:?}");
        }
    }
}

/// `app` with a mailbox item from the sample's `pack registry login` session.
fn waiting_on(mut app: App) -> App {
    app.mailbox.push(MailboxEntry {
        opens: Some(ItemSession {
            root: "pack registry login".to_string(),
            agent: "Engineer".to_string(),
            child: None,
        }),
        ..entry("w", "gate")
    });
    app
}

/// The screen called `name` at `size`.
fn named(name: &str, size: (u16, u16)) -> App {
    let shown = screens(size).into_iter().find(|(shown, _)| shown == name);
    shown.expect(name).1
}

#[test]
fn a_waiting_session_joins_the_header_without_the_list() {
    let app = waiting_on(with_sample_session(App::new(Regular, 109, 36)));
    let (s, buf) = (screen(&app), buffer(&app));
    let note = "! pack registry login needs you";
    let (row, column) = find(&s, note).expect(note);
    assert_eq!(row, 1, "in the header");
    for x in column..column + note.chars().count() as u16 {
        assert_eq!(buf[(x, row)].fg, theme::WARN, "column {x}");
    }
    let docked = waiting_on(with_sample_session(App::new(Regular, 110, 36)));
    assert!(
        !screen(&docked)[1].contains("needs you"),
        "the list shows it"
    );
}

#[test]
fn below_100_the_header_drops_agent_and_context() {
    let header = |width| {
        let mut app = with_sample_session(App::new(Regular, width, 24));
        app.tabs[0].context = Some(Context {
            used: 24_000,
            window: 200_000,
            threshold: 150_000,
        });
        screen(&app)[1].clone()
    };
    let full = header(100);
    assert!(
        full.contains("with Engineer") && full.contains("12%"),
        "{full}"
    );
    let short = header(99);
    assert!(
        !short.contains("with Engineer") && !short.contains('%'),
        "{short}"
    );
    assert!(
        short.contains("cli ux") && short.contains("sonnet 5.5"),
        "{short}"
    );
}

#[test]
fn below_60_the_header_drops_the_model_and_shortens_waiting() {
    let header = |width| {
        let app = waiting_on(with_sample_session(App::new(Regular, width, 24)));
        screen(&app)[1].clone()
    };
    let full = header(60);
    assert!(
        full.contains("sonnet") && full.contains("! pack registry login needs you"),
        "{full}"
    );
    let narrow = header(59);
    assert!(!narrow.contains("sonnet"), "{narrow}");
    assert!(
        narrow.contains("cli ux") && narrow.contains("! 1 needs you"),
        "{narrow}"
    );
}

#[test]
fn at_60_the_model_gives_way_to_a_new_sessions_name() {
    let app = waiting_on(App::new(Regular, 60, 24));
    let agent = app
        .agents
        .iter()
        .find(|agent| agent.id == app.tabs[0].agent_id);
    assert_eq!(
        agent.and_then(|agent| agent.model.as_deref()),
        Some("sonnet 5.5")
    );
    let header = screen(&app)[1].clone();
    assert!(
        header.contains("New session") && header.contains("! pack registry login needs you"),
        "{header}"
    );
    assert!(!header.contains("sonnet"), "{header}");
}

#[test]
fn below_60_rows_and_panels_drop_details() {
    let key = MailboxEntry {
        prompt: Prompt {
            answer: Answer::Document {
                collection: "Plan".to_string(),
                key: "bae-0042".to_string(),
            },
            ..entry("i1", "ask").prompt
        },
        ..entry("i1", "ask")
    };
    let opened = |width| {
        let mut app = with_mailbox(Regular, (width, 24), vec![key.clone()]).0;
        press(&mut app, "ctrl-y enter");
        screen(&app)
    };
    let full = opened(60);
    assert!(
        find(&full, "i1 title  Engineer · flaky").is_some(),
        "{full:#?}"
    );
    assert!(find(&full, "bae-0042").is_some(), "{full:#?}");
    let narrow = opened(59);
    assert!(
        find(&narrow, "i1 title  flaky recovery test").is_some(),
        "{narrow:#?}"
    );
    assert!(find(&narrow, "1 copy the key").is_some(), "{narrow:#?}");
    assert!(find(&narrow, "bae-0042").is_none(), "{narrow:#?}");

    let mut agents = with_sample_session(App::new(Regular, 59, 24));
    agents.tabs[0].prompts.clear();
    let s = screen(&agents);
    let (row, _) = find(&s, "⣾ Reviewer").expect("an agent row");
    assert!(!s[usize::from(row)].contains("auth grouping"), "{s:#?}");

    let tools = |size| screen(&named("running tool", size));
    assert!(tools((60, 24))
        .iter()
        .any(|row| row.contains("12s  esc stop")));
    for (size, end) in [((59, 24), "--all-targets   12s"), ((40, 16), "…  12s")] {
        let s = tools(size);
        let (row, _) = find(&s, "12s").expect("the timed tool");
        let shown = s[usize::from(row)].trim_end();
        assert!(shown.ends_with(end), "{size:?}: {shown}");
    }
}

#[test]
fn below_60_the_status_row_keeps_two_keys_and_help() {
    let status = |app: &App| screen(app)[usize::from(app.size.1 - 2)].trim().to_string();
    let full = status(&App::new(Regular, 60, 24));
    assert!(
        full.starts_with("enter send   tab agent   ctrl-p jump") && full.ends_with("sample data"),
        "{full}"
    );
    assert_eq!(
        status(&App::new(Regular, 59, 24)),
        "enter send   tab agent   ? keys"
    );
    let mut vim = App::new(Vim, 40, 16);
    press(&mut vim, "esc");
    assert_eq!(status(&vim), "NORMAL   i type   ? keys");
    assert_eq!(
        status(&App::new(Emacs, 59, 24)),
        "tab agent   ctrl-x o next pane   ctrl-x ? keys"
    );
}

#[test]
fn below_20_rows_a_panel_takes_the_box_place() {
    let mut app = with_sample_session(App::new(Regular, 80, 19));
    let (s, buf) = (screen(&app), buffer(&app));
    assert_eq!(find(&s, "> Message"), None, "{s:#?}");
    let (choice, column) = find(&s, "› 1 allow").expect("the gate's choice");
    assert_eq!(
        choice, 14,
        "the panel ends a blank row above the status row"
    );
    assert_eq!(buf[(column - 2, 15)].symbol(), FOCUS_BAR);
    assert_eq!(buf[(column - 2, 16)].symbol(), " ");
    assert!(
        find(&s, "Reviewer").is_some_and(|(row, _)| row < choice),
        "{s:#?}"
    );

    press(&mut app, "esc");
    let (s, buf) = (screen(&app), buffer(&app));
    assert_eq!(
        find(&s, "> Message Engineer").map(|(row, _)| row),
        Some(15),
        "{s:#?}"
    );
    for y in [14, 16] {
        assert_ne!(buf[(4, y)].bg, theme::FIELD, "no padding row at {y}");
    }
}

#[test]
fn never_dropped_at_40_by_16() {
    let app = waiting_on(with_sample_session(App::new(Regular, 40, 16)));
    let (s, buf) = (screen(&app), buffer(&app));
    let header = &s[1];
    assert!(
        header.contains("cli ux") && header.contains("! 1 needs you"),
        "{header}"
    );
    assert_eq!(focus_bars(&buf), 1);
    assert!(find(&s, "› 1 allow").is_some(), "{s:#?}");
}
