use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Rect};

use super::list::{self, Line};
use super::{draw_lines, pane_box, theme};
use crate::app::{App, Pane};
use crate::sample::{SidebarRow, Tone};

/// The Sessions box, and the Mailbox box pinned under it. Each list scrolls to keep its
/// selection in view, and only the one holding the selection shows it. A mailbox row's day
/// stays whole at the right edge of its first line, a blank cell after the text.
pub fn draw(app: &App, area: Rect, focused: bool, buf: &mut Buffer) {
    let (sessions, mailbox) = app.left_boxes(area);
    let in_mailbox = app.mailbox_sel.is_some();

    pane_box(buf, sessions, "Sessions", focused && !in_mailbox);
    let rows = app.visible_rows(Pane::Sessions, sessions.inner(Margin::new(1, 1)));
    let session_rows = app.session_rows();
    let lines = list::lines(&session_rows, rows.width);
    let shown = list::shown(&lines, rows.height, Some(app.sessions_sel));
    let selected = (!in_mailbox).then_some(app.sessions_sel);
    draw_lines(buf, rows, &session_rows, shown, selected);

    let title = match app.mailbox.len() {
        0 => "Mailbox".to_string(),
        count => format!("Mailbox ({count})"),
    };
    pane_box(buf, mailbox, &title, focused && in_mailbox);
    let rows = mailbox.inner(Margin::new(1, 1));
    let mailbox_rows = app.mailbox_rows();
    let lines = mailbox_lines(&mailbox_rows, rows.width);
    let top = list::top(&lines, rows.height, app.mailbox_sel);
    draw_lines(buf, rows, &mailbox_rows, &lines[top..], app.mailbox_sel);
    for (at, y) in (top..lines.len()).zip(rows.top()..rows.bottom()) {
        let row = &mailbox_rows[lines[at].row];
        let first = at == 0 || lines[at - 1].row != lines[at].row;
        if first && !row.date.is_empty() {
            let x = rows.right().saturating_sub(date_room(row)).max(rows.x);
            let room = usize::from(rows.right() - x);
            let date = format!(" {}", row.date);
            buf.set_stringn(x, y, date, room, theme::tone(Tone::Label));
        }
    }
}

/// The cells a mailbox row's day takes at its right edge, with the blank cell before it.
pub fn date_room(row: &SidebarRow) -> u16 {
    match row.date {
        "" => 0,
        date => date.len() as u16 + 1,
    }
}

/// The Mailbox box's lines `width` cells wide: each row wraps short of its day.
pub(crate) fn mailbox_lines(rows: &[SidebarRow], width: u16) -> Vec<Line> {
    let mut lines = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let wrapped = list::lines(&[row], width.saturating_sub(date_room(row)));
        lines.extend(wrapped.into_iter().map(|line| Line { row: index, ..line }));
    }
    lines
}

#[cfg(test)]
mod tests {
    use crate::app::App;
    use crate::keys::KeySet::Regular;
    use crate::source::{Day, Session, SessionState};
    use crate::testing::{entry, find, screen, shows_words, with_mailbox};

    #[test]
    fn the_docked_sessions_list_wraps_a_long_title() {
        let title =
            "Investigate why the login redirect fails on mobile Safari and Chrome for Android";
        let mut app = App::new(Regular, 160, 40);
        app.sessions.push(Session {
            id: "long".to_string(),
            agent: "Engineer".to_string(),
            name: title.to_string(),
            tab: "long".to_string(),
            day: Day::Today,
            state: SessionState::Idle,
        });
        assert!(shows_words(&screen(&app), title));
    }

    #[test]
    fn the_mailbox_date_stays_on_the_first_line() {
        let title = "Approve the new login redirect for mobile Safari";
        let mut long = entry("long", "note");
        long.prompt.title = title.to_string();
        let entries = vec![long, entry("b", "ask"), entry("c", "ask")];
        let (app, _) = with_mailbox(Regular, (160, 40), entries);
        let s = screen(&app);
        let (first, _) = find(&s, "· Approve").expect("the row's first line");
        assert_eq!(find(&s, "today│").map(|(row, _)| row), Some(first));
        assert!(shows_words(&s, title));
    }
}
