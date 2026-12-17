use std::ops::Range;

use ratatui::text::Span;

use super::{clusters, LineInput, Lines, TAB};

/// One row of a box as drawn: bytes `range` of line `line`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub line: usize,
    pub range: Range<usize>,
}

/// A box's lines cut into rows of a width, and the cursor's row and column among them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wrapped {
    pub rows: Vec<Row>,
    pub cursor: (usize, u16),
}

/// Columns `text` takes, a tab as `TAB`.
pub fn columns(text: &str) -> usize {
    Span::raw(text.replace('\t', TAB)).width()
}

impl Lines {
    /// Every line cut into rows `width` columns wide, after a space where a word would cross
    /// the edge. A line that fills its last row gets an empty one, so the cursor at its end has
    /// a column of its own.
    pub fn wrap(&self, width: u16) -> Wrapped {
        let width = usize::from(width).max(1);
        let mut rows = Vec::new();
        let mut cursor = (0, 0);
        for (index, line) in self.lines.iter().enumerate() {
            let first = rows.len();
            rows.extend(
                cut(line, width)
                    .into_iter()
                    .map(|range| Row { line: index, range }),
            );
            if index == self.row {
                let at = rows[first..]
                    .iter()
                    .rposition(|row| row.range.start <= line.cursor)
                    .map_or(first, |at| first + at);
                let column = columns(&line.text[rows[at].range.start..line.cursor]);
                cursor = (at, column as u16);
            }
        }
        Wrapped { rows, cursor }
    }

    /// The rows shown in `most`: from the top while all fit, then moved only as far as keeps
    /// the cursor's row in view.
    pub fn window(&self, wrapped: &Wrapped, most: usize) -> Range<usize> {
        let (total, most, row) = (wrapped.rows.len(), most.max(1), wrapped.cursor.0);
        let top = (self.top.get())
            .min(total.saturating_sub(most))
            .clamp(row.saturating_sub(most - 1), row);
        self.top.set(top);
        top..(top + most).min(total)
    }

    /// To the row below, or above, at the cursor's column or the nearest before it: false past
    /// the last or first.
    pub fn step_row(&mut self, down: bool, width: u16) -> bool {
        let wrapped = self.wrap(width);
        let (row, column) = wrapped.cursor;
        let to = match down {
            true => row + 1,
            false if row > 0 => row - 1,
            false => return false,
        };
        let Some(target) = wrapped.rows.get(to) else {
            return false;
        };
        let ends_line = wrapped
            .rows
            .get(to + 1)
            .is_none_or(|next| next.line != target.line);
        let line = &mut self.lines[target.line];
        line.cursor = target.range.start;
        let mut used = 0;
        while let Some(next) = line.after() {
            let (end, width) = (line.cursor + next.len(), columns(next));
            let past = end > target.range.end || end == target.range.end && !ends_line;
            if past || used + width > usize::from(column) {
                break;
            }
            used += width;
            line.cursor = end;
        }
        self.row = target.line;
        true
    }
}

/// `line`'s rows as byte ranges. A badge is never cut: one wider than a row overflows it, and the
/// drawing clips it there.
fn cut(line: &LineInput, width: usize) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    let (mut start, mut at, mut used) = (0, 0, 0);
    let mut space: Option<(usize, usize)> = None;
    for (len, cells) in units(line) {
        while used + cells > width && at > start {
            let (end, kept) = space.take().unwrap_or((at, used));
            rows.push(start..end);
            start = end;
            used -= kept;
        }
        at += len;
        used += cells;
        if line.text[at - len..at].chars().all(char::is_whitespace) {
            space = Some((at, used));
        }
    }
    rows.push(start..at);
    if used >= width {
        rows.push(at..at);
    }
    rows
}

