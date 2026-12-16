use std::sync::mpsc::{channel, Receiver};

use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::{Frame, Terminal};

use crate::app::layers::LayerKind;
use crate::app::session_rows;
use crate::app::transcript::ChatLine;
use crate::app::{App, Pane};
use crate::draw;
use crate::keys::KeySet;
use crate::layout::{layout, Right, Screen};
use crate::sample::{self, Tone};
use crate::source::{Answer, Day, Intent, ItemSession, MailboxEntry, Prompt, PromptSource, Update};

/// One token of the `press` grammar. SHIFT follows uppercase as crossterm reports it
/// (`crossterm-0.29.0/src/event/sys/unix/parse.rs:129-135`).
fn key(token: &str) -> KeyEvent {
    if token == "shift-tab" {
        return KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
    }
    let (modifiers, text) = match token.split_once('-') {
        Some(("ctrl", text)) if !text.is_empty() => (KeyModifiers::CONTROL, text),
        Some(("alt", text)) if !text.is_empty() => (KeyModifiers::ALT, text),
        Some(("shift", text)) if !text.is_empty() => (KeyModifiers::SHIFT, text),
        Some(("super", text)) if !text.is_empty() => (KeyModifiers::SUPER, text),
        _ => (KeyModifiers::NONE, token),
    };
    let named = match text {
        "esc" => Some(KeyCode::Esc),
        "enter" => Some(KeyCode::Enter),
        "tab" => Some(KeyCode::Tab),
        "bs" => Some(KeyCode::Backspace),
        "del" => Some(KeyCode::Delete),
        "left" => Some(KeyCode::Left),
        "right" => Some(KeyCode::Right),
        "up" => Some(KeyCode::Up),
        "down" => Some(KeyCode::Down),
        "home" => Some(KeyCode::Home),
        "end" => Some(KeyCode::End),
        "pgup" => Some(KeyCode::PageUp),
        "pgdn" => Some(KeyCode::PageDown),
        _ => text
            .strip_prefix('f')
            .and_then(|n| n.parse().ok())
            .filter(|n| (1..=12).contains(n))
            .map(KeyCode::F),
    };
    if let Some(code) = named {
        return KeyEvent::new(code, modifiers);
    }
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        panic!("unknown key token: {token}");
    };
    let shift = if c.is_uppercase() {
        KeyModifiers::SHIFT
    } else {
        KeyModifiers::NONE
    };
    KeyEvent::new(KeyCode::Char(c), modifiers | shift)
}

pub fn keys(tokens: &str) -> Vec<KeyEvent> {
    tokens.split_whitespace().map(key).collect()
}

pub fn press(app: &mut App, tokens: &str) {
    for key in keys(tokens) {
        app.handle(Event::Key(key));
    }
}

pub fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        let shift = if c.is_uppercase() {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        };
        app.handle(Event::Key(KeyEvent::new(KeyCode::Char(c), shift)));
    }
}

/// An app on a runtime, and what it sends there.
pub fn connected(set: KeySet, width: u16, height: u16) -> (App, Receiver<Intent>) {
    let (intents, intended) = channel();
    (App::connected(set, width, height, intents), intended)
}

/// A connected app of `size` that lists the sample's sessions and agents, with `entries` in its
/// mailbox.
pub fn with_mailbox(
    set: KeySet,
    size: (u16, u16),
    entries: Vec<MailboxEntry>,
) -> (App, Receiver<Intent>) {
    let (mut app, intended) = connected(set, size.0, size.1);
    app.apply(Update::Sessions(sample::sessions()));
    app.apply(Update::Agents(sample::agents()));
    app.apply(Update::Mailbox(entries));
    (app, intended)
}

/// An open `kind` item `id`, titled `<id> title`, asked by Engineer today in the sample session
/// `flaky recovery test`, answered with an ack.
pub fn entry(id: &str, kind: &str) -> MailboxEntry {
    MailboxEntry {
        prompt: Prompt {
            item: id.to_string(),
            kind: kind.to_string(),
            title: format!("{id} title"),
            summary: None,
            answer: Answer::Ack,
            dismissable: true,
            source: PromptSource::Notice,
        },
        agent: "Engineer".to_string(),
        day: Day::Today,
        when: "10:42".to_string(),
        opens: Some(ItemSession {
            root: "flaky recovery test".to_string(),
            agent: "Reviewer".to_string(),
            child: None,
        }),
    }
}

pub fn asking(id: &str) -> Prompt {
    Prompt {
        answer: Answer::Reply,
        ..entry(id, "gate").prompt
    }
}

