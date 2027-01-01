use std::io::{self, Write};

use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::{Cell, CellWidth};
use ratatui::layout::{Position, Size};

/// Clear the second column before drawing a wide U+FE0F emoji. Ratatui can omit that
/// clear when the emoji overlaps the tail of a previous wide cell. Sending it afterwards
/// makes crossterm print the rest of the run one column too far right.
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
                    if let Some(second) = cells.next_if(|next| next.0 == next_x && next.1 == y) {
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
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::term::{Config, Term};
    use alacritty_terminal::vte::ansi::Processor;
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Style};
    use ratatui::{Terminal, TerminalOptions, Viewport};

    use super::Screen;

    const WIDTH: u16 = 64;

    /// The characters a terminal shows after the frames are drawn over each other.
    fn rendered(frames: &[&str]) -> Term<VoidListener> {
        let mut sent = Vec::new();
        let viewport = Viewport::Fixed(Rect::new(0, 0, WIDTH, 1));
        let options = TerminalOptions { viewport };
        let mut terminal = Terminal::with_options(Screen::new(&mut sent), options).unwrap();
        for text in frames {
            terminal
                .draw(|frame| {
                    frame
                        .buffer_mut()
                        .set_string(0, 0, text, Style::new().bg(Color::Black));
                })
                .unwrap();
        }
        drop(terminal);
        let size = TermSize::new(WIDTH.into(), 2);
        let mut term = Term::new(Config::default(), &size, VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, &sent);
        term
    }

    fn shown(frames: &[&str]) -> String {
        let term = rendered(frames);
        let row = &term.grid()[Line(0)];
        let text: String = (0..WIDTH.into()).map(|at| row[Column(at)].c).collect();
        text.trim_end().to_owned()
    }

    #[test]
    fn a_wide_emoji_preserves_the_background_in_its_second_column() {
        for (frames, column) in [(["界abc", "a🗣️ Jody"], 2), (["      ", "🗣️ Jody"], 1)]
        {
            let term = rendered(&frames);
            assert_eq!(
                term.grid()[Line(0)][Column(column)].bg,
                term.grid()[Line(0)][Column(column - 1)].bg
            );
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
}
