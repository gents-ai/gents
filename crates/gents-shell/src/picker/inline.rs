use std::io::{self, stderr, Write};

use ratatui::backend::CrosstermBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{self, Event, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::crossterm::terminal::{self, Clear, ClearType};
use ratatui::crossterm::{cursor, execute};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::{Terminal, TerminalOptions, Viewport};

use super::{Choice, Picked, Picker, ROWS};

/// Asks `choice` in an inline area below the cursor and blocks until it is answered, so a
/// caller on a runtime runs it on `spawn_blocking`. A pick leaves `  › {label}` on its own line.
///
/// Stdin, stdout and stderr must all be the terminal: it draws on stderr, but the inline
/// viewport asks the terminal for the cursor position on stdout, which fails after a two-second
/// wait and leaves the query in a redirected stdout.
pub fn pick(choice: &Choice) -> io::Result<Picked> {
    let mut picker = Picker::new(choice);
    let _guard = Guard::enter()?;
    let (_, height) = terminal::size()?;
    let wanted = choice.options.len().min(ROWS) + usize::from(choice.narrow) + 1;
    let viewport = Viewport::Inline(u16::try_from(wanted).unwrap_or(u16::MAX).min(height));
    let mut terminal = Terminal::with_options(
        CrosstermBackend::new(stderr()),
        TerminalOptions { viewport },
    )?;
    let (picked, area) = loop {
        let mut area = Rect::default();
        terminal.draw(|frame| {
            area = frame.area();
            draw(&picker, area, frame.buffer_mut());
        })?;
        let picked = match event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => picker.key(key),
            Event::Paste(text) => {
                picker.paste(&text);
                None
            }
            Event::Mouse(mouse) => match mouse.kind {
                // On release, so the release report is read here: sent after the picker has
                // turned mouse capture off, over a slow link it would land in the next prompt.
                MouseEventKind::Up(MouseButton::Left) => {
                    let (first, count) = option_rows(area.height, picker.narrow);
                    mouse
                        .row
                        .checked_sub(area.y + first)
                        .filter(|row| *row < count)
                        .and_then(|row| picker.click(row.into(), count.into()))
                }
                MouseEventKind::ScrollDown => {
                    picker.wheel(true);
                    None
                }
                MouseEventKind::ScrollUp => {
                    picker.wheel(false);
                    None
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(picked) = picked {
            break (picked, area);
        }
    };
    let out = terminal.backend_mut();
    execute!(
        out,
        cursor::MoveTo(0, area.y),
        Clear(ClearType::FromCursorDown)
    )?;
    if let Picked::Index(index) = picked {
        write!(out, "  › {}\r\n", choice.options[index])?;
        out.flush()?;
    }
    Ok(picked)
}

/// The first option row and how many there are: the typed text sits above the options when
/// narrowing, and the key hint below them.
fn option_rows(height: u16, narrow: bool) -> (u16, u16) {
    let first = u16::from(narrow);
    (first, height.saturating_sub(first + 1))
}

fn draw(picker: &Picker, area: Rect, buf: &mut Buffer) {
    let width = usize::from(area.width);
    let line = |buf: &mut Buffer, row: u16, text: &str, style: Style| {
        if row < area.height {
            buf.set_stringn(area.x, area.y + row, text, width, style);
        }
    };
    let (first, count) = option_rows(area.height, picker.narrow);
    if picker.narrow {
        line(buf, 0, &format!("  > {}", picker.typed()), Style::new());
    }
    let (_, rows) = picker.window(count.into());
    if picker.narrow && picker.shown().is_empty() {
        line(buf, first, "  No model matches that.", Style::new());
    }
    for (row, (index, highlighted)) in (first..).zip(rows) {
        let label = &picker.options[index];
        let text = match picker.narrow {
            true => format!("  {label}"),
            false => format!("  {}) {label}", index + 1),
        };
        let style = match highlighted {
            true => Style::new().add_modifier(Modifier::REVERSED),
            false => Style::new(),
        };
        line(buf, row, &text, style);
    }
    let mut hint = "  ↑/↓ move · enter picks · click picks".to_string();
    if !picker.narrow {
        hint.push_str(&format!(" · 1-{} jumps", picker.options.len()));
    }
    line(
        buf,
        area.height.saturating_sub(1),
        &hint,
        Style::new().add_modifier(Modifier::DIM),
    );
}

/// Raw mode, mouse capture and bracketed paste while a picker is up. Each pick wraps the panic
/// hook once more: restoring is idempotent and runs before the report, so a later panic only
/// repeats it.
struct Guard;

impl Guard {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Guard;
        execute!(
            stderr(),
            event::EnableMouseCapture,
            event::EnableBracketedPaste
        )?;
        let report = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore();
            report(info);
        }));
        Ok(guard)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // The panic hook has already restored the terminal, and anything written now would
        // land after its message.
        if !std::thread::panicking() {
            restore();
        }
    }
}

fn restore() {
    let _ = execute!(
        stderr(),
        event::DisableMouseCapture,
        event::DisableBracketedPaste,
        cursor::Show
    );
    let _ = terminal::disable_raw_mode();
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn picker(options: &[&str], narrow: bool, typed: &str) -> Picker {
        let mut picker = Picker::new(&Choice {
            options: options.iter().map(|option| option.to_string()).collect(),
            default: 0,
            narrow,
        });
        for c in typed.chars() {
            picker.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        picker
    }

    fn rows(picker: &Picker, width: u16, height: u16) -> Vec<String> {
        let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
        draw(picker, buf.area, &mut buf);
        (0..height)
            .map(|y| {
                let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
                row.trim_end().to_string()
            })
            .collect()
    }

    #[test]
    fn numbered_rows_and_the_hint() {
        let rows = rows(&picker(&["a", "b", "c"], false, ""), 60, 5);
        assert_eq!(rows[..3], ["  1) a", "  2) b", "  3) c"]);
        assert!(rows[4].contains("1-3 jumps"), "{rows:?}");
    }

    /// A click maps to an option by its row, so a label never wraps onto the next one.
    #[test]
    fn each_option_draws_on_one_row_at_narrow_widths() {
        let long = "x".repeat(120);
        let rows = rows(&picker(&[&long, "b"], false, ""), 40, 3);
        assert_eq!(rows[0], format!("  1) {}", "x".repeat(35)));
        assert_eq!(rows[1], "  2) b");
    }

    #[test]
    fn narrowing_shows_the_typed_text_and_no_numbers() {
        let picker = picker(&["gpt-5", "gpt-5-mini", "o3"], true, "mi");
        let rows = rows(&picker, 60, 5);
        assert_eq!(rows[..2], ["  > mi", "  gpt-5-mini"]);
        assert!(!rows[4].contains("jumps"), "{rows:?}");
    }

    #[test]
    fn nothing_shown_says_so() {
        let rows = rows(&picker(&["gpt-5", "o3"], true, "zzz"), 60, 4);
        assert_eq!(rows[..2], ["  > zzz", "  No model matches that."]);
    }
}
