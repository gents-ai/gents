use std::ops::Range;

use ratatui::crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

use super::marks;
use crate::app::transcript::{ChatLine, Tool, ToolState};
use crate::app::App;
use crate::draw::theme::{self, Theme, Token};
use crate::keys::KeySet::Vim;
use crate::sample::{Tone, View};
use crate::source::{Change, ChangeKind, Connection, Intent, Update};
use crate::testing::{
    connected, line, numbered, press, resolved, right_pane, sent, type_text, unpinned_rows,
};

const PR: &str = "https://github.com/gents-ai/gents/pull/5535";
const ISSUE: &str = "https://github.com/gents-ai/gents/issues/5535";
const THEMES: [Theme; 2] = [Theme::Dark, Theme::Light];

fn urls(text: &str) -> Vec<&str> {
    marks(text).map(|(url, _)| &text[url]).collect()
}

#[test]
fn a_url_ends_before_the_punctuation_and_brackets_around_it() {
    assert_eq!(
        urls("see https://gents.example/a, then http://b.example."),
        ["https://gents.example/a", "http://b.example"]
    );
    assert_eq!(urls(&format!("({PR}).")), [PR]);
    assert_eq!(
        urls(&format!("[{ISSUE}]: <{PR}> \"{ISSUE}\"")),
        [ISSUE, PR, ISSUE]
    );
    assert_eq!(
        urls("(https://a.example/Rust_(language)) https://[::1] https://b.example/{id}}"),
        [
            "https://a.example/Rust_(language)",
            "https://[::1]",
            "https://b.example/{id}"
        ]
    );
    assert_eq!(
        urls("**https://a.example**: HTTPS://B.example! 'https://c.example' https://d.example/lo…"),
        [
            "https://a.example",
            "HTTPS://B.example",
            "https://c.example",
            "https://d.example/lo"
        ]
    );
}

#[test]
fn a_url_that_labels_a_link_ends_at_the_labels_bracket() {
    assert_eq!(urls(&format!("[{PR}]({PR})")), [PR, PR]);
}

/// Where each link of `text` starts and ends.
fn spans(text: &str) -> Vec<(usize, usize)> {
    marks(text).map(|(url, _)| (url.start, url.end)).collect()
}

#[test]
fn a_url_ends_at_the_first_of_100_000_closing_brackets() {
    let closers = ")".repeat(100_000);
    assert_eq!(spans(&format!("https://a{closers}b")), [(0, 9)]);
    assert_eq!(spans(&format!("https://a{closers}")), [(0, 9)]);
}

#[test]
fn a_url_repeated_without_a_break_is_one_link() {
    let line = "/http://a".repeat(10_000);
    assert_eq!(spans(&line), [(1, line.len())]);
}

#[test]
fn cjk_and_full_width_punctuation_ends_a_url() {
    assert_eq!(
        urls(
            "见 https://a.example。然后继续（https://b.example）好https://c.example，和\
             https://d.example、「https://e.example」https://zh.example/wiki/苹果！"
        ),
        [
            "https://a.example",
            "https://b.example",
            "https://c.example",
            "https://d.example",
            "https://e.example",
            "https://zh.example/wiki/苹果"
        ]
    );
}

#[test]
fn only_a_web_url_is_a_link() {
    let plain = "#5535 gents-ai/gents#5535 www.gents.example ftp://a.example \
                 xhttps://b.example https:// http://. crates/gents/src/lib.rs ://c";
    assert_eq!(urls(plain), Vec::<&str>::new());
}

/// A conversation of `lines` with no welcome.
fn shown(lines: Vec<ChatLine>) -> App {
    let mut app = App::new(Vim, 132, 36);
    app.tabs[0].welcome = false;
    app.tabs[0].lines = lines;
    app
}

/// Each run of link-coloured characters drawn in `area`: its row and columns there, and its text.
fn linked(app: &App, area: Rect) -> Vec<(u16, Range<u16>, String)> {
    let buf = resolved(app);
    let link = Color::from_u32(theme::hex(Token::Link, app.theme));
    let mut runs: Vec<(u16, Range<u16>, String)> = Vec::new();
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &buf[(x, y)];
            if cell.fg != link || cell.symbol() == " " {
                continue;
            }
            let (row, column) = (y - area.y, x - area.x);
            match runs.last_mut() {
                Some((at, cells, text)) if *at == row && cells.end == column => {
                    cells.end += 1;
                    text.push_str(cell.symbol());
                }
                _ => runs.push((row, column..column + 1, cell.symbol().to_string())),
            }
        }
    }
    runs
}

