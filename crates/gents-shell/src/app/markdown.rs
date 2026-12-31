use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag};
use ratatui::style::Modifier;

use super::input::expand_tabs;
use crate::sample::Tone;

/// Leads each item of a list without numbers, in place of its `-`, `*` or `+`.
const BULLET: &str = "·";

/// How a span of a row draws: its modifiers, inline code's tint, and a tone over the row's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Look {
    pub modifier: Modifier,
    pub code: bool,
    pub tone: Option<Tone>,
}

impl Look {
    const CODE: Look = Look {
        modifier: Modifier::empty(),
        code: true,
        tone: None,
    };

    pub(crate) fn styled(modifier: Modifier) -> Look {
        Look {
            modifier,
            code: false,
            tone: None,
        }
    }

    pub(crate) fn toned(tone: Tone) -> Look {
        Look {
            tone: Some(tone),
            ..Look::default()
        }
    }

    fn with(self, other: Look) -> Look {
        Look {
            modifier: self.modifier | other.modifier,
            code: self.code || other.code,
            tone: other.tone.or(self.tone),
        }
    }
}

/// Ranges of a text and how each draws.
pub(crate) type Marks = Vec<(Range<usize>, Look)>;

/// A code block in a reply's shown text: its byte range and the language its fence names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CodeBlock {
    pub range: Range<usize>,
    pub lang: String,
}

/// A table in a reply's shown text: its byte range, and each row's cells as byte ranges, the head
/// first, each cell with the spaces around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Table {
    pub range: Range<usize>,
    pub rows: Vec<Vec<Range<usize>>>,
}

/// A reply as the shell shows it: `source` without the markdown delimiters it recognizes, each
/// bullet as `BULLET`, the byte ranges of that text they styled, its tables and its code blocks.
/// Tabs expand before the parser assigns byte ranges. Other control characters except newlines are cut.
pub(crate) fn render(source: &str) -> (String, Marks, Vec<Table>, Vec<CodeBlock>) {
    let expanded = expand_tabs(source);
    let source = expanded.as_ref();
    let mut cuts = Vec::new();
    let mut bullets = Vec::new();
    let mut marks = Vec::new();
    let mut tables = Vec::new();
    let mut blocks = Vec::new();
    let mut open: Vec<Look> = Vec::new();
    let options = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES;
    let events = Parser::new_ext(source, options).into_offset_iter();
    for (event, range) in events {
        let look = open
            .iter()
            .fold(Look::default(), |all, look| all.with(*look));
        match event {
            Event::Start(tag) => {
                table(&tag, &range, &mut tables);
                match &tag {
                    Tag::Item if matches!(source.as_bytes()[range.start], b'-' | b'*' | b'+') => {
                        bullets.push(range.start);
                    }
                    Tag::CodeBlock(kind) => blocks.push(CodeBlock {
                        range: range.clone(),
                        lang: match kind {
                            CodeBlockKind::Fenced(info) => info.split_whitespace().next(),
                            CodeBlockKind::Indented => None,
                        }
                        .unwrap_or_default()
                        .to_string(),
                    }),
                    _ => {}
                }
                open.push(opened(source, &tag, &range, &mut cuts));
            }
            Event::End(_) => {
                open.pop();
            }
            Event::Text(_) if look != Look::default() => marks.push((range, look)),
            Event::Code(_) => {
                let ticks = run(source, range.start, b'`');
                ends(&range, ticks, &mut cuts);
                marks.push((
                    range.start + ticks..range.end - ticks,
                    look.with(Look::CODE),
                ));
            }
            _ => {}
        }
    }
    let controls = source
        .char_indices()
        .filter(|&(_, character)| character != '\n' && character.is_control());
    cuts.extend(controls.map(|(at, control)| at..at + control.len_utf8()));
    cuts.sort_by_key(|cut| cut.start);
    cuts.dedup_by(|next, kept| {
        if next.start > kept.end {
            return false;
        }
        kept.end = kept.end.max(next.end);
        true
    });
    let cut = |at: usize| {
        let before = cuts
            .iter()
            .map(|cut| cut.end.min(at).saturating_sub(cut.start));
        at - before.sum::<usize>()
    };
    let grown = BULLET.len() - 1;
    let shift = |at: usize| cut(at) + bullets.iter().filter(|&&bullet| bullet < at).count() * grown;
    let moved = |range: &Range<usize>| shift(range.start)..shift(range.end);
    let marks = marks
        .into_iter()
        .map(|(range, look)| (moved(&range), look))
        .collect();
    let tables = tables
        .into_iter()
        .map(|table| Table {
            range: moved(&table.range),
            rows: table
                .rows
                .iter()
                .map(|row| row.iter().map(moved).collect())
                .collect(),
        })
        .collect();
    let blocks = blocks
        .into_iter()
        .map(|block| CodeBlock {
            range: moved(&block.range),
            ..block
        })
        .collect();
    let mut text = String::with_capacity(source.len());
    let mut at = 0;
    for cut in &cuts {
        text.push_str(&source[at..cut.start]);
        at = cut.end;
    }
    text.push_str(&source[at..]);
    for &bullet in bullets.iter().rev() {
        let at = cut(bullet);
        text.replace_range(at..at + 1, BULLET);
    }
    (text, marks, tables, blocks)
}

