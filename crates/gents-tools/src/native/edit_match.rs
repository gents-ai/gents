use std::ops::Range;

mod batch;
mod diff;

pub(super) use batch::{decide_batch, BatchFailure, Rejection};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    Exact,
    TrailingWs,
    Trim,
    Unicode,
    Regex,
}

impl Strategy {
    pub fn as_str(self) -> &'static str {
        match self {
            Strategy::Exact => "exact",
            Strategy::TrailingWs => "trailing_whitespace",
            Strategy::Trim => "trim",
            Strategy::Unicode => "unicode",
            Strategy::Regex => "regex",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchMode {
    Ladder,
    Regex,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClosestMatch {
    pub line: usize,
    pub similarity_pct: u8,
    pub first_diff: Option<(String, String)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OccurrencePreview {
    pub line: usize,
    pub text: String,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum EditFailure {
    #[error("old_text was not found")]
    NotFound { closest: Option<ClosestMatch> },
    #[error("old_text matches {count} locations (strategy {strategy})")]
    Ambiguous {
        strategy: &'static str,
        count: usize,
        previews: Vec<OccurrencePreview>,
    },
    #[error("old_text and new_text produce identical content")]
    Noop,
    #[error("invalid regex: {error}")]
    InvalidRegex { error: regex::Error },
}

#[derive(Debug, PartialEq, Eq)]
struct Patch {
    range: Range<usize>,
    replacement: String,
}

#[derive(Debug, PartialEq, Eq)]
struct ResolvedEdit {
    strategy: Strategy,
    patches: Vec<Patch>,
}

struct OriginalText<'a> {
    raw: &'a str,
    bom: &'a str,
    normalized: String,
    crlf_positions: Vec<usize>,
    prefer_crlf: bool,
}

impl<'a> OriginalText<'a> {
    fn new(raw: &'a str) -> Self {
        let bom_len = if raw.starts_with('\u{FEFF}') {
            '\u{FEFF}'.len_utf8()
        } else {
            0
        };
        let (bom, raw) = raw.split_at(bom_len);
        let mut crlf_positions = Vec::new();
        let mut normalized = String::with_capacity(raw.len());
        let mut cursor = 0;
        for (position, _) in raw.match_indices("\r\n") {
            normalized.push_str(&raw[cursor..position]);
            crlf_positions.push(normalized.len());
            normalized.push('\n');
            cursor = position + 2;
        }
        normalized.push_str(&raw[cursor..]);
        let newline_count = normalized.bytes().filter(|&byte| byte == b'\n').count();
        let prefer_crlf =
            !crlf_positions.is_empty() && crlf_positions.len() >= newline_count.div_ceil(2);
        Self {
            raw,
            bom,
            normalized,
            crlf_positions,
            prefer_crlf,
        }
    }

    fn unchanged(&self, range: Range<usize>) -> &'a str {
        let raw_offset = |offset| {
            offset
                + self
                    .crlf_positions
                    .partition_point(|&position| position < offset)
        };
        &self.raw[raw_offset(range.start)..raw_offset(range.end)]
    }

    fn append_replacement(&self, result: &mut String, patch: &Patch) {
        if self.normalized[patch.range.clone()] == patch.replacement {
            result.push_str(self.unchanged(patch.range.clone()));
        } else if self.prefer_crlf {
            result.push_str(&patch.replacement.replace('\n', "\r\n"));
        } else {
            result.push_str(&patch.replacement);
        }
    }
}

fn resolve(
    content: &str,
    edit: &super::args::FileReplacement,
    mode: MatchMode,
) -> Result<ResolvedEdit, EditFailure> {
    if edit.old_text.is_empty() {
        return Err(EditFailure::NotFound { closest: None });
    }
    let pattern = edit.old_text.replace("\r\n", "\n");
    let replacement = edit.new_text.replace("\r\n", "\n");
    let resolved = match mode {
        MatchMode::Regex => resolve_regex(content, &pattern, &replacement, edit.replace_all),
        MatchMode::Ladder => resolve_ladder(content, &pattern, &replacement, edit.replace_all),
    }?;
    if resolved
        .patches
        .iter()
        .all(|patch| content[patch.range.clone()] == patch.replacement)
    {
        return Err(EditFailure::Noop);
    }
    Ok(resolved)
}

fn resolve_regex(
    content: &str,
    pattern: &str,
    new_text: &str,
    replace_all: bool,
) -> Result<ResolvedEdit, EditFailure> {
    const REGEX_SIZE_LIMIT: usize = 10 * (1 << 20);
    let regex = regex::RegexBuilder::new(pattern)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
        .map_err(|error| EditFailure::InvalidRegex { error })?;
    let matches: Vec<_> = regex.find_iter(content).collect();
    if matches.is_empty() {
        return Err(EditFailure::NotFound { closest: None });
    }
    if matches.len() > 1 && !replace_all {
        let previews = matches
            .iter()
            .take(5)
            .map(|m| {
                let line = 1 + content[..m.start()].matches('\n').count();
                let end = floor_char_boundary(content, m.end().min(m.start() + 120));
                OccurrencePreview {
                    line,
                    text: content[m.start()..end].to_string(),
                }
            })
            .collect();
        return Err(EditFailure::Ambiguous {
            strategy: Strategy::Regex.as_str(),
            count: matches.len(),
            previews,
        });
    }
    let patches = regex
        .captures_iter(content)
        .map(|captures| {
            let range = captures.get(0).expect("regex capture group zero").range();
            let mut replacement = String::new();
            captures.expand(new_text, &mut replacement);
            Patch { range, replacement }
        })
        .collect();
    Ok(ResolvedEdit {
        strategy: Strategy::Regex,
        patches,
    })
}

fn resolve_ladder(
    content: &str,
    pattern: &str,
    replacement: &str,
    replace_all: bool,
) -> Result<ResolvedEdit, EditFailure> {
    let exact: Vec<usize> = content.match_indices(pattern).map(|(i, _)| i).collect();
    if !exact.is_empty() {
        if exact.len() > 1 && !replace_all {
            let previews = exact
                .iter()
                .take(5)
                .map(|&i| OccurrencePreview {
                    line: 1 + content[..i].matches('\n').count(),
                    text: line_at_offset(content, i).to_string(),
                })
                .collect();
            return Err(EditFailure::Ambiguous {
                strategy: Strategy::Exact.as_str(),
                count: exact.len(),
                previews,
            });
        }
        let patches = exact
            .into_iter()
            .map(|i| Patch {
                range: i..i + pattern.len(),
                replacement: replacement.to_string(),
            })
            .collect();
        return Ok(ResolvedEdit {
            strategy: Strategy::Exact,
            patches,
        });
    }

    resolve_windows(content, pattern, replacement, replace_all)
}

fn resolve_windows(
    content: &str,
    pattern: &str,
    replacement: &str,
    replace_all: bool,
) -> Result<ResolvedEdit, EditFailure> {
    let content_lines: Vec<&str> = content.split('\n').collect();
    let mut pattern_lines: Vec<&str> = pattern.split('\n').collect();
    let mut replacement_lines: Vec<&str> = replacement.split('\n').collect();
    let consumes_newline = pattern.ends_with('\n');
    if consumes_newline {
        pattern_lines.pop();
        if replacement.ends_with('\n') {
            replacement_lines.pop();
        }
    }
    for strategy in [Strategy::TrailingWs, Strategy::Trim, Strategy::Unicode] {
        let occurrences = window_occurrences(&content_lines, &pattern_lines, strategy);
        if occurrences.is_empty() {
            continue;
        }
        if occurrences.len() > 1 && !replace_all {
            let previews = occurrences
                .iter()
                .take(5)
                .map(|&i| OccurrencePreview {
                    line: i + 1,
                    text: content_lines[i].to_string(),
                })
                .collect();
            return Err(EditFailure::Ambiguous {
                strategy: strategy.as_str(),
                count: occurrences.len(),
                previews,
            });
        }
        let mut offset = 0;
        let offsets: Vec<_> = content_lines
            .iter()
            .map(|line| {
                let start = offset;
                offset += line.len() + 1;
                start
            })
            .collect();
        let patches = occurrences
            .into_iter()
            .map(|first| {
                let last = first + pattern_lines.len() - 1;
                let mut end = offsets[last] + content_lines[last].len();
                let mut rendered = reindent_replacement(
                    &replacement_lines,
                    strategy,
                    content_lines[first],
                    pattern_lines[0],
                )
                .join("\n");
                if consumes_newline && end < content.len() {
                    end += 1;
                    if replacement.ends_with('\n') {
                        rendered.push('\n');
                    }
                }
                Patch {
                    range: offsets[first]..end,
                    replacement: rendered,
                }
            })
            .collect();
        return Ok(ResolvedEdit { strategy, patches });
    }

    Err(EditFailure::NotFound {
        closest: closest_match(&content_lines, &pattern_lines),
    })
}

fn line_matches(strategy: Strategy, file_line: &str, pattern_line: &str) -> bool {
    match strategy {
        Strategy::Exact | Strategy::Regex => file_line == pattern_line,
        Strategy::TrailingWs => file_line.trim_end() == pattern_line.trim_end(),
        Strategy::Trim => file_line.trim() == pattern_line.trim(),
        Strategy::Unicode => {
            normalize_unicode(file_line.trim()) == normalize_unicode(pattern_line.trim())
        }
    }
}

fn normalize_unicode(line: &str) -> String {
    line.chars()
        .map(|c| match c {
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{2018}'..='\u{201B}' => '\'',
            '\u{201C}'..='\u{201F}' => '"',
            '\u{00A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
            other => other,
        })
        .collect()
}

fn window_occurrences(
    content_lines: &[&str],
    pattern_lines: &[&str],
    strategy: Strategy,
) -> Vec<usize> {
    if pattern_lines.is_empty() || pattern_lines.len() > content_lines.len() {
        return Vec::new();
    }
    let mut occurrences = Vec::new();
    let mut next_free = 0;
    for i in 0..=content_lines.len() - pattern_lines.len() {
        if i < next_free {
            continue;
        }
        let matched = pattern_lines
            .iter()
            .enumerate()
            .all(|(k, p)| line_matches(strategy, content_lines[i + k], p));
        if matched {
            occurrences.push(i);
            next_free = i + pattern_lines.len();
        }
    }
    occurrences
}

fn leading_whitespace(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

fn reindent_replacement(
    replacement_lines: &[&str],
    strategy: Strategy,
    matched_first: &str,
    pattern_first: &str,
) -> Vec<String> {
    match strategy {
        Strategy::Trim | Strategy::Unicode => {
            let matched_lead = leading_whitespace(matched_first);
            let pattern_lead = leading_whitespace(pattern_first);
            replacement_lines
                .iter()
                .map(|l| {
                    if let Some(rest) = l.strip_prefix(pattern_lead) {
                        format!("{matched_lead}{rest}")
                    } else {
                        l.to_string()
                    }
                })
                .collect()
        }
        _ => replacement_lines.iter().map(|l| l.to_string()).collect(),
    }
}

fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    while index > 0 && !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn line_at_offset(content: &str, offset: usize) -> &str {
    let start = content[..offset].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let end = content[offset..]
        .find('\n')
        .map(|i| offset + i)
        .unwrap_or(content.len());
    &content[start..end]
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(curr[j] + 1);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

fn similarity(a: &str, b: &str) -> f64 {
    let max = a.chars().count().max(b.chars().count());
    if max == 0 {
        return 1.0;
    }
    1.0 - levenshtein(a, b) as f64 / max as f64
}

fn closest_match(content_lines: &[&str], pattern_lines: &[&str]) -> Option<ClosestMatch> {
    const MAX_CLOSEST_WINDOWS: usize = 20_000;
    if pattern_lines.is_empty() || content_lines.len() < pattern_lines.len() {
        return None;
    }
    let windows = (content_lines.len() - pattern_lines.len() + 1).min(MAX_CLOSEST_WINDOWS);
    let mut best: Option<(usize, f64)> = None;
    for i in 0..windows {
        let score: f64 = pattern_lines
            .iter()
            .enumerate()
            .map(|(k, p)| similarity(content_lines[i + k].trim(), p.trim()))
            .sum::<f64>()
            / pattern_lines.len() as f64;
        if best.is_none_or(|(_, b)| score > b) {
            best = Some((i, score));
        }
    }
    let (i, score) = best?;
    let first_diff = pattern_lines.iter().enumerate().find_map(|(k, p)| {
        let file_line = content_lines[i + k];
        if file_line.trim() != p.trim() {
            Some((p.to_string(), file_line.to_string()))
        } else {
            None
        }
    });
    Some(ClosestMatch {
        line: i + 1,
        similarity_pct: (score * 100.0).round().clamp(0.0, 100.0) as u8,
        first_diff,
    })
}

#[cfg(test)]
mod pushdown_tests;