/// What the cursor moves over, with the columns each takes: a badge whole, even one wider than
/// a row, which then takes a row of its own, else a cluster, as `LineInput::after` steps.
fn units(line: &LineInput) -> Vec<(usize, usize)> {
    let text = line.text.as_str();
    let mut units = Vec::new();
    let mut at = 0;
    // The clusters from `at`, read again after a badge, whose end can fall inside one.
    let mut rest = clusters(text).into_iter();
    while at < text.len() {
        if let Some(badge) = line.badges().find(|badge| text[at..].starts_with(badge)) {
            units.push((badge.len(), columns(badge)));
            at += badge.len();
            rest = clusters(&text[at..]).into_iter();
            continue;
        }
        let Some((len, cells)) = rest.next() else {
            break;
        };
        units.push((len, cells));
        at += len;
    }
    units
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Action;

    fn shown(lines: &Lines, width: u16) -> Vec<String> {
        let wrapped = lines.wrap(width);
        let rows = wrapped.rows.iter();
        rows.map(|row| lines.lines[row.line].text[row.range.clone()].to_string())
            .collect()
    }

    #[test]
    fn a_long_line_wraps_after_the_last_space_that_fits() {
        let lines = Lines::new("the quick brown fox jumps");
        assert_eq!(shown(&lines, 10), ["the quick ", "brown fox ", "jumps"]);
        assert_eq!(lines.wrap(10).cursor, (2, 5));
    }

    #[test]
    fn a_word_longer_than_a_row_is_cut_where_it_meets_the_edge() {
        assert_eq!(
            shown(&Lines::new("abcdefghij kl"), 4),
            ["abcd", "efgh", "ij ", "kl"]
        );
        assert_eq!(shown(&Lines::new("日本語日本"), 5), ["日本", "語日", "本"]);
    }

    #[test]
    fn a_new_line_after_a_long_one_keeps_the_long_ones_start_on_the_first_row() {
        let mut lines = Lines::default();
        lines.paste("one two three four five");
        lines.edit(Action::NewLine);
        lines.paste("six");
        assert_eq!(
            shown(&lines, 10),
            ["one two ", "three ", "four five", "six"]
        );
        assert_eq!(lines.wrap(10).cursor, (3, 3));
    }

    #[test]
    fn the_cursor_at_the_end_of_a_full_row_takes_a_row_of_its_own() {
        let mut lines = Lines::default();
        lines.paste("abcd");
        assert_eq!(shown(&lines, 4), ["abcd", ""]);
        assert_eq!(lines.wrap(4).cursor, (1, 0));
        lines.edit(Action::CursorLeft);
        assert_eq!(lines.wrap(4).cursor, (0, 3));
    }

    #[test]
    fn the_cursor_where_a_row_wraps_sits_at_the_next_rows_start() {
        let mut lines = Lines::default();
        lines.paste("ab cd");
        (0..2).for_each(|_| lines.edit(Action::CursorLeft));
        assert_eq!(shown(&lines, 3), ["ab ", "cd"]);
        assert_eq!(lines.wrap(3).cursor, (1, 0));
    }

    #[test]
    fn a_badge_moves_to_the_next_row_whole() {
        let mut lines = Lines::default();
        lines.paste("ab ");
        lines.paste_message(&"x\n".repeat(9));
        assert_eq!(shown(&lines, 26), ["ab ", "[Pasted text #1 +9 lines]"]);
        assert_eq!(lines.wrap(26).cursor, (1, 25));
    }

    #[test]
    fn a_badge_wider_than_a_row_stays_whole_and_up_never_lands_inside_it() {
        let mut lines = Lines::default();
        lines.paste("ab ");
        lines.paste_message(&"x\n".repeat(9));
        let badge = "[Pasted text #1 +9 lines]";
        assert_eq!(shown(&lines, 10), ["ab ", badge, ""]);
        assert_eq!(lines.wrap(10).cursor, (2, 0));
        assert!(lines.step_row(false, 10));
        assert_eq!(lines.wrap(10).cursor, (1, 0), "at the badge's start");
        lines.edit(Action::Backspace);
        assert_eq!(lines.text(), format!("ab{badge}"));
        assert_eq!(lines.sent(), format!("ab{}", "x\n".repeat(9).trim_end()));
        // At one column, as a screen too small to draw clamps the width.
        assert_eq!(shown(&lines, 1), ["a", "b", badge, ""]);
    }

    #[test]
    fn a_combining_mark_after_a_badge_is_its_own_unit() {
        let mut lines = Lines::default();
        lines.paste_message(&"x\n".repeat(9));
        lines.paste("\u{301}y");
        let rows = shown(&lines, 40);
        assert_eq!(rows.concat(), lines.text(), "every byte is on a row");
        assert_eq!(lines.wrap(40).cursor.0, 0);
    }

    #[test]
    fn the_window_stays_at_the_top_until_the_rows_overflow_then_follows_the_cursor() {
        let mut lines = Lines::new("1\n2\n3");
        let window = |lines: &Lines| lines.window(&lines.wrap(10), 3);
        assert_eq!(window(&lines), 0..3);
        lines.edit(Action::End);
        while lines.step(true) {}
        lines.paste("\n4\n5");
        assert_eq!(window(&lines), 2..5);
        assert!(lines.step_row(false, 10));
        assert_eq!(window(&lines), 2..5);
        (0..3).for_each(|_| assert!(lines.step_row(false, 10)));
        assert_eq!(window(&lines), 0..3);
    }

    #[test]
    fn up_and_down_move_through_wrapped_rows_at_the_same_column() {
        let mut lines = Lines::default();
        lines.paste("abcd efgh ij\nk");
        lines.edit(Action::CursorLeft);
        assert!(lines.step_row(false, 5));
        assert_eq!((lines.row(), lines.wrap(5).cursor), (0, (2, 0)));
        lines.edit(Action::CursorRight);
        assert!(lines.step_row(false, 5));
        assert_eq!(lines.wrap(5).cursor, (1, 1));
        assert!(lines.step_row(false, 5));
        assert!(!lines.step_row(false, 5));
        (0..3).for_each(|_| lines.edit(Action::CursorRight));
        assert!(lines.step_row(true, 5));
        assert_eq!(lines.wrap(5).cursor, (1, 4));
        lines.edit(Action::End);
        assert!(lines.step_row(true, 5));
        assert_eq!((lines.row(), lines.wrap(5).cursor), (1, (3, 1)));
        assert!(!lines.step_row(true, 5));
    }
}
