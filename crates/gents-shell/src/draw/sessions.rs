use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

use super::list::{self, Line};
use super::{block, draw_lines, theme, Pick};
use crate::app::transcript::clip;
use crate::app::{App, Pane};
use crate::sample::Tone;

/// The sessions list on its panel, and the mailbox pinned under it when something waits. Each
/// list scrolls to keep its selection in view, and only the one holding the selection shows it,
/// with the focus bar while the list has focus. That list's label turns brand, and marks take
/// their colours here: `•` brand, `!` warn.
pub fn draw(app: &App, area: Rect, focused: bool, buf: &mut Buffer) {
    block(buf, area, theme::PANEL, false);
    let (sessions, rows) = app.left_boxes(area);
    let in_mailbox = app.mailbox_sel.is_some();
    let pick = |focused| if focused { Pick::Focused } else { Pick::Tinted };

    let sessions = app.visible_rows(Pane::Sessions, sessions);
    let session_rows = app.session_rows();
    let lines = list::clipped(&session_rows, sessions.width);
    let shown = list::shown(&lines, sessions.height, Some(app.sessions_sel));
    let selected = (!in_mailbox).then_some(app.sessions_sel);
    let picked = pick(focused && !in_mailbox);
    draw_lines(buf, sessions, &session_rows, shown, selected, picked);
    mark(buf, sessions, shown);
    let selected_row = session_rows
        .get(app.sessions_sel)
        .filter(|_| focused && !in_mailbox);
    if let Some(row) = selected_row {
        let header = format!(" {}", row.date.to_uppercase());
        for (line, y) in shown.iter().zip(sessions.top()..sessions.bottom()) {
            if line.text == header {
                light(buf, Rect::new(sessions.x, y, header.len() as u16, 1));
            }
        }
    }

    if app.mailbox.is_empty() {
        return;
    }
    let title = format!(" MAILBOX {}", app.mailbox.len());
    let label = Rect::new(rows.x, rows.y - 1, rows.width, 1);
    buf.set_stringn(
        label.x,
        label.y,
        title,
        usize::from(label.width),
        theme::tone(Tone::Label),
    );
    if focused && in_mailbox {
        light(buf, label);
    }
    let mailbox_rows = app.mailbox_rows();
    let lines = mailbox_lines(app, rows.width);
    let top = list::top(&lines, rows.height, app.mailbox_sel);
    let picked = pick(focused && in_mailbox);
    let shown = &lines[top..];
    draw_lines(buf, rows, &mailbox_rows, shown, app.mailbox_sel, picked);
    mark(buf, rows, shown);
    for (line, y) in shown.iter().zip(rows.top()..rows.bottom()) {
        let width = Span::raw(app.mailbox[line.row].when.as_str()).width() as u16;
        let when = Rect::new(rows.right() - width, y, width, 1);
        buf.set_style(when, Style::new().fg(theme::SUBTLE));
    }
}

/// A label in brand bold, over the cells it already holds.
fn light(buf: &mut Buffer, label: Rect) {
    let style = Style::new().fg(theme::BRAND).add_modifier(Modifier::BOLD);
    buf.set_style(label, style);
}

/// Colours the mark of each row in `shown`, drawn from `area`'s second cell.
fn mark(buf: &mut Buffer, area: Rect, shown: &[Line]) {
    for (line, y) in shown.iter().zip(area.top()..area.bottom()) {
        let color: Option<Color> = match buf[(area.x + 1, y)].symbol() {
            "•" => Some(theme::BRAND),
            "!" => Some(theme::WARN),
            _ => None,
        };
        if let Some(color) = color.filter(|_| line.text.starts_with(" ")) {
            buf[(area.x + 1, y)].set_fg(color);
        }
    }
}