/// Notes where a table, each of its rows and each of their cells start.
fn table(tag: &Tag, range: &Range<usize>, tables: &mut Vec<Table>) {
    match tag {
        Tag::Table(_) => tables.push(Table {
            range: range.clone(),
            rows: Vec::new(),
        }),
        Tag::TableHead | Tag::TableRow => {
            if let Some(table) = tables.last_mut() {
                table.rows.push(Vec::new());
            }
        }
        Tag::TableCell => {
            if let Some(row) = tables.last_mut().and_then(|table| table.rows.last_mut()) {
                row.push(range.clone());
            }
        }
        _ => {}
    }
}

/// The look `tag` gives what it wraps, after cutting its delimiters.
fn opened(source: &str, tag: &Tag, range: &Range<usize>, cuts: &mut Vec<Range<usize>>) -> Look {
    match tag {
        Tag::Strong => {
            ends(range, 2, cuts);
            Look::styled(Modifier::BOLD)
        }
        Tag::Emphasis => {
            ends(range, 1, cuts);
            Look::styled(Modifier::ITALIC)
        }
        Tag::Strikethrough => {
            ends(range, run(source, range.start, b'~'), cuts);
            Look::styled(Modifier::CROSSED_OUT)
        }
        Tag::Heading { .. } => {
            let hashes = run(source, range.start, b'#');
            if hashes > 0 {
                let after = &source[range.start + hashes..range.end];
                let spaces = after.len() - after.trim_start_matches([' ', '\t']).len();
                cuts.push(range.start..range.start + hashes + spaces);
                closing_hashes(source, range.start + hashes, range, cuts);
            }
            Look::toned(Tone::Heading)
        }
        Tag::CodeBlock(CodeBlockKind::Fenced(_)) => {
            fences(source, range, cuts);
            Look::default()
        }
        _ => Look::default(),
    }
}

/// Cuts an ATX heading's closing hashes, which follow a space, and the spaces before them.
fn closing_hashes(source: &str, opened: usize, range: &Range<usize>, cuts: &mut Vec<Range<usize>>) {
    let end = range.start + source[range.clone()].trim_end().len();
    let text = source[opened..end].trim_end_matches('#');
    if text.len() < end - opened && text.ends_with([' ', '\t']) {
        cuts.push(opened + text.trim_end_matches([' ', '\t']).len()..end);
    }
}

fn run(source: &str, from: usize, byte: u8) -> usize {
    source.as_bytes()[from..]
        .iter()
        .take_while(|&&at| at == byte)
        .count()
}

fn ends(range: &Range<usize>, width: usize, cuts: &mut Vec<Range<usize>>) {
    cuts.push(range.start..range.start + width);
    cuts.push(range.end - width..range.end);
}

/// Cuts a fenced block's first line, and its last when that line only repeats the fence.
fn fences(source: &str, range: &Range<usize>, cuts: &mut Vec<Range<usize>>) {
    let block = &source[range.clone()];
    let mark = block.as_bytes()[0];
    let fence = run(source, range.start, mark);
    let first = block.find('\n').map_or(range.end, |at| range.start + at);
    cuts.push(fence_line(source, range.start, first));
    let Some(last) = block.rfind('\n').map(|at| range.start + at + 1) else {
        return;
    };
    let closing = &source[last..range.end];
    let fenced = closing.trim_start_matches(|at: char| at.is_whitespace() || at == '>');
    let trimmed = fenced.trim_end();
    if trimmed.len() >= fence && trimmed.bytes().all(|at| at == mark) {
        let at = last + closing.len() - fenced.len();
        cuts.push(fence_line(source, at, range.end));
    }
}

