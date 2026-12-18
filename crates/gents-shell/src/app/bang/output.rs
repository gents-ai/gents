//! A `!` command's output as it streams in: what the screen shows of it, and what is kept to
//! share with the agent.

use std::collections::VecDeque;

/// The output kept from its start.
const HEAD_KEEP: usize = 64 * 1024;
/// The output kept from its end, with the head no more than 1 MiB in all.
const TAIL_KEEP: usize = 1024 * 1024 - HEAD_KEEP;
/// The newest whole lines the screen can show.
pub(super) const RECENT_LINES: usize = 20;
/// The columns of a line the screen keeps; a row is narrower.
const RECENT_CHARS: usize = 1024;
/// The bytes of the line being written that the screen keeps, from its end.
const PARTIAL_KEEP: usize = 4 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    /// The bytes dropped between the head and the tail.
    skipped: usize,
    newlines: usize,
    /// The last byte written was not a line break.
    open: bool,
    /// The newest whole lines, cleaned for the screen.
    recent: VecDeque<String>,
    /// The end of the line being written.
    partial: Vec<u8>,
}

impl Output {
    pub fn push(&mut self, bytes: &[u8]) {
        let room = HEAD_KEEP.saturating_sub(self.head.len());
        let (head, rest) = bytes.split_at(room.min(bytes.len()));
        self.head.extend_from_slice(head);
        self.tail.extend(rest);
        let over = self.tail.len().saturating_sub(TAIL_KEEP);
        self.skipped += self.tail.drain(..over).count();
        self.newlines += bytecount(bytes);
        if let Some(&last) = bytes.last() {
            self.open = last != b'\n';
        }
        self.see(bytes);
    }

    /// Takes each line the bytes end into the recent lines.
    fn see(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        while let Some(at) = rest.iter().position(|&b| b == b'\n') {
            self.partial.extend_from_slice(&rest[..at]);
            let line = clean(&std::mem::take(&mut self.partial));
            self.recent
                .push_back(line.chars().take(RECENT_CHARS).collect());
            if self.recent.len() > RECENT_LINES {
                self.recent.pop_front();
            }
            rest = &rest[at + 1..];
        }
        self.partial.extend_from_slice(rest);
        let over = self.partial.len().saturating_sub(PARTIAL_KEEP);
        self.partial.drain(..over);
    }

    /// Its lines, the one being written counted.
    pub fn lines(&self) -> usize {
        self.newlines + usize::from(self.open)
    }

    /// The newest lines, oldest first, at most `RECENT_LINES`, cleaned for the screen.
    pub fn recent(&self) -> Vec<String> {
        let mut lines: Vec<String> = self.recent.iter().cloned().collect();
        if self.open {
            lines.push(clean(&self.partial));
        }
        let over = lines.len().saturating_sub(RECENT_LINES);
        lines.split_off(over)
    }

    /// The kept output, cleaned: whole, or its head and its tail with output dropped between.
    pub(super) fn kept(&self) -> Kept {
        let tail: Vec<u8> = self.tail.iter().copied().collect();
        match self.skipped {
            0 => Kept::Whole(clean(&[self.head.as_slice(), &tail].concat())),
            _ => Kept::Cut(clean(&self.head), clean(&tail)),
        }
    }
}

pub(super) enum Kept {
    Whole(String),
    Cut(String, String),
}

fn bytecount(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b == b'\n').count()
}

/// `bytes` as text a terminal would leave: invalid UTF-8 replaced, escape sequences taken out, a
/// carriage return starting its line again and a backspace taking out the character before, and
/// no control character but the line break and the tab.
pub fn clean(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => skip_escape(&mut chars),
            '\u{9b}' => skip_csi(&mut chars),
            '\u{9d}' | '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => skip_string(&mut chars),
            '\r' if chars.peek() == Some(&'\n') => {}
            '\r' => out.truncate(out.rfind('\n').map_or(0, |at| at + 1)),
            '\u{8}' if !out.ends_with('\n') => {
                out.pop();
            }
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

/// Past what follows an escape: a control sequence, a string ended by BEL or ST, or a
/// character with its intermediates.
fn skip_escape(chars: &mut Chars) {
    match chars.next() {
        Some('[') => skip_csi(chars),
        Some(']' | 'P' | 'X' | '^' | '_') => skip_string(chars),
        Some(' '..='/') => {
            while chars.next_if(|c| (' '..='/').contains(c)).is_some() {}
            chars.next();
        }
        _ => {}
    }
}

/// Past a control sequence's parameters and its final byte.
fn skip_csi(chars: &mut Chars) {
    for c in chars.by_ref() {
        if ('@'..='~').contains(&c) {
            return;
        }
    }
}

/// Past a string ended by BEL, ESC `\` or the 8-bit ST.
fn skip_string(chars: &mut Chars) {
    while let Some(c) = chars.next() {
        match c {
            '\u{7}' | '\u{9c}' => return,
            '\u{1b}' => {
                chars.next_if_eq(&'\\');
                return;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_titles_and_controls_are_taken_out() {
        let raw = b"\x1b[1;31merror\x1b[0m: x\x1b]0;title\x07 \x1b]8;;http://a\x1b\\link\x1b]8;;\x1b\\\x07\x00\tend\n";
        assert_eq!(clean(raw), "error: x link\tend\n");
        assert_eq!(clean(b"\x1b(Bplain\x1b=ok"), "plainok");
    }

    #[test]
    fn a_carriage_return_starts_its_line_again() {
        assert_eq!(clean(b"one\r\ntwo\n10%\r50%\r100%\n"), "one\ntwo\n100%\n");
        assert_eq!(clean(b"ab\x08c"), "ac");
    }

    #[test]
    fn invalid_utf8_is_replaced() {
        assert_eq!(clean(b"a\xffb"), "a\u{fffd}b");
    }

    #[test]
    fn the_screen_keeps_the_newest_lines_across_chunks() {
        let mut output = Output::default();
        for n in 0..30 {
            output.push(format!("line {n}\n").as_bytes());
        }
        output.push(b"\x1b[32mpart");
        output.push(b"ial\x1b[0m");
        assert_eq!(output.lines(), 31);
        let recent = output.recent();
        assert_eq!(recent.len(), RECENT_LINES);
        assert_eq!(recent.first().map(String::as_str), Some("line 11"));
        assert_eq!(recent.last().map(String::as_str), Some("partial"));
    }

    #[test]
    fn past_its_cap_the_middle_is_dropped() {
        let mut output = Output::default();
        let line = "x".repeat(1023) + "\n";
        for _ in 0..2048 {
            output.push(line.as_bytes());
        }
        assert_eq!(output.lines(), 2048);
        assert!(output.head.len() + output.tail.len() <= 1024 * 1024);
        let Kept::Cut(head, tail) = output.kept() else {
            panic!("two megabytes are cut");
        };
        assert_eq!(head.len(), HEAD_KEEP);
        assert_eq!(tail.len(), TAIL_KEEP);
    }
}