fn linked_texts(app: &App, area: Rect) -> Vec<String> {
    linked(app, area)
        .into_iter()
        .map(|(.., text)| text)
        .collect()
}

/// Drags from `from` to `to`, each a (row, column) of the conversation's rows.
fn select(app: &mut App, from: (u16, u16), to: (u16, u16)) {
    let area = unpinned_rows(app);
    for (kind, (row, column)) in [
        (MouseEventKind::Down(MouseButton::Left), from),
        (MouseEventKind::Drag(MouseButton::Left), to),
    ] {
        app.handle(Event::Mouse(MouseEvent {
            kind,
            column: area.x + column,
            row: area.y + row,
            modifiers: KeyModifiers::NONE,
        }));
    }
}

fn copied(app: &App) -> String {
    let width = unpinned_rows(app).width;
    let selection = app.selection.expect("a selection");
    selection.text(
        &app.conversation_rows(width),
        &app.conversation_joins(width),
    )
}

#[test]
fn a_reply_draws_its_urls_in_the_link_colour_and_keeps_its_text() {
    let reply = format!(
        "Plain https://gents.example/a then.\nPR {PR}).\nThe [issue]({ISSUE}), not #5535 or gents-ai/gents#5535"
    );
    let mut app = shown(vec![line(&reply, Tone::Reply)]);
    let area = unpinned_rows(&app);
    let rows = app.conversation_rows(area.width);
    let rows: Vec<&str> = rows.iter().map(|(row, _)| row.as_str()).collect();
    assert_eq!(rows.join("\n"), reply, "the characters are the reply's");
    for theme in THEMES {
        app.theme = theme;
        assert_eq!(
            linked(&app, area),
            [
                (0, 6..29, "https://gents.example/a".to_string()),
                (1, 3..46, PR.to_string()),
                (2, 12..57, ISSUE.to_string()),
            ],
            "{theme:?}"
        );
    }
}

#[test]
fn every_row_of_a_wrapped_url_is_a_link_and_copies_whole() {
    let mut app = shown(Vec::new());
    let area = unpinned_rows(&app);
    let head = "https://github.com/gents-ai/gents/";
    let url = format!("{head}{}", "a".repeat(usize::from(area.width)));
    app.tabs[0].lines = vec![line(&format!("go {url}"), Tone::Reply)];
    let (first, rest) = url.split_at(usize::from(area.width));
    let tail = rest.len() as u16;
    for theme in THEMES {
        app.theme = theme;
        assert_eq!(
            linked(&app, area),
            [
                (1, 0..area.width, first.to_string()),
                (2, 0..tail, rest.to_string()),
            ],
            "{theme:?}"
        );
    }
    select(&mut app, (1, 0), (2, tail - 1));
    assert_eq!(copied(&app), url);
}

#[test]
fn a_selected_row_keeps_its_link_colour() {
    let mut app = shown(vec![line(
        "Plain https://gents.example/a then.",
        Tone::Reply,
    )]);
    let area = unpinned_rows(&app);
    select(&mut app, (0, 0), (0, 9));
    for theme in THEMES {
        app.theme = theme;
        assert_eq!(
            linked(&app, area),
            [(0, 6..29, "https://gents.example/a".to_string())],
            "{theme:?}"
        );
        let buf = resolved(&app);
        let page = Color::from_u32(theme::hex(Token::Bg, theme));
        for column in 6..=10 {
            let cell = &buf[(area.x + column, area.y)];
            let selected = cell.modifier.contains(Modifier::REVERSED);
            assert_eq!(
                (selected, cell.bg),
                (column <= 9, page),
                "{theme:?} {column}"
            );
        }
    }
}

