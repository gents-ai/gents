//! The web URLs in the conversation's text, marked so they draw in the link colour. The shell
//! only colours them: the terminal finds and opens them from the characters it is given.

use std::ops::Range;

use ratatui::text::Span;

use super::markdown::Look;
use crate::sample::Tone;

#[cfg(test)]
mod tests;

/// The punctuation that ends a sentence or a clipped row, which a URL does not end with.
const AFTER_URL: [char; 13] = [
    '.', ',', ':', ';', '!', '?', '\'', '*', '_', '~', '…', '’', '”',
];

/// The http and https URLs of `text`, by byte range, each marked as a link. A `://` inside the URL
/// before it is part of that URL, so the text is read once.
pub(super) fn marks(text: &str) -> impl Iterator<Item = (Range<usize>, Look)> + '_ {
    let mut read = 0;
    let urls = text.match_indices("://").filter_map(move |(colon, mark)| {
        if colon < read {
            return None;
        }
        let before = &text.as_bytes()[..colon];
        let scheme = [&b"https"[..], b"http"].into_iter().find(|scheme| {
            let at = before.len().checked_sub(scheme.len());
            at.is_some_and(|at| before[at..].eq_ignore_ascii_case(scheme))
        })?;
        let start = colon - scheme.len();
        if before[..start]
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
        {
            return None;
        }
        let host = colon + mark.len();
        read = host + url_len(&text[host..]);
        let rest = text[host..read].trim_end_matches(AFTER_URL);
        (!rest.is_empty()).then(|| start..host + rest.len())
    });
    urls.map(|url| (url, Look::toned(Tone::Link)))
}

/// `marks` of `row`, a row that draws as it is, as its display columns.
pub(super) fn column_marks(row: &str) -> impl Iterator<Item = (Range<usize>, Look)> + '_ {
    marks(row).map(|(url, look)| {
        let start = Span::raw(&row[..url.start]).width();
        (start..start + Span::raw(&row[url]).width(), look)
    })
}

/// The bytes a URL takes of `rest`, what follows its `://`: up to a character that is never part
/// of one, or a closing bracket it did not open.
fn url_len(rest: &str) -> usize {
    let (mut round, mut square, mut curly) = (0_isize, 0_isize, 0_isize);
    let end = rest.find(|at| {
        let (open, by) = match at {
            '(' => (&mut round, 1),
            ')' => (&mut round, -1),
            '[' => (&mut square, 1),
            ']' => (&mut square, -1),
            '{' => (&mut curly, 1),
            '}' => (&mut curly, -1),
            _ => return ends_url(at),
        };
        *open += by;
        *open < 0
    });
    end.unwrap_or(rest.len())
}

/// A space, a control, a quoting character, or CJK or full-width punctuation, which the text after
/// a URL follows without a space. Full-width letters and digits stay part of it.
fn ends_url(at: char) -> bool {
    at.is_whitespace()
        || at.is_control()
        || matches!(
            at,
            '<' | '>'
                | '"'
                | '`'
                | '\u{3001}'..='\u{3003}'
                | '\u{3008}'..='\u{301F}'
                | '\u{FF01}'..='\u{FF0F}'
                | '\u{FF1A}'..='\u{FF20}'
                | '\u{FF3B}'..='\u{FF40}'
                | '\u{FF5B}'..='\u{FF65}'
        )
}
