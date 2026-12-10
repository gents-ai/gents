use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;

use crate::app::transcript::{clip, wrap};

/// The columns a continuation line needs under its field before it falls back to the row's text.
const ROOM: usize = 12;

/// One screen line of a list, drawn for `rows[row]`.
pub(crate) struct Line {
    pub row: usize,
    pub text: String,
}

/// Each row as the lines it takes `width` cells wide. A row too wide breaks where `wrap` breaks
/// it, and the rest continues under the field that break falls in: fields start at the row's text
/// and after each run of two or more spaces. Under `ROOM` columns there, it continues under the
/// row's text.
pub(crate) fn lines<S>(rows: &[S], width: u16) -> Vec<Line>
where
    S: AsRef<str>,
{
    let width = usize::from(width);
    let mut lines = Vec::new();
    for (row, text) in rows.iter().enumerate() {
        let text = drawn(text.as_ref());
        if Span::raw(text.as_str()).width() <= width {
            lines.push(Line { row, text });
            continue;
        }
        let first = wrap(&text, width).remove(0);
        let rest = text[first.len()..].trim_start_matches(' ');
        lines.push(Line { row, text: first });
        if rest.is_empty() {
            continue;
        }
        let hang = hang(&text, text.len() - rest.len(), width);
        for line in wrap(rest, width.saturating_sub(hang)) {
            let text = format!("{:hang$}{line}", "");
            lines.push(Line { row, text });
        }
    }
    lines
}

/// Each row as one line `width` cells wide, cut with a trailing `…` where it is too wide.
pub(crate) fn clipped<S>(rows: &[S], width: u16) -> Vec<Line>
where
    S: AsRef<str>,
{
    let cut = |(row, text): (usize, &S)| Line {
        row,
        text: clip(&drawn(text.as_ref()), usize::from(width)),
    };
    rows.iter().enumerate().map(cut).collect()
}

/// `row` as the buffer draws it. The buffer drops control characters, each its own grapheme, so
/// `wrap`'s lines are runs of this text and not of `row`.
fn drawn(row: &str) -> String {
    row.chars().filter(|c| !c.is_control()).collect()
}

/// The column the rest of `row`, from byte `at`, continues under.
fn hang(row: &str, at: usize, width: usize) -> usize {
    let (mut byte, mut column, mut spaces) = (0, 0, 0);
    let mut fields = Vec::new();
    for grapheme in Span::raw(row).styled_graphemes(Style::new()) {
        if byte > at {
            break;
        }
        let space = grapheme.symbol == " ";
        if !space && (fields.is_empty() || spaces >= 2) {
            fields.push(column);
        }
        spaces = if space { spaces + 1 } else { 0 };
        byte += grapheme.symbol.len();
        column += Span::raw(grapheme.symbol).width();
    }
    let (text, field) = (fields.first(), fields.last());
    let field = field.copied().unwrap_or_default();
    match text {
        Some(&text) if width.saturating_sub(field) < ROOM => text,
        _ => field,
    }
}

/// The index of the first line a list `height` tall shows: the latest that keeps the selected
/// row's last line in view, never past its first; the top with nothing selected.
pub(crate) fn top(lines: &[Line], height: u16, selected: Option<usize>) -> usize {
    let picked = |line: &Line| Some(line.row) == selected;
    let (first, last) = (
        lines.iter().position(picked),
        lines.iter().rposition(picked),
    );
    match (first, last) {
        (Some(first), Some(last)) => (last + 1).saturating_sub(usize::from(height)).min(first),
        _ => 0,
    }
}

/// The lines a list `height` tall shows, from its `top`.
pub(crate) fn shown(lines: &[Line], height: u16, selected: Option<usize>) -> &[Line] {
    let top = top(lines, height, selected);
    &lines[top..lines.len().min(top + usize::from(height))]
}

/// Where each of `lines` takes up its row: the row's character it starts at, and the cells of
/// indent before that on the line. A row's first line starts the row; each next line resumes
/// after the spaces its break dropped.
pub(crate) fn starts<S>(rows: &[S], lines: &[Line]) -> Vec<(usize, usize)>
where
    S: AsRef<str>,
{
    let mut starts = Vec::with_capacity(lines.len());
    let mut byte = 0;
    for (at, line) in lines.iter().enumerate() {
        let row = drawn(rows[line.row].as_ref());
        let first = at == 0 || lines[at - 1].row != line.row;
        let indent = match first {
            true => 0,
            false => line.text.len() - line.text.trim_start_matches(' ').len(),
        };
        let text = &line.text[indent..];
        let from = if first { 0 } else { byte };
        let start = from + row[from..].find(text).unwrap_or_default();
        byte = start + text.len();
        starts.push((row[..start].chars().count(), indent));
    }
    starts
}