/// The fence at `start..end` with the whitespace and quote markers before it on its line, and
/// its newline, or
/// the one before it when it ends the text.
fn fence_line(source: &str, start: usize, end: usize) -> Range<usize> {
    let line = source[..start].rfind('\n').map_or(0, |at| at + 1);
    let before = source[line..start].trim_start_matches(|at: char| at.is_whitespace() || at == '>');
    let start = if before.is_empty() { line } else { start };
    if source[end..].starts_with('\n') {
        start..end + 1
    } else if source[..start].ends_with('\n') {
        start - 1..end
    } else {
        start..end
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::Modifier;

    use super::*;

    fn shown(source: &str) -> (String, Vec<(String, Look)>) {
        let (text, marks, ..) = render(source);
        let marked = marks
            .into_iter()
            .map(|(range, look)| (text[range].to_string(), look))
            .collect();
        (text, marked)
    }

    fn look(modifier: Modifier) -> Look {
        Look::styled(modifier)
    }

    fn bold() -> Look {
        look(Modifier::BOLD)
    }

    fn code() -> Look {
        Look::CODE
    }

    fn heading() -> Look {
        Look::toned(Tone::Heading)
    }

    /// The text of each code block of `source` as shown, and its language.
    fn blocks(source: &str) -> Vec<(String, String)> {
        let (text, .., blocks) = render(source);
        let shown = blocks.into_iter();
        shown
            .map(|block| (text[block.range].to_string(), block.lang))
            .collect()
    }

    fn marked(pairs: &[(&str, Look)]) -> Vec<(String, Look)> {
        pairs
            .iter()
            .map(|(text, look)| (text.to_string(), *look))
            .collect()
    }

    #[test]
    fn delimiters_go_and_what_they_wrapped_is_styled() {
        assert_eq!(
            shown("**Fixed** the race in `wrap()`."),
            (
                "Fixed the race in wrap().".to_string(),
                marked(&[("Fixed", bold()), ("wrap()", code())])
            )
        );
    }

    #[test]
    fn nested_and_struck_spans_combine_their_looks() {
        assert_eq!(
            shown("***both*** _it_ ~~gone~~"),
            (
                "both it gone".to_string(),
                marked(&[
                    ("both", look(Modifier::BOLD | Modifier::ITALIC)),
                    ("it", look(Modifier::ITALIC)),
                    ("gone", look(Modifier::CROSSED_OUT)),
                ])
            )
        );
    }

    #[test]
    fn a_heading_loses_its_hashes_and_shows_as_a_heading() {
        assert_eq!(
            shown("## Fix\nnext"),
            ("Fix\nnext".to_string(), marked(&[("Fix", heading())]))
        );
        assert_eq!(
            shown("## Summary ##\nnext"),
            (
                "Summary\nnext".to_string(),
                marked(&[("Summary", heading())])
            )
        );
        assert_eq!(render("# C#").0, "C#", "a hash not after a space is text");
    }

    #[test]
    fn a_fenced_block_loses_its_fence_lines() {
        let source = "Here:\n```rust\nlet x = 1;\n```\nDone.";
        assert_eq!(
            shown(source),
            ("Here:\nlet x = 1;\nDone.".to_string(), Vec::new())
        );
        assert_eq!(
            blocks(source),
            [("let x = 1;\n".to_string(), "rust".to_string())]
        );
        assert_eq!(
            blocks("```rust\n\tlet x = 1;\n\t\tuse_x(x);\n```"),
            [(
                "    let x = 1;\n        use_x(x);".to_string(),
                "rust".to_string()
            )]
        );
        assert_eq!(render("x\n```\ncode\n```").0, "x\ncode");
        assert_eq!(
            blocks("x\n```\ncode\n```"),
            [("code".to_string(), String::new())]
        );
        assert_eq!(render("- item\n  ```\n  code\n  ```").0, "· item\n  code");
        assert_eq!(render("```\n```").0, "");
        assert_eq!(render("> ```\n> code\n> ```\nafter").0, "> code\nafter");
    }

    #[test]
    fn streaming_markdown_shows_as_typed_until_it_closes() {
        assert_eq!(shown("a **b"), ("a **b".to_string(), Vec::new()));
        assert_eq!(render("open:\n```\nstill").0, "open:\nstill");
        assert_eq!(
            blocks("open:\n```\nstill"),
            [("still".to_string(), String::new())]
        );
    }

    #[test]
    fn a_table_reports_its_cells() {
        let (text, marks, tables, _) = render("x\n\n| a | **b** |\n|---|---|\n| 1 |\n\ny");
        assert_eq!(text, "x\n\n| a | b |\n|---|---|\n| 1 |\n\ny");
        assert_eq!(
            &text[tables[0].range.clone()],
            "| a | b |\n|---|---|\n| 1 |\n"
        );
        let cells: Vec<Vec<&str>> = tables[0]
            .rows
            .iter()
            .map(|row| row.iter().map(|cell| text[cell.clone()].trim()).collect())
            .collect();
        assert_eq!(cells, [vec!["a", "b"], vec!["1", ""]]);
        assert_eq!(marks.len(), 1);
        assert!(
            render("| a | b |\n|--").2.is_empty(),
            "a table still streaming shows as typed"
        );
    }

    #[test]
    fn bullets_show_as_dots_and_keep_the_styles_after_them() {
        assert_eq!(
            shown("- one\n* **two**\n+ three\n1. four"),
            (
                "· one\n· two\n· three\n1. four".to_string(),
                marked(&[("two", bold())])
            )
        );
        assert_eq!(render("> - quoted").0, "> · quoted");
    }

    #[test]
    fn everything_else_stays_as_typed() {
        let source = "| a | b |\n> quote\n[x](y) snake_case_name a * b * c \\*";
        assert_eq!(shown(source), (source.to_string(), Vec::new()));
    }
}
