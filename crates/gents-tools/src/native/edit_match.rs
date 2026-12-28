use std::fmt::Write as _;
use std::ops::Range;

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

pub struct EditRequest<'a> {
    pub old_text: &'a str,
    pub new_text: &'a str,
    pub replace_all: bool,
    pub match_mode: MatchMode,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Splice {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

#[derive(Debug, PartialEq)]
pub enum EditMatch {
    Matched {
        strategy: Strategy,
        splices: Vec<Splice>,
    },
    NotFound {
        closest: Option<ClosestMatch>,
    },
    Ambiguous {
        strategy: Strategy,
        count: usize,
        previews: Vec<OccurrencePreview>,
    },
    InvalidRegex {
        error: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Failed { index: usize },
    Noop { index: usize },
    Overlap { first: usize, second: usize },
    Unchanged,
}

#[derive(Debug, PartialEq)]
pub enum BatchOutcome {
    Applied {
        result: String,
        skipped_noops: Vec<usize>,
    },
    Refused {
        refusals: Vec<Refusal>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    CrLf,
}

pub struct NormalizedContent {
    pub text: String,
    pub ending: LineEnding,
    pub had_bom: bool,
}

pub fn normalize_content(raw: &str) -> NormalizedContent {
    let (had_bom, rest) = match raw.strip_prefix('\u{FEFF}') {
        Some(rest) => (true, rest),
        None => (false, raw),
    };
    let crlf = rest.matches("\r\n").count();
    let lf_total = rest.matches('\n').count();
    let ending = if crlf > 0 && crlf * 2 >= lf_total {
        LineEnding::CrLf
    } else {
        LineEnding::Lf
    };
    NormalizedContent {
        text: rest.replace("\r\n", "\n"),
        ending,
        had_bom,
    }
}

pub fn restore_content(text: &str, ending: LineEnding, had_bom: bool) -> String {
    let body = match ending {
        LineEnding::Lf => text.to_string(),
        LineEnding::CrLf => text.replace('\n', "\r\n"),
    };
    if had_bom {
        format!("\u{FEFF}{body}")
    } else {
        body
    }
}

pub fn match_edit(content: &str, req: &EditRequest<'_>) -> EditMatch {
    if req.old_text.is_empty() {
        return EditMatch::NotFound { closest: None };
    }
    match req.match_mode {
        MatchMode::Regex => match_regex(content, req.old_text, req.new_text, req.replace_all),
        MatchMode::Ladder => match_ladder(content, req.old_text, req.new_text, req.replace_all),
    }
}

/// Splices of one edit must not conflict, and each must lie on char
/// boundaries with `start <= end <= content.len()`; the matcher guarantees both.
/// Lean: `Proofs.EditMatch.Batch.decideBatch`.
pub fn decide_batch(content: &str, edits: &[EditMatch]) -> BatchOutcome {
    let mut refusals = Vec::new();
    let mut matched = Vec::new();
    let mut active = Vec::new();
    let mut skipped_noops = Vec::new();
    for (index, edit) in edits.iter().enumerate() {
        match edit {
            EditMatch::Matched { splices, .. } => {
                matched.push((index, splices));
                if splices
                    .iter()
                    .all(|splice| content[splice.start..splice.end] == splice.text)
                {
                    skipped_noops.push(index);
                } else {
                    active.push((index, splices));
                }
            }
            EditMatch::NotFound { .. }
            | EditMatch::Ambiguous { .. }
            | EditMatch::InvalidRegex { .. } => refusals.push(Refusal::Failed { index }),
        }
    }
    for (position, (first, a)) in matched.iter().enumerate() {
        for (second, b) in &matched[position + 1..] {
            if a.iter().any(|x| b.iter().any(|y| conflicts(x, y))) {
                refusals.push(Refusal::Overlap {
                    first: *first,
                    second: *second,
                });
            }
        }
    }
    if !refusals.is_empty() {
        return BatchOutcome::Refused { refusals };
    }
    if active.is_empty() {
        return if skipped_noops.is_empty() {
            BatchOutcome::Refused {
                refusals: vec![Refusal::Unchanged],
            }
        } else {
            BatchOutcome::Refused {
                refusals: skipped_noops
                    .into_iter()
                    .map(|index| Refusal::Noop { index })
                    .collect(),
            }
        };
    }
    let result = apply(
        content,
        active.iter().flat_map(|(_, splices)| *splices).collect(),
    );
    if result == content {
        BatchOutcome::Refused {
            refusals: vec![Refusal::Unchanged],
        }
    } else {
        BatchOutcome::Applied {
            result,
            skipped_noops,
        }
    }
}

fn apply(content: &str, mut splices: Vec<&Splice>) -> String {
    splices.sort_by_key(|splice| splice.start);
    let mut result = String::with_capacity(content.len());
    let mut at = 0;
    for splice in splices {
        result.push_str(&content[at..splice.start]);
        result.push_str(&splice.text);
        at = splice.end;
    }
    result.push_str(&content[at..]);
    result
}

pub(crate) fn conflicts(a: &Splice, b: &Splice) -> bool {
    a.start == b.start || (a.start < b.end && b.start < a.end)
}

pub fn first_changed_line(content: &str, splices: &[Splice]) -> usize {
    let result = apply(content, splices.iter().collect());
    content
        .split('\n')
        .zip(result.split('\n'))
        .position(|(a, b)| a != b)
        .map(|i| i + 1)
        .unwrap_or_else(|| content.split('\n').count().min(result.split('\n').count()))
}

fn match_regex(content: &str, pattern: &str, new_text: &str, replace_all: bool) -> EditMatch {
    const REGEX_SIZE_LIMIT: usize = 10 * (1 << 20);
    let regex = match regex::RegexBuilder::new(pattern)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
    {
        Ok(regex) => regex,
        Err(error) => {
            return EditMatch::InvalidRegex {
                error: error.to_string(),
            };
        }
    };
    let count = regex.find_iter(content).count();
    if count == 0 {
        return EditMatch::NotFound { closest: None };
    }
    if count > 1 && !replace_all {
        let previews = regex
            .find_iter(content)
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
        return EditMatch::Ambiguous {
            strategy: Strategy::Regex,
            count,
            previews,
        };
    }
    let splices = regex
        .captures_iter(content)
        .map(|caps| {
            let whole = caps.get_match();
            let mut text = String::new();
            caps.expand(new_text, &mut text);
            Splice {
                start: whole.start(),
                end: whole.end(),
                text,
            }
        })
        .collect();
    EditMatch::Matched {
        strategy: Strategy::Regex,
        splices,
    }
}

fn match_ladder(content: &str, pattern: &str, replacement: &str, replace_all: bool) -> EditMatch {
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
            return EditMatch::Ambiguous {
                strategy: Strategy::Exact,
                count: exact.len(),
                previews,
            };
        }
        return EditMatch::Matched {
            strategy: Strategy::Exact,
            splices: exact
                .into_iter()
                .map(|start| Splice {
                    start,
                    end: start + pattern.len(),
                    text: replacement.to_owned(),
                })
                .collect(),
        };
    }

    let content_lines: Vec<&str> = content.split('\n').collect();
    let mut pattern_lines: Vec<&str> = pattern.split('\n').collect();
    let mut replacement_lines: Vec<&str> = replacement.split('\n').collect();
    let mut merge_tail = false;
    if pattern_lines.len() > 1 && pattern_lines.last() == Some(&"") {
        pattern_lines.pop();
        if replacement_lines.last() == Some(&"") {
            replacement_lines.pop();
        } else {
            merge_tail = true;
        }
    }
    for strategy in [Strategy::TrailingWs, Strategy::Trim, Strategy::Unicode] {
        let occ = window_occurrences(&content_lines, &pattern_lines, strategy);
        if occ.is_empty() {
            continue;
        }
        if occ.len() > 1 && !replace_all {
            let previews = occ
                .iter()
                .take(5)
                .map(|&i| OccurrencePreview {
                    line: i + 1,
                    text: content_lines[i].to_string(),
                })
                .collect();
            return EditMatch::Ambiguous {
                strategy,
                count: occ.len(),
                previews,
            };
        }
        return EditMatch::Matched {
            strategy,
            splices: window_splices(
                &content_lines,
                &pattern_lines,
                &replacement_lines,
                strategy,
                &occ,
                merge_tail,
            ),
        };
    }

    EditMatch::NotFound {
        closest: closest_match(&content_lines, &pattern_lines),
    }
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

/// A window replaced by no lines also removes one line separator: the one
/// after it, except in a run of adjacent windows that ends the content and
/// does not start it, where each takes the one before it, so no two windows
/// claim the same separator.
fn window_splices(
    content_lines: &[&str],
    pattern_lines: &[&str],
    replacement_lines: &[&str],
    strategy: Strategy,
    occ: &[usize],
    merge_tail: bool,
) -> Vec<Splice> {
    let starts = line_starts(content_lines);
    let width = pattern_lines.len();
    let removes_lines = replacement_lines.is_empty();
    let mut tail_from = occ.len();
    if removes_lines {
        let mut next = content_lines.len();
        while tail_from > 0 && occ[tail_from - 1] + width == next {
            tail_from -= 1;
            next = occ[tail_from];
        }
    }
    let takes_preceding = tail_from < occ.len() && occ[tail_from] > 0;
    occ.iter()
        .enumerate()
        .map(|(k, &i)| {
            let last = i + width - 1;
            let mut start = starts[i];
            let mut end = starts[last] + content_lines[last].len();
            let has_following = last + 1 < content_lines.len();
            if removes_lines && takes_preceding && k >= tail_from {
                start -= 1;
            } else if (removes_lines || merge_tail) && has_following {
                end += 1;
            }
            let text = reindent_replacement(
                replacement_lines,
                strategy,
                content_lines[i],
                pattern_lines.first().copied().unwrap_or(""),
            )
            .join("\n");
            Splice { start, end, text }
        })
        .collect()
}

fn line_starts(lines: &[&str]) -> Vec<usize> {
    lines
        .iter()
        .scan(0, |offset, line| {
            let start = *offset;
            *offset += line.len() + 1;
            Some(start)
        })
        .collect()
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

pub fn render_diff(original: &str, result: &str, splices: &[&Splice]) -> String {
    const CONTEXT: usize = 2;
    let old: Vec<&str> = original.split('\n').collect();
    let new: Vec<&str> = result.split('\n').collect();
    let (old_starts, new_starts) = (line_starts(&old), line_starts(&new));
    let mut ordered = splices.to_vec();
    ordered.sort_by_key(|splice| splice.start);
    let mut blocks: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    let (mut old_end, mut new_end) = (0, 0);
    for splice in ordered {
        let new_start = new_end + (splice.start - old_end);
        (old_end, new_end) = (splice.end, new_start + splice.text.len());
        let old_lines = line_of(&old_starts, splice.start)..line_of(&old_starts, old_end) + 1;
        let new_lines = line_of(&new_starts, new_start)..line_of(&new_starts, new_end) + 1;
        match blocks.last_mut() {
            Some((prev_old, prev_new)) if old_lines.start < prev_old.end => {
                prev_old.end = old_lines.end;
                prev_new.end = new_lines.end;
            }
            _ => blocks.push((old_lines, new_lines)),
        }
    }
    for (old_lines, new_lines) in &mut blocks {
        while old_lines.start < old_lines.end
            && new_lines.start < new_lines.end
            && old[old_lines.start] == new[new_lines.start]
        {
            old_lines.start += 1;
            new_lines.start += 1;
        }
        while old_lines.start < old_lines.end
            && new_lines.start < new_lines.end
            && old[old_lines.end - 1] == new[new_lines.end - 1]
        {
            old_lines.end -= 1;
            new_lines.end -= 1;
        }
    }
    blocks.retain(|(old_lines, new_lines)| !old_lines.is_empty() || !new_lines.is_empty());
    let mut out = String::new();
    let mut blocks = blocks.into_iter().peekable();
    while let Some(mut block) = blocks.next() {
        let ctx_start = block.0.start.saturating_sub(CONTEXT);
        let _ = writeln!(out, "@@ line {}", ctx_start + 1);
        push_lines(&mut out, ' ', &old, ctx_start..block.0.start);
        loop {
            push_lines(&mut out, '-', &old, block.0.clone());
            push_lines(&mut out, '+', &new, block.1.clone());
            let Some(next) = blocks.next_if(|next| next.0.start <= block.0.end + 2 * CONTEXT)
            else {
                break;
            };
            push_lines(&mut out, ' ', &old, block.0.end..next.0.start);
            block = next;
        }
        let ctx_end = (block.0.end + CONTEXT).min(old.len());
        push_lines(&mut out, ' ', &old, block.0.end..ctx_end);
    }
    out.trim_end().to_string()
}

fn push_lines(out: &mut String, sign: char, lines: &[&str], range: Range<usize>) {
    for idx in range {
        let _ = writeln!(out, "{sign}{:>5} | {}", idx + 1, lines[idx]);
    }
}

fn line_of(starts: &[usize], offset: usize) -> usize {
    starts.partition_point(|&start| start <= offset) - 1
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
mod batch_conformance_tests;
#[cfg(test)]
mod pushdown_tests;