#[test]
fn urls_are_links_wherever_the_conversation_shows_text() {
    let tool = Tool {
        verb: "run".to_string(),
        subject: "curl https://gents.example/tool".to_string(),
        state: ToolState::Done,
        since: None,
        reason: None,
    };
    let output = ChatLine {
        under: Some("call".to_string()),
        ..line("200 https://gents.example/output", Tone::Label)
    };
    let reply = "# At https://gents.example/heading\n\
                 **https://gents.example/bold** _https://gents.example/italic_ `https://gents.example/code`\n\
                 ```\nurl=https://gents.example/fenced\n```\n\
                 | a |\n|---|\n| https://gents.example/cell |";
    let mut app = shown(vec![
        line("read https://gents.example/you.", Tone::You),
        line("see https://gents.example/notice", Tone::Warn),
        tool.line(Some("call".to_string())),
        output,
        line(reply, Tone::Reply),
    ]);
    app.tabs[0].open.insert("call".to_string());
    app.tabs[0].recap = Some("Read https://gents.example/recap".to_string());
    let area = unpinned_rows(&app);
    let names = [
        "you", "notice", "tool", "output", "heading", "bold", "italic", "code", "fenced", "cell",
        "recap",
    ];
    let expected = names.map(|name| format!("https://gents.example/{name}"));
    for theme in THEMES {
        app.theme = theme;
        assert_eq!(linked_texts(&app, area), expected, "{theme:?}");
    }
}

#[test]
fn a_not_sent_reason_keeps_its_url_a_link() {
    let app = shown(vec![line(
        "hi\nnot sent   no answer from https://gents.example/api",
        Tone::You,
    )]);
    assert_eq!(
        linked_texts(&app, unpinned_rows(&app)),
        ["https://gents.example/api"]
    );
}

#[test]
fn a_pinned_message_keeps_its_link_colour() {
    let mut lines = vec![line("see https://gents.example/pin", Tone::You)];
    lines.extend(numbered(60));
    let app = shown(lines);
    let area = unpinned_rows(&app);
    let pin = Rect { height: 1, ..area };
    assert_eq!(linked_texts(&app, pin), ["https://gents.example/pin"]);
}

#[test]
fn a_shell_command_and_its_output_mark_their_urls() {
    let (mut app, intents) = connected(Vim, 132, 36);
    app.apply(Update::Connection(Connection::Ready));
    app.tabs[0].welcome = false;
    press(&mut app, "!");
    type_text(&mut app, "curl https://gents.example/command");
    press(&mut app, "enter");
    let id = sent(&intents).into_iter().find_map(|intent| match intent {
        Intent::RunShell { id, .. } => Some(id),
        _ => None,
    });
    app.apply(Update::ShellOutput {
        id: id.expect("a run"),
        bytes: b"GET https://gents.example/printed\n".to_vec(),
    });
    assert_eq!(
        linked_texts(&app, unpinned_rows(&app)),
        [
            "https://gents.example/command",
            "https://gents.example/printed"
        ]
    );
}

/// A conversation whose one turn changed the file at `path`.
fn edited(path: &str) -> App {
    let change = Change::new(
        "t1".to_string(),
        path.to_string(),
        ChangeKind::Update,
        "@@ -1 +1 @@\n-a\n+b\n".to_string(),
    );
    shown(vec![ChatLine {
        change: Some(change),
        ..line("edited", Tone::Label)
    }])
}

#[test]
fn a_changed_files_path_is_a_link_only_where_it_opens() {
    let mut app = edited("src/lib.rs");
    let area = unpinned_rows(&app);
    for theme in THEMES {
        app.theme = theme;
        let runs = linked(&app, area);
        let paths: Vec<_> = runs
            .iter()
            .map(|(_, cells, text)| (cells.clone(), text.as_str()))
            .collect();
        assert_eq!(paths, [(4..14, "src/lib.rs")], "{theme:?}");
    }
    app.subagent = Some(app.tabs[0].clone());
    app.view = View::Subagent;
    app.tabs[0].sidebar = true;
    assert!(
        right_pane(&app)
            .iter()
            .any(|row| row.contains("M src/lib.rs")),
        "the subagent's pane lists the file"
    );
    let whole = Rect::new(0, 0, app.size.0, app.size.1);
    assert_eq!(linked_texts(&app, whole), ["src/lib.rs"]);
}

#[test]
fn a_changed_files_path_with_a_newline_keeps_its_two_rows() {
    let app = edited("src/a\nb.rs");
    assert_eq!(linked_texts(&app, unpinned_rows(&app)), ["src/a", "b.rs"]);
}

#[test]
fn the_reasoning_under_thinking_marks_its_url() {
    let mut app = shown(vec![
        line("go", Tone::You),
        line("reading https://gents.example/reasoning", Tone::Label),
    ]);
    app.tabs[0].following = true;
    let url = "https://gents.example/reasoning";
    assert_eq!(linked_texts(&app, unpinned_rows(&app)), [url, url]);
}