/// The row that a list of `rows` drawn in `area` shows on screen row `y`.
pub(crate) fn row_at<S>(rows: &[S], area: Rect, selected: Option<usize>, y: u16) -> Option<usize>
where
    S: AsRef<str>,
{
    let lines = lines(rows, area.width);
    let at = usize::from(y.checked_sub(area.y)?);
    let line = shown(&lines, area.height, selected).get(at)?;
    Some(line.row)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(row: &str, width: u16) -> Vec<String> {
        lines(&[row], width)
            .into_iter()
            .map(|line| line.text)
            .collect()
    }

    #[test]
    fn a_long_row_continues_under_its_last_field() {
        let row = " /goal      set a goal the agent works toward until it's met";
        assert_eq!(
            texts(row, 37),
            [
                " /goal      set a goal the agent",
                "            works toward until it's",
                "            met",
            ]
        );
    }

    #[test]
    fn a_single_field_row_continues_under_its_text() {
        let row = " fix the login redirect on mobile safari and chrome";
        assert_eq!(
            texts(row, 20),
            [
                " fix the login",
                " redirect on mobile",
                " safari and chrome"
            ]
        );
    }

    #[test]
    fn the_picker_continues_under_its_provider() {
        let row = " Engineer     default       ChatGPT subscription";
        let under = format!("{:28}subscription", "");
        assert_eq!(
            texts(row, 40),
            [" Engineer     default       ChatGPT", under.as_str()]
        );
    }

    #[test]
    fn too_little_room_under_a_field_falls_back_to_the_text_start() {
        let row = format!(" {:<38}{}", "Open sessions", "ctrl+s");
        assert_eq!(texts(&row, 40), [" Open sessions", " ctrl+s"]);
    }

    #[test]
    fn wide_characters_wrap_by_cells() {
        let row = " 修正 ログイン リダイレクト の 問題 を 直す";
        assert_eq!(
            texts(row, 20),
            [" 修正 ログイン", " リダイレクト の", " 問題 を 直す"]
        );
    }

    #[test]
    fn a_control_character_in_a_row_neither_repeats_nor_panics() {
        for (row, width) in [
            (
                " ! Ship the build?\nIt’s ready — approve it today please",
                30,
            ),
            (" ! a\tb then more words that wrap", 20),
        ] {
            let lines = texts(row, width).join(" ");
            let words: Vec<&str> = lines.split_whitespace().collect();
            let drawn = drawn(row);
            let expected: Vec<&str> = drawn.split_whitespace().collect();
            assert_eq!(words, expected, "{row:?} at {width}");
        }
    }

    #[test]
    fn starts_index_the_row_as_drawn_past_a_control_character() {
        let rows = [" ! Ship it\n— the café build is ready to approve today"];
        let lines = lines(&rows, 20);
        assert!(lines.len() > 1, "the row wraps");
        let drawn = drawn(rows[0]);
        for (line, (start, indent)) in lines.iter().zip(starts(&rows, &lines)) {
            let from: String = drawn.chars().skip(start).collect();
            assert!(from.starts_with(&line.text[indent..]), "{:?}", line.text);
        }
    }

    fn pairs() -> Vec<Line> {
        lines(&[" aaa bbb", " ccc ddd", " eee fff", " ggg hhh"], 4)
    }

    #[test]
    fn shown_keeps_the_whole_selected_row_in_view() {
        let lines = pairs();
        assert_eq!(lines.len(), 8);
        let shown = shown(&lines, 5, Some(3));
        let rows: Vec<usize> = shown.iter().map(|line| line.row).collect();
        assert_eq!(rows, [1, 2, 2, 3, 3]);
        assert_eq!(shown[0].text, lines[3].text);
    }

    #[test]
    fn a_row_taller_than_the_list_shows_its_start() {
        let lines = lines(&[" one", " aaa bbb ccc ddd", " two"], 4);
        let tall: Vec<&str> = lines
            .iter()
            .filter(|line| line.row == 1)
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(tall, [" aaa", " bbb", " ccc", " ddd"]);
        let shown: Vec<&str> = shown(&lines, 2, Some(1))
            .iter()
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(shown, [" aaa", " bbb"]);
    }

    #[test]
    fn a_click_on_a_continuation_line_picks_its_row() {
        let rows = [" one", " aaa bbb", " two"];
        let area = Rect::new(3, 10, 4, 6);
        assert_eq!(row_at(&rows, area, None, 10), Some(0));
        assert_eq!(row_at(&rows, area, None, 12), Some(1));
        assert_eq!(row_at(&rows, area, None, 13), Some(2));
        assert_eq!(row_at(&rows, area, None, 14), None);
    }
}
