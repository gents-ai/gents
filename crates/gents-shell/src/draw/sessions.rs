use ratatui::buffer::Buffer;
use ratatui::layout::{Margin, Rect};

use super::layers::list_start;
use super::{draw_rows, pane_box, theme};
use crate::app::{App, Pane};
use crate::layout::left_boxes;
use crate::sample::Tone;

/// The Sessions box, and the Mailbox box pinned under it. Each list scrolls to keep its
/// selection in view, and only the one holding the selection shows it. A mailbox row's day
/// stays whole at its right edge, a blank cell after the text it cuts.
pub fn draw(app: &App, area: Rect, focused: bool, buf: &mut Buffer) {
    let (sessions, mailbox) = left_boxes(area, app.mailbox.len());
    let in_mailbox = app.mailbox_sel.is_some();

    pane_box(buf, sessions, "Sessions", focused && !in_mailbox);
    let rows = app.visible_rows(Pane::Sessions, sessions.inner(Margin::new(1, 1)));
    let first = list_start(app.sessions_sel, usize::from(rows.height));
    let selected = (!in_mailbox).then(|| app.sessions_sel - first);
    draw_rows(buf, rows, &app.session_rows()[first..], selected);

    let title = match app.mailbox.len() {
        0 => "Mailbox".to_string(),
        count => format!("Mailbox ({count})"),
    };
    pane_box(buf, mailbox, &title, focused && in_mailbox);
    let rows = mailbox.inner(Margin::new(1, 1));
    let first = list_start(app.mailbox_sel.unwrap_or(0), usize::from(rows.height));
    let shown = &app.mailbox_rows()[first..];
    draw_rows(buf, rows, shown, app.mailbox_sel.map(|row| row - first));
    for (row, y) in shown.iter().zip(rows.top()..rows.bottom()) {
        if !row.date.is_empty() {
            let x = rows
                .right()
                .saturating_sub(row.date.len() as u16 + 1)
                .max(rows.x);
            let room = usize::from(rows.right() - x);
            let date = format!(" {}", row.date);
            buf.set_stringn(x, y, date, room, theme::tone(Tone::Label));
        }
    }
}