/// The mailbox's lines `width` cells wide: a line for each item, its title cut short of its
/// `when`, which ends the line.
pub(crate) fn mailbox_lines(app: &App, width: u16) -> Vec<Line> {
    let width = usize::from(width);
    let cells = |text: &str| Span::raw(text).width();
    let rows = app.mailbox_rows();
    let entries = rows.iter().zip(&app.mailbox).enumerate();
    entries
        .map(|(row, (shown, entry))| {
            let when = entry.when.as_str();
            let head = clip(&shown.text, width.saturating_sub(cells(when) + 1));
            let gap = width.saturating_sub(cells(&head) + cells(when));
            let text = format!("{head}{:gap$}{when}", "");
            Line { row, text }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::app::App;
    use crate::draw::theme;
    use crate::keys::KeySet::{Regular, Vim};
    use crate::sample::START_SESSION;
    use crate::source::{Day, Session, SessionState};
    use crate::testing::{buffer, entry, find, press, screen, shows_words, with_mailbox};
    use ratatui::style::{Color, Modifier};

    #[test]
    fn the_docked_sessions_list_cuts_a_long_name_to_one_row() {
        let title = "research-one-viking-voyage-question-20261209t151910z";
        let mut app = App::new(Regular, 160, 40);
        app.sessions.push(Session {
            id: "long".to_string(),
            agent: "Engineer".to_string(),
            name: title.to_string(),
            tab: "long".to_string(),
            day: Day::Today,
            state: SessionState::Idle,
        });
        let shown = screen(&app);
        let list: Vec<String> = shown
            .iter()
            .map(|row| row.chars().take(26).collect())
            .collect();
        let (row, _) = find(&shown, "research-one").expect("the name");
        let cut = &list[usize::from(row)];
        assert!(cut.trim_end().ends_with('…'), "{cut:?}");
        assert!(!shows_words(&shown, "voyage"), "{cut:?}");
        assert!(!list[usize::from(row) + 1].contains("viking"), "one row");
    }

    fn mark(app: &App, name: &str) -> (String, Color) {
        let (y, x) = find(&screen(app), name).expect("a session row");
        let cell = &buffer(app)[(x - 2, y)];
        (cell.symbol().to_string(), cell.fg)
    }

    #[test]
    fn sessions_are_marked_open_waiting_or_idle() {
        let (mut app, _) = with_mailbox(Regular, (132, 36), vec![entry("a", "gate")]);
        app.open_session(START_SESSION);
        assert_eq!(
            mark(&app, "cli ux redesign"),
            ("•".to_string(), theme::BRAND)
        );
        assert_eq!(
            mark(&app, "flaky recovery test"),
            ("!".to_string(), theme::WARN)
        );
        assert_eq!(mark(&app, "eval baseline").0, "◦");
    }

    #[test]
    fn a_failed_session_is_not_marked() {
        let (app, _) = with_mailbox(Regular, (132, 36), Vec::new());
        assert_eq!(mark(&app, "pack registry login").0, "◦");
    }

    #[test]
    fn no_heading_and_no_new_session_row() {
        let (app, _) = with_mailbox(Regular, (132, 36), Vec::new());
        for row in screen(&app) {
            let list: String = row.chars().take(26).collect();
            assert!(!list.contains("Sessions") && !list.contains("New session"));
        }
    }

    #[test]
    fn the_mailbox_shows_only_with_items() {
        let (app, _) = with_mailbox(Regular, (132, 36), Vec::new());
        assert_eq!(find(&screen(&app), "MAILBOX"), None);
        let mut long = entry("b", "note");
        long.prompt.title = "a title far too long to fit the list".to_string();
        let (app, _) = with_mailbox(Regular, (132, 36), vec![entry("a", "gate"), long]);
        let s = screen(&app);
        assert!(find(&s, "MAILBOX 2").is_some());
        let (y, x) = find(&s, "! a title").expect("the first entry");
        assert_eq!(find(&s, "10:42"), Some((y, 19)));
        assert_eq!(buffer(&app)[(19, y)].fg, theme::SUBTLE);
        assert_eq!(buffer(&app)[(x + 2, y)].fg, theme::DEFAULT);
        let (y, _) = find(&s, "· a title far").expect("the clipped title");
        assert!(s[usize::from(y)].contains('…'));
    }

    #[test]
    fn a_focused_list_lights_its_label() {
        let (mut app, _) = with_mailbox(Vim, (132, 36), vec![entry("a", "ask")]);
        let (y, x) = find(&screen(&app), "TODAY").expect("a label");
        let label = &buffer(&app)[(x, y)];
        assert_eq!(
            (label.fg, label.modifier),
            (theme::SUBTLE, Modifier::empty())
        );
        press(&mut app, "esc ctrl-w h");
        let (y, x) = find(&screen(&app), "TODAY").expect("a label");
        let label = &buffer(&app)[(x, y)];
        assert_eq!((label.fg, label.modifier), (theme::BRAND, Modifier::BOLD));
        let (y, x) = find(&screen(&app), "MAILBOX").expect("a label");
        assert_eq!(buffer(&app)[(x, y)].fg, theme::SUBTLE);
    }

    #[test]
    fn the_selected_row_is_bold_heading() {
        let (mut app, _) = with_mailbox(Vim, (132, 36), Vec::new());
        press(&mut app, "esc ctrl-w h");
        let (y, x) = find(&screen(&app), "cli ux redesign").expect("the selected row");
        let cell = &buffer(&app)[(x, y)];
        assert_eq!((cell.fg, cell.modifier), (theme::HEADING, Modifier::BOLD));
    }
}
