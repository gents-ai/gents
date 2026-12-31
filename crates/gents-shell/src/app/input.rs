use std::borrow::Cow;
use std::cell::Cell;

use ratatui::style::Style;
use ratatui::text::Span;

use crate::keys::Action;
use crate::source::Image;

/// `cursor` is a byte offset. It moves by grapheme cluster, the unit `Buffer` draws, so one
/// backspace removes what one looks like. Control characters but the tab are refused: they are
/// not drawn, and `clusters` skips them, which would put its lengths out of step with the bytes.
/// A tab is kept, so a loaded value saves unchanged, and is one cluster drawn as `TAB`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LineInput {
    text: String,
    cursor: usize,
    /// Each badge, as `text` shows it, and what it stands for.
    pastes: Vec<(String, Pasted)>,
}

/// A long paste's text, which sending puts in its badge's place, or an image and its number,
/// whose badge the text keeps: none while a sent message's image is not held.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pasted {
    Text(String),
    Image(usize, Option<Image>),
}

/// A message-box paste of more lines or characters than these shows as a badge, as Gemini CLI's.
const BADGE_LINES: usize = 5;
const BADGE_CHARS: usize = 500;

/// How a tab is drawn.
pub const TAB: &str = "    ";

pub(super) fn expand_tabs(text: &str) -> Cow<'_, str> {
    if text.contains('\t') {
        Cow::Owned(text.replace('\t', TAB))
    } else {
        Cow::Borrowed(text)
    }
}

impl LineInput {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The text from the start of the line to the cursor.
    pub fn before_cursor(&self) -> &str {
        &self.text[..self.cursor]
    }