/// Everything the app sent.
pub fn drain(intents: &Receiver<Intent>) -> Vec<Intent> {
    intents.try_iter().collect()
}

/// What the app sent, beside the skills it reads as the slash list opens.
pub fn sent(intents: &Receiver<Intent>) -> Vec<Intent> {
    let read = |intent: &Intent| matches!(intent, Intent::ReadSkills { .. });
    intents.try_iter().filter(|intent| !read(intent)).collect()
}

/// The identity the app picked for the first message among `sends`.
pub fn request_of(sends: &[Intent]) -> String {
    let request = sends.iter().find_map(|intent| match intent {
        Intent::Send { request, .. } => Some(request.clone()),
        _ => None,
    });
    request.expect("a message")
}

fn painted(app: &App, paint: fn(&App, &mut Frame)) -> Buffer {
    let (width, height) = app.size;
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
    terminal
        .draw(|frame| paint(app, frame))
        .expect("draw to the test terminal");
    terminal.backend().buffer().clone()
}

/// The screen with palette tokens still unresolved, so styles compare against `theme::` constants.
pub fn buffer(app: &App) -> Buffer {
    painted(app, draw::paint)
}

pub fn resolved(app: &App) -> Buffer {
    painted(app, draw::draw)
}

pub fn rows(buffer: &Buffer) -> Vec<String> {
    let area = buffer.area;
    (area.top()..area.bottom())
        .map(|y| {
            (area.left()..area.right())
                .map(|x| buffer[(x, y)].symbol())
                .collect()
        })
        .collect()
}

pub fn screen(app: &App) -> Vec<String> {
    rows(&buffer(app))
}

/// The docked right pane's rows, cut from the screen at its left edge; none while it is not docked.
pub fn right_pane(app: &App) -> Vec<String> {
    let (width, height) = app.size;
    let Screen::Shell(panes) = layout(width, height, app.wanted()) else {
        return Vec::new();
    };
    let Right::Sidebar(pane) = panes.right else {
        return Vec::new();
    };
    let left = usize::from(pane.x);
    screen(app)
        .iter()
        .map(|row| row.chars().skip(left).collect())
        .collect()
}

/// The first match, as (row, column), counting columns in cells.
pub fn find(screen: &[String], text: &str) -> Option<(u16, u16)> {
    screen.iter().enumerate().find_map(|(row, line)| {
        let byte = line.find(text)?;
        Some((row as u16, line[..byte].chars().count() as u16))
    })
}

/// Every word of `text` on the screen in order, reading row by row.
pub fn shows_words(screen: &[String], text: &str) -> bool {
    let screen = screen.join("\n");
    let mut rest = screen.as_str();
    text.split_whitespace().all(|word| match rest.find(word) {
        Some(at) => {
            rest = &rest[at + word.len()..];
            true
        }
        None => false,
    })
}

pub fn click_text(app: &mut App, text: &str) {
    let (row, column) = find(&screen(app), text).expect(text);
    app.handle(Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }));
}

/// The conversation's rows as drawn with no pin.
pub fn unpinned_rows(app: &App) -> Rect {
    let pane = app.panes().expect("the panes").agent;
    app.visible_rows(Pane::Agent, app.conversation_rect(pane))
}

/// A line of `tone` saying `text`, with no item, change or request.
pub fn line(text: &str, tone: Tone) -> ChatLine {
    ChatLine {
        text: text.to_string(),
        tone,
        item: None,
        change: None,
        under: None,
        tool: None,
        request: None,
    }
}

pub fn numbered(count: usize) -> Vec<ChatLine> {
    (0..count)
        .map(|n| ChatLine {
            text: format!("message {n}"),
            tone: Tone::Plain,
            item: None,
            change: None,
            under: None,
            tool: None,
            request: None,
        })
        .collect()
}

pub fn session_row(text: &str) -> usize {
    session_rows(&sample::sessions(), None, &[])
        .iter()
        .position(|row| row.text.contains(text))
        .expect("a sample session")
}

/// The right pane starts closed. This opens it for tests about what it shows and where it sits.
pub fn with_right_pane(mut app: App) -> App {
    app.tabs[app.active].sidebar = true;
    app
}

/// Opens the sample's first session, whose turn changed three files.
pub fn with_sample_session(mut app: App) -> App {
    app.open_session(sample::START_SESSION);
    app
}

pub fn kinds(app: &App) -> Vec<LayerKind> {
    app.layers.iter().map(|layer| layer.kind).collect()
}
