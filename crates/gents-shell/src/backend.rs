use std::io::{self, Write};

use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::{Cell, CellWidth};
use ratatui::layout::{Position, Size};
use ratatui::style::{Color, Modifier};

/// Clear the second column before drawing a wide U+FE0F emoji, in the emoji's own style: a
/// terminal that counts the emoji as one column shows that column. Ratatui can omit the clear
/// when the emoji overlaps the tail of a previous wide cell. Sending it afterwards makes
/// crossterm print the rest of the run one column too far right.
pub(crate) struct Screen<W>(pub(crate) CrosstermBackend<W>)
where
    W: Write;

impl<W> Screen<W>
where
    W: Write,
{
    pub(crate) fn new(out: W) -> Self {
        Self(CrosstermBackend::new(out))
    }
}

impl<W> Backend for Screen<W>
where
    W: Write,
{
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let mut cells = content.peekable();
        while cells.peek().is_some() {
            let mut missing = None;
            let mut held = None;
            self.0.draw(std::iter::from_fn(|| {
                if missing.is_some() {
                    return None;
                }
                if held.is_some() {
                    return held.take();
                }
                let cell = cells.next()?;
                let (x, y, drawn) = cell;
                if drawn.symbol().contains('\u{FE0F}') && drawn.cell_width() > 1 {
                    let Some(next_x) = x.checked_add(1) else {
                        return Some(cell);
                    };
                    let second = cells.next_if(|next| next.0 == next_x && next.1 == y);
                    // A glyph or a style of its own stays: a popup or a selection can land on an
                    // emoji's second column.
                    if let Some(second) = second.filter(|(_, _, own)| {
                        own.symbol() != " "
                            || own.bg != Color::Reset
                            || own.modifier != Modifier::empty()
                    }) {
                        held = Some(cell);
                        return Some(second);
                    }
                    missing = Some((next_x, y, drawn));
                    return None;
                }
                Some(cell)
            }))?;
            if let Some((next_x, y, drawn)) = missing {
                let mut blank = Cell::EMPTY;
                blank.set_style(drawn.style());
                self.0
                    .draw([(next_x, y, &blank), (next_x - 1, y, drawn)].into_iter())?;
            }
        }
        Ok(())
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.0.append_lines(n)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.0.hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.0.show_cursor()
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        self.0.get_cursor_position()
    }

    fn set_cursor_position<P>(&mut self, position: P) -> io::Result<()>
    where
        P: Into<Position>,
    {
        self.0.set_cursor_position(position)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.0.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.0.clear_region(clear_type)
    }

    fn size(&self) -> io::Result<Size> {
        self.0.size()
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.0.window_size()
    }

    fn flush(&mut self) -> io::Result<()> {
        Backend::flush(&mut self.0)
    }
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::index::{Column, Line};
    use alacritty_terminal::term::cell::Flags;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::term::{Config, Term};
    use alacritty_terminal::vte::ansi::{self, Processor};
    use ratatui::backend::Backend;
    use ratatui::buffer::Cell;
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Modifier, Style};
    use ratatui::{Terminal, TerminalOptions, Viewport};

    use super::Screen;

    const WIDTH: u16 = 64;
    const TINT: u8 = 4;

    /// A terminal after it is sent `sent`.
    fn emulated(sent: &[u8]) -> Term<VoidListener> {
        let size = TermSize::new(WIDTH.into(), 2);
        let mut term = Term::new(Config::default(), &size, VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, sent);
        term
    }

    /// A terminal after the frames are drawn over each other: each a row of text on black,
    /// tinted from the left for as many columns as it says, before the text is drawn over the
    /// tint, as chat rows are, or after.
    fn rendered(frames: &[(&str, u16)], tint_first: bool) -> Term<VoidListener> {
        // `NO_COLOR` would have crossterm write no colour at all, stray or not.
        ratatui::crossterm::style::force_color_output(true);
        let mut sent = Vec::new();
        let viewport = Viewport::Fixed(Rect::new(0, 0, WIDTH, 1));
        let options = TerminalOptions { viewport };
        let mut terminal = Terminal::with_options(Screen::new(&mut sent), options).unwrap();
        for &(text, tinted) in frames {
            terminal
                .draw(|frame| {
                    let buf = frame.buffer_mut();
                    let block = Rect::new(0, 0, tinted, 1);
                    let tint = Style::new().bg(Color::Indexed(TINT));
                    buf.set_style(buf.area, Style::new().bg(Color::Black));
                    if tint_first {
                        buf.set_style(block, tint);
                    }
                    buf.set_string(0, 0, text, Style::new());
                    if !tint_first {
                        buf.set_style(block, tint);
                    }
                })
                .unwrap();
        }
        drop(terminal);
        emulated(&sent)
    }

    /// The characters a terminal shows after the frames are drawn over each other.
    fn shown(frames: &[&str]) -> String {
        let frames: Vec<_> = frames.iter().map(|&text| (text, 0)).collect();
        let term = rendered(&frames, false);
        let row = &term.grid()[Line(0)];
        let text: String = (0..WIDTH.into()).map(|at| row[Column(at)].c).collect();
        text.trim_end().to_owned()
    }

    /// The columns a terminal shows tinted after the frames are drawn over each other.
    fn tinted(frames: &[(&str, u16)], tint_first: bool) -> Vec<u16> {
        let term = rendered(frames, tint_first);
        let row = &term.grid()[Line(0)];
        (0..WIDTH)
            .filter(|&at| row[Column(at.into())].bg == ansi::Color::Indexed(TINT))
            .collect()
    }

    #[test]
    fn a_tinted_row_with_an_emoji_leaves_no_colour_behind() {
        let long = "the queue was waiting for several long builds to finish now";
        let margin = " ".repeat(usize::from(WIDTH - 2));
        // The emulator counts the first emoji as one column and the second as two.
        for emoji in ["\u{1F5E3}\u{FE0F}", "\u{2B50}\u{FE0F}"] {
            let first = format!("{emoji} Jody: the big builds wait");
            let second = format!("a{emoji} Jody");
            let last = format!("{margin}{emoji}");
            for (before, row, width) in [
                (long, &first, WIDTH - 4),
                ("      ", &first, WIDTH - 4),
                // The emoji's second or first column lands on the tail of a wide character.
                ("界abc", &first, WIDTH - 4),
                ("界abc", &second, WIDTH - 4),
                (long, &last, WIDTH),
            ] {
                let (plain, lit) = ((before, 0), (row.as_str(), width));
                let block: Vec<u16> = (0..width).collect();
                for tint_first in [false, true] {
                    let case = (before, row, tint_first);
                    assert_eq!(tinted(&[plain, lit], tint_first), block, "{case:?}");
                    let redrawn = tinted(&[plain, lit, plain], tint_first);
                    assert_eq!(redrawn, [0u16; 0], "{case:?}");
                }
            }
            let was_lit = [("界abc", WIDTH - 4), (second.as_str(), 0)];
            for tint_first in [false, true] {
                assert_eq!(tinted(&was_lit, tint_first), [0u16; 0], "{emoji}");
            }
        }
    }

    #[test]
    fn an_emoji_overlapping_a_wide_character_clears_the_old_text() {
        assert_eq!(shown(&["界abc", "a🗣️ Jody"]), "a🗣  Jody");
    }

    #[test]
    fn text_after_an_emoji_drawn_over_text_stays_in_its_columns() {
        let before = "the queue was waiting for several long builds to finish now";
        // The emulator counts the first emoji as two columns and the second as one, which
        // terminals disagree on: the old text under the second column goes either way.
        for (emoji, drawn) in [
            ("\u{2B50}\u{FE0F}", '\u{2B50}'),
            ("\u{1F5E3}\u{FE0F}", '\u{1F5E3}'),
        ] {
            let after = format!("{emoji} Jody: the big builds wait");
            assert_eq!(
                shown(&[before, &after]),
                format!("{drawn}  Jody: the big builds wait")
            );
        }
        // A narrow cell with U+FE0F has no second column to move.
        assert_eq!(
            shown(&[before, "a\u{FE0F}\u{2B50}\u{FE0F} Jody"]),
            "a\u{2B50}  Jody"
        );
    }

    #[test]
    fn a_glyph_or_style_on_an_emojis_second_column_is_still_drawn() {
        // A popup or a selection can land there: a terminal that counts the emoji as one column
        // shows it.
        ratatui::crossterm::style::force_color_output(true);
        let emoji = Cell::new("\u{1F5E3}\u{FE0F}");
        let mut selected = Cell::EMPTY;
        selected.set_style(Style::new().add_modifier(Modifier::REVERSED));
        let mut filled = Cell::EMPTY;
        filled.set_style(Style::new().bg(Color::Indexed(TINT)));
        let shown = [Cell::new("▎"), selected, filled].map(|second| {
            let mut sent = Vec::new();
            Screen::new(&mut sent)
                .draw([(0, 0, &emoji), (1, 0, &second)].into_iter())
                .unwrap();
            let term = emulated(&sent);
            let at = &term.grid()[Line(0)][Column(1)];
            (at.c, at.flags.contains(Flags::INVERSE), at.bg)
        });
        let plain = ansi::Color::Named(ansi::NamedColor::Background);
        let expected = [
            ('▎', false, plain),
            (' ', true, plain),
            (' ', false, ansi::Color::Indexed(TINT)),
        ];
        assert_eq!(shown, expected);
    }
}