    /// Takes `len` bytes ending at the cursor off the line, leaving the cursor at its start.
    pub fn take_before_cursor(&mut self, len: usize) {
        let start = self.cursor - len;
        self.remove(start..self.cursor);
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn insert(&mut self, c: char) {
        if c == '\t' || !c.is_control() {
            self.text.insert(self.cursor, c);
            self.cursor += c.len_utf8();
        }
    }

    /// A paste into a box that holds one line: line breaks and tabs become spaces.
    pub fn paste_inline(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n");
        for c in text.trim_end_matches(['\n', '\r']).chars() {
            match c {
                '\n' | '\r' | '\t' => self.insert(' '),
                c => self.insert(c),
            }
        }
    }

    /// What sending the box sends: each badge replaced by the text it stands for.
    pub fn sent(&self) -> String {
        let mut replacements = Vec::new();
        for (badge, pasted) in &self.pastes {
            if let Pasted::Text(payload) = pasted {
                if let Some(start) = self.text.find(badge) {
                    replacements.push((start..start + badge.len(), payload));
                }
            }
        }
        replacements.sort_unstable_by_key(|(range, _)| range.start);
        let mut sent = self.text.clone();
        for (range, payload) in replacements.into_iter().rev() {
            sent.replace_range(range, payload);
        }
        sent
    }

    /// The badges the box shows, to draw them as badges.
    pub fn badges(&self) -> impl Iterator<Item = &str> {
        self.pastes.iter().map(|(badge, _)| badge.as_str())
    }

    pub fn backspace(&mut self) {
        let end = self.cursor;
        self.left();
        self.remove(self.cursor..end);
    }

    pub fn delete(&mut self) {
        let len = self.after().map_or(0, str::len);
        self.remove(self.cursor..self.cursor + len);
    }

    /// Back over spaces, then back to the next space, as `ctrl-w` does in readline.
    pub fn delete_word(&mut self) {
        let end = self.cursor;
        while self.text[..self.cursor].ends_with(char::is_whitespace) {
            self.left();
        }
        while self.cursor > 0 && !self.text[..self.cursor].ends_with(char::is_whitespace) {
            self.left();
        }
        self.remove(self.cursor..end);
    }

    pub fn delete_to_start(&mut self) {
        self.remove(0..self.cursor);
    }

    /// Takes `range` out of the text, with the cursor at its start, and forgets each badge it took.
    fn remove(&mut self, range: std::ops::Range<usize>) {
        self.cursor = range.start;
        self.text.drain(range);
        let text = &self.text;
        self.pastes
            .retain(|(badge, _)| text.contains(badge.as_str()));
    }

    /// Back over what is not a word, then to the word's start, as readline's `backward-word`,
    /// whose words are letters and digits. A badge is a word.
    pub fn word_left(&mut self) {
        while self.before().is_some_and(|unit| !self.is_word(unit)) {
            self.left();
        }
        while self.before().is_some_and(|unit| self.is_word(unit)) {
            self.left();
        }
    }

    /// On over what is not a word, then to the word's end, as readline's `forward-word`.
    pub fn word_right(&mut self) {
        while self.after().is_some_and(|unit| !self.is_word(unit)) {
            self.right();
        }
        while self.after().is_some_and(|unit| self.is_word(unit)) {
            self.right();
        }
    }

    /// A cluster's first character carries its class: a combining mark after a letter is part of it.
    fn is_word(&self, unit: &str) -> bool {
        unit.chars().next().is_some_and(char::is_alphanumeric) || self.badges().any(|b| b == unit)
    }

    /// The badge that ends at the cursor, else the cluster: what the cursor moves over, so no
    /// move or edit stops inside a badge.
    fn before(&self) -> Option<&str> {
        let before = &self.text[..self.cursor];
        let len = match self.badges().find(|badge| before.ends_with(badge)) {
            Some(badge) => badge.len(),
            None => clusters(before).last()?.0,
        };
        Some(&self.text[self.cursor - len..self.cursor])
    }

    fn after(&self) -> Option<&str> {
        let after = &self.text[self.cursor..];
        let len = match self.badges().find(|badge| after.starts_with(badge)) {
            Some(badge) => badge.len(),
            None => clusters(after).first()?.0,
        };
        Some(&self.text[self.cursor..self.cursor + len])
    }

    pub fn left(&mut self) {
        self.cursor -= self.before().map_or(0, str::len);
    }

    pub fn right(&mut self) {
        self.cursor += self.after().map_or(0, str::len);
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.text.len();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.pastes.clear();
    }

    pub fn set(&mut self, text: &str) {
        self.clear();
        text.chars().for_each(|c| self.insert(c));
    }

    pub fn edit(&mut self, action: Action) {
        match action {
            Action::Insert(c) => self.insert(c),
            Action::Backspace => self.backspace(),
            Action::Delete => self.delete(),
            Action::DeleteWord => self.delete_word(),
            Action::DeleteToStart => self.delete_to_start(),
            Action::CursorLeft => self.left(),
            Action::CursorRight => self.right(),
            Action::WordLeft => self.word_left(),
            Action::WordRight => self.word_right(),
            Action::Home => self.home(),
            Action::End => self.end(),
            _ => {}
        }
    }

    /// The part to show in `width` columns, and the cursor's column within it. The cursor
    /// always has a column of its own, so past the width it stays on the last one.
    pub fn view(&self, width: u16) -> (&str, u16) {
        let width = usize::from(width);
        let (mut start, mut column) = (self.cursor, 0);
        for (len, cell) in clusters(&self.text[..self.cursor]).into_iter().rev() {
            if column + cell >= width {
                break;
            }
            column += cell;
            start -= len;
        }
        let (mut end, mut used) = (self.cursor, column);
        for (len, cell) in clusters(&self.text[self.cursor..]) {
            used += cell;
            if used > width {
                break;
            }
            end += len;
        }
        (&self.text[start..end], column as u16)
    }
}

pub mod wrap;

/// The rows a `Lines` box shows at most.
pub const LINES_SHOWN: usize = 6;

/// A box of many lines, never none. Enter breaks the line at the cursor, and Backspace at a
/// line's start joins it to the end of the one above. A badge's text stays with its line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lines {
    lines: Vec<LineInput>,
    row: usize,
    /// The first wrapped row drawn last, which `wrap::window` moves no further than the cursor
    /// needs.
    top: Cell<usize>,
}

impl Default for Lines {
    fn default() -> Lines {
        Lines::new("")
    }
}

impl Lines {
    pub fn new(text: &str) -> Lines {
        let lines = text
            .split('\n')
            .map(|line| {
                let mut input = LineInput::default();
                input.set(line);
                input
            })
            .collect();
        Lines {
            lines,
            row: 0,
            top: Cell::new(0),
        }
    }

