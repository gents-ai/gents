use ratatui::layout::Rect;
use ratatui::text::Span;

use super::transcript::{bubble, bubble_room, clip, says_not_sent};
use super::App;
use crate::draw::agent::first_line;
use crate::sample::Tone;

/// The fewest conversation rows that show a pin: it takes at most a quarter of them.
pub(crate) const PIN_MIN_ROWS: u16 = 4;

/// The first row of your message whose turn fills `height` rows, `scroll` rows up from the end of
/// `rows`, while its first line is above the row under the pin.
pub(crate) fn pinned_row(rows: &[(String, Tone)], height: u16, scroll: usize) -> Option<usize> {
    if height < PIN_MIN_ROWS || rows.is_empty() {
        return None;
    }
    let top = first_line(rows.len(), height - 1, scroll);
    let bottom = (top + usize::from(height) - 2).min(rows.len() - 1);
    let yours = |(_, tone): &(String, Tone)| *tone == Tone::You;
    let you = rows[..=bottom].iter().rposition(yours)?;
    let start = rows[..you]
        .iter()
        .rposition(|row| !yours(row))
        .map_or(0, |before| before + 1);
    let written = rows[start..=you]
        .iter()
        .position(|(text, _)| !text.trim().is_empty())?;
    (start + written < top).then_some(start)
}

/// The scroll that shows the message from its first row, `start`, on the top of `height` rows.
pub(crate) fn scroll_to_message(total: usize, height: u16, start: usize) -> usize {
    total.saturating_sub(usize::from(height) + start)
}

