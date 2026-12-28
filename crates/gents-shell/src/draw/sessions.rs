use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use super::list::{self, Line};
use super::{block, draw_lines, theme, Pick};
use crate::app::{App, Pane};

/// The sessions list on its panel. It scrolls to keep its selection in view, with the focus bar
/// while the list has focus. Its active date label turns brand, and marks take their colours here:
/// `•` brand, `!` warn.
pub fn draw(app: &App, area: Rect, focused: bool, buf: &mut Buffer) {
    block(buf, area, theme::PANEL, false);
    let sessions = crate::layout::inside(area);
    let pick = if focused { Pick::Focused } else { Pick::Tinted };

    let sessions = app.visible_rows(Pane::Sessions, sessions);
    let session_rows = app.session_rows();
    let lines = list::clipped(&session_rows, sessions.width);
    let shown = list::shown(&lines, sessions.height, Some(app.sessions_sel));
    draw_lines(
        buf,
        sessions,
        &session_rows,
        shown,
        Some(app.sessions_sel),
        pick,
    );
    mark(buf, sessions, shown);
    let selected_row = session_rows.get(app.sessions_sel).filter(|_| focused);
    if let Some(row) = selected_row {
        let header = format!(" {}", row.date.to_uppercase());
        for (line, y) in shown.iter().zip(sessions.top()..sessions.bottom()) {
            if line.text == header {
                light(buf, Rect::new(sessions.x, y, header.len() as u16, 1));
            }
        }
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

#[cfg(test)]
mod tests {
    use crate::app::App;
    use crate::draw::theme;
    use crate::keys::KeySet::{Regular, Vim};
    use crate::sample::START_SESSION;
    use crate::source::{Day, Session, SessionState};
    use crate::testing::{buffer, connected, find, press, screen, shows_words};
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
    fn sessions_are_marked_open_or_idle() {
        let mut app = App::new(Regular, 132, 36);
        app.open_session(START_SESSION);
        assert_eq!(
            mark(&app, "cli ux redesign"),
            ("•".to_string(), theme::BRAND)
        );
        assert_eq!(mark(&app, "eval baseline").0, "◦");
    }

    #[test]
    fn a_failed_session_is_not_marked() {
        let app = App::new(Regular, 132, 36);
        assert_eq!(mark(&app, "pack registry login").0, "◦");
    }

    #[test]
    fn no_heading_and_no_new_session_row() {
        let (app, _) = connected(Regular, 132, 36);
        for row in screen(&app) {
            let list: String = row.chars().take(26).collect();
            assert!(!list.contains("Sessions") && !list.contains("New session"));
        }
    }

    #[test]
    fn a_focused_list_lights_its_label() {
        let mut app = App::new(Vim, 132, 36);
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
    }

    #[test]
    fn the_selected_row_is_bold_heading() {
        let mut app = App::new(Vim, 132, 36);
        press(&mut app, "esc ctrl-w h");
        let (y, x) = find(&screen(&app), "cli ux redesign").expect("the selected row");
        let cell = &buffer(&app)[(x, y)];
        assert_eq!((cell.fg, cell.modifier), (theme::HEADING, Modifier::BOLD));
    }
}