    pub fn text(&self) -> String {
        let lines: Vec<&str> = self.lines.iter().map(LineInput::text).collect();
        lines.join("\n")
    }

    pub fn is_empty(&self) -> bool {
        self.lines.len() == 1 && self.lines[0].is_empty()
    }

    pub fn clear(&mut self) {
        *self = Lines::default();
    }

    pub fn set(&mut self, text: &str) {
        *self = Lines::new(text);
    }

    /// What sending the box sends: its lines, each badge replaced by the text it stands for.
    pub fn sent(&self) -> String {
        let lines: Vec<String> = self.lines.iter().map(LineInput::sent).collect();
        lines.join("\n")
    }

    pub fn badges(&self) -> impl Iterator<Item = &str> {
        self.lines.iter().flat_map(LineInput::badges)
    }

    pub fn lines(&self) -> &[LineInput] {
        &self.lines
    }

    pub fn row(&self) -> usize {
        self.row
    }

    pub fn current(&self) -> &LineInput {
        &self.lines[self.row]
    }

    /// The current line's text before the cursor.
    pub fn before_cursor(&self) -> &str {
        self.current().before_cursor()
    }

    /// Takes `len` bytes ending at the cursor off the current line.
    pub fn take_before_cursor(&mut self, len: usize) {
        self.lines[self.row].take_before_cursor(len);
    }

    /// The rows shown, which keep the cursor's in view.
    pub fn shown(&self) -> std::ops::Range<usize> {
        self.shown_in(LINES_SHOWN)
    }

    /// The rows shown in `most`, which keep the cursor's in view.
    pub fn shown_in(&self, most: usize) -> std::ops::Range<usize> {
        let first = self.row.saturating_sub(most.saturating_sub(1));
        first..(first + most).min(self.lines.len())
    }

    pub fn break_line(&mut self) {
        let line = &mut self.lines[self.row];
        let text = line.text.split_off(line.cursor);
        let (pastes, kept) = std::mem::take(&mut line.pastes)
            .into_iter()
            .partition(|(badge, _)| text.contains(badge.as_str()));
        line.pastes = kept;
        let rest = LineInput {
            text,
            cursor: 0,
            pastes,
        };
        self.row += 1;
        self.lines.insert(self.row, rest);
    }

    fn backspace(&mut self) {
        if self.row == 0 || self.lines[self.row].cursor > 0 {
            return self.lines[self.row].backspace();
        }
        let line = self.lines.remove(self.row);
        self.row -= 1;
        let above = &mut self.lines[self.row];
        above.cursor = above.text.len();
        above.text.push_str(&line.text);
        above.pastes.extend(line.pastes);
    }

    /// To the line below, or above, at the same character, a badge counting as one: false past
    /// the last or first.
    pub fn step(&mut self, down: bool) -> bool {
        let to = if down {
            self.row.checked_add(1)
        } else {
            self.row.checked_sub(1)
        };
        let Some(to) = to.filter(|&to| to < self.lines.len()) else {
            return false;
        };
        let from = &self.lines[self.row];
        let at = clusters(&from.text[..from.cursor]).len();
        let line = &mut self.lines[to];
        line.cursor = 0;
        (0..at).for_each(|_| line.right());
        self.row = to;
        true
    }

    /// A paste keeps its line breaks and tabs.
    pub fn paste(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        self.type_in(text.trim_end_matches('\n'));
    }

    fn type_in(&mut self, text: &str) {
        for c in text.chars() {
            match c {
                '\n' => self.break_line(),
                c => self.lines[self.row].insert(c),
            }
        }
    }

    /// `text`, a message as it was sent, at the cursor with each `[Image #N]` mark a badge again,
    /// holding no image until `fill`. A number the box already shows takes the first free one.
    /// Returns the badges' numbers in the marks' number order, the order the images were sent in.
    pub fn paste_sent(&mut self, text: &str) -> Vec<usize> {
        let badge = |n| format!("[Image #{n}]");
        let (mut typed, mut numbered) = (0, Vec::new());
        for (at, n) in image_marks(text) {
            self.type_in(&text[typed..at]);
            let free = match self.badges().any(|shown| shown == badge(n)) {
                true => self.free(badge),
                false => n,
            };
            self.put_badge(badge(free), Pasted::Image(free, None));
            numbered.push((n, free));
            typed = at + badge(n).len();
        }
        self.type_in(&text[typed..]);
        numbered.sort_unstable();
        numbered.into_iter().map(|(_, free)| free).collect()
    }