/// `text` on one line, each run of whitespace one space, within `room` columns; it reads only as
/// many words as fill the room.
pub(crate) fn pin_text(text: &str, room: usize) -> String {
    let mut line = String::new();
    for word in text.split_whitespace() {
        if Span::raw(line.as_str()).width() > room {
            break;
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    clip(&line, room)
}

impl App {
    /// The first row of the message pinned over `rows`, the conversation's rows, and the rows
    /// under the pin: `rows` itself when nothing is pinned. The pin is the row above them.
    pub(crate) fn pinned(&self, rows: Rect) -> (Option<usize>, Rect) {
        let scroll = self.tabs[self.active].scroll;
        match pinned_row(&self.conversation_rows(rows.width), rows.height, scroll) {
            Some(start) => {
                let under = Rect {
                    y: rows.y + 1,
                    height: rows.height - 1,
                    ..rows
                };
                (Some(start), under)
            }
            None => (None, rows),
        }
    }

    /// The pin, `width` columns wide, as a row of the message whose rows start at `start`: its
    /// text on one line, without the row saying it was not sent.
    pub(crate) fn pin_row(&self, start: usize, width: u16) -> Option<String> {
        let row = start.checked_sub(self.welcome_rows().len())?;
        let line = self.tabs[self.active].line_at(width, row)?;
        let text = match says_not_sent(line) {
            true => line.text.rsplit_once('\n').map_or("", |(sent, _)| sent),
            false => line.text.as_str(),
        };
        let width = usize::from(width);
        let rows = bubble(&pin_text(text, bubble_room(width)), width);
        rows.into_iter().nth(1).map(|(row, _)| row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(spec: &str) -> Vec<(String, Tone)> {
        spec.chars()
            .map(|c| match c {
                'P' => (String::new(), Tone::You),
                'Y' => ("x".to_string(), Tone::You),
                'r' => ("x".to_string(), Tone::Reply),
                _ => (String::new(), Tone::Plain),
            })
            .collect()
    }

    #[test]
    fn the_message_whose_text_scrolled_off_is_pinned() {
        assert_eq!(pinned_row(&rows("PYP.rrrrrrrrrr."), 6, 0), Some(0));
    }

    #[test]
    fn no_pin_while_its_first_line_shows() {
        let r = rows("PYYYYYYYP.r");
        assert_eq!(pinned_row(&r, 6, 5), None);
        assert_eq!(pinned_row(&r, 6, 4), Some(0));
    }

    #[test]
    fn no_pin_while_your_message_starts_on_screen() {
        assert_eq!(pinned_row(&rows("rrrrrrrr.PYP.rr"), 6, 0), None);
    }

    #[test]
    fn a_newer_message_on_screen_unpins_the_older() {
        let r = rows("PYP.rrrrrrrrrr.PYP.r");
        assert_eq!(pinned_row(&r, 6, 0), None);
        assert_eq!(pinned_row(&r, 6, 5), Some(0));
    }

    #[test]
    fn a_tall_message_pins_its_first_row() {
        assert_eq!(pinned_row(&rows("rr.PYYYYYYYYYP.r"), 6, 0), Some(3));
    }

    #[test]
    fn no_pin_without_a_message_of_yours_above() {
        assert_eq!(pinned_row(&rows("rrrrrrrrrrrr"), 6, 0), None);
        assert_eq!(pinned_row(&rows("rrrrrrrr.PYP.rrrrrrrrrr"), 6, 15), None);
        assert_eq!(pinned_row(&rows(""), 6, 0), None);
    }

    #[test]
    fn no_pin_below_four_rows() {
        let r = rows("PYP.rrrrrrrrrr.");
        for height in 0..4 {
            assert_eq!(pinned_row(&r, height, 0), None, "{height}");
        }
        assert_eq!(pinned_row(&r, 4, 0), Some(0));
    }

    #[test]
    fn the_pin_only_moves_back_as_you_scroll_up() {
        let r = rows("PYP.rrrrrrrr.PYYP.rrrrrrrrrrr.PYP.rrrrrrrrrr.");
        for height in 4..12 {
            let pins: Vec<usize> = (0..=r.len() - usize::from(height))
                .filter_map(|scroll| pinned_row(&r, height, scroll))
                .collect();
            assert!(pins.windows(2).all(|w| w[0] >= w[1]), "{height}: {pins:?}");
        }
    }

    #[test]
    fn following_never_pins_an_older_message_again() {
        let r = rows("PYP.rrrrrrrrrr.PYP.rrrrrrrrrrr.PYP.rrrrrrrrrrrr.");
        let mut last = 0;
        for n in 1..=r.len() {
            if let Some(pin) = pinned_row(&r[..n], 6, 0) {
                assert!(pin >= last, "{n}: {pin} after {last}");
                last = pin;
            }
        }
        assert_eq!(last, 31);
    }

    #[test]
    fn rows_arriving_while_scrolled_up_never_pin_an_older_message() {
        let r = rows("PYP.rrrrrrrrrr.PYP.rrrrrrrrrrr.PYP.rrrrrrrrrrrr.");
        let mut last = 0;
        for n in 1..=r.len() {
            if let Some(pin) = pinned_row(&r[..n], 6, 3) {
                assert!(pin >= last, "{n}: {pin} after {last}");
                last = pin;
            }
        }
        assert_eq!(last, 31);
    }

    #[test]
    fn no_pin_at_the_top_or_beyond() {
        let r = rows("PYP.rrrrrrrrrr.");
        assert_eq!(pinned_row(&r, 6, r.len() - 6), None);
        assert_eq!(pinned_row(&r, 6, 500), None);
    }

    #[test]
    fn a_jump_puts_the_message_first_without_a_pin() {
        let r = rows("rrrr.PYP.rrrrrrrrrr.PYP.rrrrrrrrrr.");
        let start = pinned_row(&r, 6, 3).expect("the second message");
        assert_eq!(start, 20);
        let scroll = scroll_to_message(r.len(), 6, start);
        assert_eq!(pinned_row(&r, 6, scroll), None);
        assert_eq!(first_line(r.len(), 6, scroll), start);
    }

    #[test]
    fn the_pin_text_is_one_line_cut_to_its_room() {
        assert_eq!(
            pin_text("Sort the new\n  issues by area.", 40),
            "Sort the new issues by area."
        );
        let long = "word ".repeat(100_000);
        let cut = pin_text(&long, 32);
        assert!(cut.ends_with('…'));
        assert_eq!(Span::raw(cut.as_str()).width(), 32);
        assert!(Span::raw(pin_text("界".repeat(40).as_str(), 31).as_str()).width() <= 31);
    }

    #[test]
    fn paging_draws_every_row() {
        use crate::app::transcript::ChatLine;
        use crate::keys::KeySet::Vim;
        use crate::testing::{press, screen};
        let line = |text: String, tone| ChatLine {
            text,
            tone,
            item: None,
            change: None,
            under: None,
            tool: None,
            request: None,
        };
        let mut app = App::new(Vim, 45, 21);
        let mut lines = vec![line("Ship it.".to_string(), Tone::You)];
        lines.push(line(String::new(), Tone::Plain));
        lines.extend((0..60).map(|n| line(format!("reply {n}"), Tone::Reply)));
        app.tabs[0].lines = lines;
        for key in ["pgup", "pgdn"] {
            let mut seen = [false; 60];
            loop {
                for row in screen(&app) {
                    let numbers = row.split("reply ").skip(1);
                    let numbers = numbers.filter_map(|rest| rest.split(' ').next()?.parse().ok());
                    numbers.for_each(|n: usize| seen[n] = true);
                }
                let before = app.tabs[0].scroll;
                press(&mut app, key);
                if app.tabs[0].scroll == before {
                    break;
                }
            }
            let missed: Vec<usize> = (0..60).filter(|&n| !seen[n]).collect();
            assert!(missed.is_empty(), "{key}: {missed:?}");
        }
    }
}