    /// Each badge numbered `numbers[i]` that holds no image takes `images[i]`.
    pub fn fill(&mut self, numbers: &[usize], images: Vec<Image>) {
        let pastes = self.lines.iter_mut().flat_map(|line| &mut line.pastes);
        for (_, pasted) in pastes {
            if let Pasted::Image(n, held @ None) = pasted {
                let at = numbers.iter().position(|number| number == n);
                *held = at.and_then(|at| images.get(at).cloned());
            }
        }
    }

    /// The lowest number of an image badge that holds no image.
    pub fn missing_image(&self) -> Option<usize> {
        let pastes = self.lines.iter().flat_map(|line| &line.pastes);
        let missing = pastes.filter_map(|(_, pasted)| match pasted {
            Pasted::Image(n, None) => Some(*n),
            _ => None,
        });
        missing.min()
    }

    /// A terminal's bracketed paste into the message box: a long one shows as a badge, and the
    /// same text pasted again right after its badge takes the badge's place, to be edited.
    pub fn paste_message(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let text = text.trim_end_matches('\n');
        let line = &mut self.lines[self.row];
        let before = &line.text[..line.cursor];
        let again = |(badge, pasted): &(String, Pasted)| {
            *pasted == Pasted::Text(text.to_string()) && before.ends_with(badge)
        };
        if line.pastes.iter().any(again) {
            line.backspace();
            return self.paste(text);
        }
        if text.lines().count() <= BADGE_LINES && text.chars().count() <= BADGE_CHARS {
            return self.paste(text);
        }
        let n = self.free(|n| format!("[Pasted text #{n} "));
        let badge = match text.lines().count() {
            1 => format!("[Pasted text #{n} {} chars]", text.chars().count()),
            lines => format!("[Pasted text #{n} +{lines} lines]"),
        };
        self.put_badge(badge, Pasted::Text(text.to_string()));
    }

    /// A finished command's badge at the cursor, standing for `text`, with a line break after it
    /// so what is typed next starts its own line. A badge the box already shows takes a number.
    pub fn share(&mut self, badge: &str, text: String) {
        let mut shown = badge.to_string();
        let mut n = 2;
        while self.badges().any(|other| other == shown) {
            shown = format!("{} #{n}]", badge.trim_end_matches(']'));
            n += 1;
        }
        let line = &mut self.lines[self.row];
        if line.text[..line.cursor].ends_with(|c: char| !c.is_whitespace()) {
            line.insert(' ');
        }
        self.put_badge(shown, Pasted::Text(text));
        self.break_line();
    }

    /// `[Image #N]` at the cursor, with the first number no image badge takes.
    pub fn attach(&mut self, image: Image) {
        let n = self.free(|n| format!("[Image #{n}]"));
        self.put_badge(format!("[Image #{n}]"), Pasted::Image(n, Some(image)));
    }

    /// The images the box holds, in their numbers' order, which a model reads as the marks'.
    pub fn images(&self) -> Vec<Image> {
        let mut images: Vec<_> = (self.lines.iter())
            .flat_map(|line| &line.pastes)
            .filter_map(|(_, pasted)| match pasted {
                Pasted::Image(n, Some(image)) => Some((*n, image.clone())),
                _ => None,
            })
            .collect();
        images.sort_by_key(|(n, _)| *n);
        images.into_iter().map(|(_, image)| image).collect()
    }

    /// The first number from 1 whose `mark` starts no badge.
    fn free(&self, mark: impl Fn(usize) -> String) -> usize {
        let mut n = 1;
        while self.badges().any(|badge| badge.starts_with(&mark(n))) {
            n += 1;
        }
        n
    }

    fn put_badge(&mut self, badge: String, pasted: Pasted) {
        let line = &mut self.lines[self.row];
        line.text.insert_str(line.cursor, &badge);
        line.cursor += badge.len();
        line.pastes.push((badge, pasted));
    }

    /// `text` in front of the first line, with the cursor at the box's end.
    pub fn put_first(&mut self, text: &str) {
        let first = &mut self.lines[0];
        first.home();
        first.paste_inline(text);
        self.row = self.lines.len() - 1;
        self.lines[self.row].end();
    }

    /// At a line's end, joins the line below to it.
    fn delete(&mut self) {
        let line = &self.lines[self.row];
        if line.cursor < line.text.len() || self.row + 1 == self.lines.len() {
            return self.lines[self.row].delete();
        }
        let below = self.lines.remove(self.row + 1);
        let line = &mut self.lines[self.row];
        line.text.push_str(&below.text);
        line.pastes.extend(below.pastes);
    }

    pub fn edit(&mut self, action: Action) {
        match action {
            Action::Backspace => self.backspace(),
            Action::Delete => self.delete(),
            Action::NewLine => self.break_line(),
            action => self.lines[self.row].edit(action),
        }
    }
}

/// Where each `[Image #N]` mark starts in `text`, and its number: the first of each number.
fn image_marks(text: &str) -> Vec<(usize, usize)> {
    let mut marks: Vec<(usize, usize)> = Vec::new();
    for (at, mark) in text.match_indices("[Image #") {
        let digits = text[at + mark.len()..].split(']').next();
        let n = digits.and_then(|digits| digits.parse().ok());
        let n = n.filter(|n| text[at..].starts_with(&format!("[Image #{n}]")));
        if let Some(n) = n.filter(|n| marks.iter().all(|(_, seen)| seen != n)) {
            marks.push((at, n));
        }
    }
    marks
}

/// Each cluster's bytes and columns. A tab, which `styled_graphemes` skips, is always a cluster
/// of its own (UAX #29 breaks around controls), so the parts between tabs segment as the whole.
fn clusters(text: &str) -> Vec<(usize, usize)> {
    let mut clusters = Vec::new();
    for (index, part) in text.split('\t').enumerate() {
        if index > 0 {
            clusters.push((1, TAB.len()));
        }
        let part = Span::raw(part);
        let graphemes = part.styled_graphemes(Style::new());
        clusters.extend(
            graphemes.map(|grapheme| (grapheme.symbol.len(), Span::raw(grapheme.symbol).width())),
        );
    }
    clusters
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIX: &str = "1\n2\n3\n4\n5\n6";

    #[test]
    fn a_paste_of_more_than_five_lines_is_one_badge_that_sends_its_text() {
        let mut l = Lines::new("s ");
        l.paste_message("1\r\n2\n\n4\n5\n  6\n");
        l.paste(" !");
        assert_eq!(l.text(), "s [Pasted text #1 +6 lines] !");
        assert_eq!(l.sent(), "s 1\n2\n\n4\n5\n  6 !");
        l.edit(Action::End);
        (0..2).for_each(|_| l.edit(Action::CursorLeft));
        l.edit(Action::Backspace);
        assert_eq!(
            (l.text(), l.sent()),
            ("s  !".to_string(), "s  !".to_string())
        );
        assert_eq!(l.badges().count(), 0);
    }

    #[test]
    fn a_paste_of_five_lines_or_500_characters_is_typed_in_with_its_breaks() {
        let mut l = Lines::default();
        l.paste_message("one\n\ttwo\r\n3\n4\n5\n");
        assert_eq!(l.text(), "one\n\ttwo\n3\n4\n5");
        assert_eq!((l.row(), l.current().text()), (4, "5"));
        let mut l = Lines::default();
        l.paste_message(&"x".repeat(500));
        assert_eq!(l.text(), "x".repeat(500));
        assert_eq!(l.badges().count(), 0);
    }

    #[test]
    fn a_long_line_is_a_badge_and_each_badge_takes_a_free_number() {
        let mut l = Lines::default();
        l.paste_message(&"x".repeat(501));
        l.paste_message(SIX);
        assert_eq!(
            l.text(),
            "[Pasted text #1 501 chars][Pasted text #2 +6 lines]"
        );
        assert_eq!(l.sent(), format!("{}{SIX}", "x".repeat(501)));
        l.edit(Action::CursorLeft);
        l.edit(Action::Backspace);
        l.edit(Action::End);
        let other = "a\nb\nc\nd\ne\nf";
        l.paste_message(other);
        assert_eq!(
            l.text(),
            "[Pasted text #2 +6 lines][Pasted text #1 +6 lines]"
        );
        assert_eq!(l.sent(), format!("{SIX}{other}"));
        l.clear();
        l.paste_message(SIX);
        assert_eq!(l.text(), "[Pasted text #1 +6 lines]");
    }

    #[test]
    fn the_same_text_pasted_right_after_its_badge_takes_its_place() {
        let mut l = Lines::new("a ");
        l.paste_message(SIX);
        l.paste_message(SIX);
        assert_eq!(l.text(), format!("a {SIX}"));
        assert_eq!(l.badges().count(), 0);
        assert_eq!((l.row(), l.current().text()), (5, "6"));

        let mut l = Lines::default();
        l.paste_message(SIX);
        l.paste_message("1\n2\n3\n4\n5\n7");
        assert_eq!(l.badges().count(), 2);
        let mut l = Lines::default();
        l.paste_message(SIX);
        l.paste(" ");
        l.paste_message(SIX);
        assert_eq!(
            l.text(),
            "[Pasted text #1 +6 lines] [Pasted text #2 +6 lines]"
        );
    }

    #[test]
    fn breaking_and_joining_lines_keeps_each_badge_with_its_text() {
        let mut l = Lines::new("a ");
        l.paste_message(SIX);
        l.paste(" b");
        l.edit(Action::Home);
        (0..2).for_each(|_| l.edit(Action::CursorRight));
        l.edit(Action::NewLine);
        assert_eq!(l.text(), "a \n[Pasted text #1 +6 lines] b");
        assert_eq!(l.sent(), format!("a \n{SIX} b"));
        l.edit(Action::Backspace);
        assert_eq!(l.sent(), format!("a {SIX} b"));
        l.edit(Action::NewLine);
        l.step(false);
        l.edit(Action::End);
        l.edit(Action::Delete);
        assert_eq!(l.sent(), format!("a {SIX} b"));
        assert_eq!(l.lines().len(), 1);
    }

    fn image(name: &str) -> Image {
        Image {
            name: name.to_string(),
            media_type: "image/png".to_string(),
            data: "iVBORw0KGgo=".to_string(),
        }
    }

    #[test]
    fn an_image_is_a_badge_the_text_keeps_and_backspace_takes_whole() {
        let mut l = Lines::new("see ");
        l.attach(image("a"));
        l.paste(" and ");
        l.attach(image("b"));
        assert_eq!(l.text(), "see [Image #1] and [Image #2]");
        assert_eq!(l.sent(), l.text());
        assert_eq!(l.images(), [image("a"), image("b")]);
        l.edit(Action::Backspace);
        assert_eq!(l.text(), "see [Image #1] and ");
        assert_eq!(l.images(), [image("a")]);
    }

    #[test]
    fn images_go_in_their_numbers_order_and_a_freed_number_is_taken_again() {
        let mut l = Lines::default();
        l.attach(image("a"));
        l.attach(image("b"));
        l.edit(Action::Home);
        l.edit(Action::Delete);
        l.edit(Action::End);
        l.attach(image("c"));
        assert_eq!(l.text(), "[Image #2][Image #1]");
        assert_eq!(l.images(), [image("c"), image("b")]);
    }

    #[test]
    fn a_sent_message_back_in_the_box_badges_its_marks_and_takes_its_images_by_number() {
        let mut l = Lines::default();
        let numbers = l.paste_sent("a [Image #2]\nb [Image #1] [Image #03] [Image #+4]");
        assert_eq!(
            l.text(),
            "a [Image #2]\nb [Image #1] [Image #03] [Image #+4]"
        );
        assert_eq!(l.badges().collect::<Vec<_>>(), ["[Image #2]", "[Image #1]"]);
        assert_eq!(l.missing_image(), Some(1));
        l.fill(&numbers, vec![image("one")]);
        assert_eq!(
            (l.images(), l.missing_image()),
            (vec![image("one")], Some(2))
        );
        l.fill(&numbers, vec![image("one"), image("two")]);
        assert_eq!(
            (l.images(), l.missing_image()),
            (vec![image("one"), image("two")], None)
        );

        let mut l = Lines::new("x ");
        l.attach(image("held"));
        let numbers = l.paste_sent(" [Image #1]");
        assert_eq!(l.text(), "x [Image #1] [Image #2]");
        l.fill(&numbers, vec![image("back")]);
        assert_eq!(l.images(), [image("held"), image("back")]);
    }

    #[test]
    fn an_inline_paste_turns_line_breaks_into_spaces() {
        let mut i = LineInput::default();
        i.paste_inline("a\r\nb\tc\n");
        assert_eq!(i.text(), "a b c");
    }

    #[test]
    fn line_input_counts_characters_and_display_columns() {
        let mut i = LineInput::default();
        for c in "héllo日本".chars() {
            i.insert(c);
        }
        i.backspace();
        assert_eq!(i.text(), "héllo日");
        assert_eq!(i.view(40), ("héllo日", 7));
        i.home();
        i.right();
        i.delete();
        assert_eq!(i.text(), "hllo日");
    }

    #[test]
    fn long_input_keeps_the_cursor_in_the_box() {
        let mut i = LineInput::default();
        for _ in 0..200 {
            i.insert('x');
        }
        let (slice, column) = i.view(20);
        assert_eq!(column, 19);
        assert_eq!(slice, "x".repeat(19));

        i.home();
        let (slice, column) = i.view(20);
        assert_eq!(column, 0);
        assert_eq!(slice, "x".repeat(20));
    }

    #[test]
    fn wide_characters_stay_inside_the_width() {
        let mut i = LineInput::default();
        for _ in 0..30 {
            i.insert('日');
        }
        let (slice, column) = i.view(21);
        assert_eq!(column, 20);
        assert_eq!(slice, "日".repeat(10));

        i.home();
        let (slice, column) = i.view(21);
        assert_eq!(column, 0);
        assert_eq!(slice, "日".repeat(10));

        assert_eq!(i.view(0), ("", 0));
        assert_eq!(i.view(1).1, 0);
    }

    #[test]
    fn the_cursor_moves_by_whole_characters() {
        let mut i = LineInput::default();
        i.set("日本");
        assert_eq!(i.view(40).1, 4);
        i.left();
        assert_eq!(i.view(40).1, 2);
        i.backspace();
        assert_eq!(i.text(), "本");
        i.backspace();
        i.left();
        assert_eq!(i.text(), "本");
        i.end();
        i.right();
        i.delete();
        assert_eq!(i.view(40), ("本", 2));
        i.clear();
        assert!(i.is_empty());
    }

    #[test]
    fn inserts_at_the_cursor() {
        let mut i = LineInput::default();
        i.set("ac");
        i.left();
        i.insert('b');
        assert_eq!(i.text(), "abc");
        assert_eq!(i.view(40).1, 2);
    }

    #[test]
    fn a_variation_selector_counts_with_its_character() {
        let mut i = LineInput::default();
        for c in "a✔\u{fe0f}".chars() {
            i.insert(c);
        }
        assert_eq!(i.view(40), ("a✔\u{fe0f}", 3));
        assert_eq!(i.view(3), ("✔\u{fe0f}", 2));
        i.backspace();
        assert_eq!(i.text(), "a");
    }

    #[test]
    fn the_cursor_moves_over_a_joined_emoji_as_one() {
        let mut i = LineInput::default();
        i.set("👩\u{200d}💻x");
        i.left();
        assert_eq!(i.view(40).1, 2);
        i.left();
        assert_eq!(i.view(40).1, 0);
        i.delete();
        assert_eq!(i.text(), "x");
        i.home();
        i.right();
        assert_eq!(i.view(40).1, 1);
    }

    #[test]
    fn delete_word_takes_the_word_before_the_cursor() {
        let mut i = LineInput::default();
        i.set("one two  ");
        i.delete_word();
        assert_eq!(i.text(), "one ");
        i.delete_word();
        assert!(i.is_empty());
        i.delete_word();
        assert!(i.is_empty());

        i.set("one two");
        i.left();
        i.left();
        i.delete_word();
        assert_eq!(i.text(), "one wo");
        assert_eq!(i.view(40).1, 4);
    }

    #[test]
    fn delete_word_keeps_clusters_whole() {
        let mut i = LineInput::default();
        i.set("日本 👩\u{200d}💻x");
        i.delete_word();
        assert_eq!(i.text(), "日本 ");
        assert_eq!(i.view(40).1, 5);
        i.delete_word();
        assert!(i.is_empty());

        i.set("a \u{301}b");
        i.delete_word();
        assert!(i.is_empty());
    }

    #[test]
    fn delete_to_start_keeps_what_follows_the_cursor() {
        let mut i = LineInput::default();
        i.set("one two");
        (0..3).for_each(|_| i.left());
        i.delete_to_start();
        assert_eq!(i.text(), "two");
        assert_eq!(i.view(40).1, 0);
        i.end();
        i.delete_to_start();
        assert!(i.is_empty());
        i.delete_to_start();
        assert!(i.is_empty());
    }

    #[test]
    fn delete_to_start_keeps_clusters_whole() {
        let mut i = LineInput::default();
        i.set("日本 he\u{301}llo 👩\u{200d}💻x");
        i.left();
        i.delete_to_start();
        assert_eq!(i.view(40), ("x", 0));
    }

    /// Columns where each move stops, from the end going back, then from the start going on.
    fn word_stops(text: &str) -> (Vec<u16>, Vec<u16>) {
        let mut i = LineInput::default();
        i.set(text);
        let back = (0..6)
            .map(|_| {
                i.word_left();
                i.view(80).1
            })
            .collect();
        let on = (0..6)
            .map(|_| {
                i.word_right();
                i.view(80).1
            })
            .collect();
        (back, on)
    }

    #[test]
    fn word_moves_cross_punctuation_and_spaces_as_readline_does() {
        assert_eq!(
            word_stops("git  commit --amend, now"),
            (vec![21, 14, 5, 0, 0, 0], vec![3, 11, 19, 24, 24, 24])
        );
        assert_eq!(word_stops(""), (vec![0; 6], vec![0; 6]));
        assert_eq!(word_stops(" ,. "), (vec![0; 6], vec![4; 6]));
    }

    #[test]
    fn word_moves_keep_clusters_whole() {
        assert_eq!(
            word_stops("he\u{301}llo, wo\u{308}rld"),
            (vec![7, 0, 0, 0, 0, 0], vec![5, 12, 12, 12, 12, 12])
        );
        assert_eq!(
            word_stops("日本👩\u{200d}💻x"),
            (vec![6, 0, 0, 0, 0, 0], vec![4, 7, 7, 7, 7, 7])
        );
    }

    #[test]
    fn lines_move_at_the_same_character_and_show_six_around_the_cursor() {
        let mut l = Lines::new("日本語\nab\n\n3\n4\n5\n6\n7");
        l.lines[0].left();
        assert!(l.step(true));
        assert_eq!(l.current().view(40), ("ab", 2));
        assert!(l.step(false));
        assert_eq!(l.current().view(40), ("日本語", 4));
        assert!(!l.step(false));
        assert_eq!(l.shown(), 0..6);
        while l.step(true) {}
        assert_eq!((l.row(), l.shown()), (7, 2..8));
        assert_eq!(l.text(), "日本語\nab\n\n3\n4\n5\n6\n7");
    }

    #[test]
    fn a_tab_is_kept_and_its_cursor_steps_over_its_four_columns() {
        let mut l = Lines::new("\tx\ny");
        assert_eq!(l.text(), "\tx\ny");
        assert_eq!(l.current().view(40), ("\tx", 5));
        l.edit(Action::CursorLeft);
        assert_eq!(l.current().view(40).1, 4);
        l.edit(Action::CursorLeft);
        assert_eq!(l.current().view(40).1, 0);
        l.paste("a\tb");
        assert_eq!(l.text(), "a\tb\tx\ny");
        assert_eq!(l.current().view(40), ("a\tb\tx", 6));
    }

    #[test]
    fn delete_at_a_lines_end_joins_the_line_below() {
        let mut l = Lines::new("ab\ncd");
        l.edit(Action::Delete);
        assert_eq!(l.text(), "abcd");
        assert_eq!(l.current().view(40), ("abcd", 2));
        l.edit(Action::End);
        l.edit(Action::Delete);
        assert_eq!(l.text(), "abcd");
    }

    #[test]
    fn control_characters_are_not_text() {
        let mut i = LineInput::default();
        i.insert('\u{85}');
        i.set("a\u{85}b");
        assert_eq!(i.text(), "ab");
        i.left();
        i.left();
        i.backspace();
        assert_eq!(i.text(), "ab");
    }
}
