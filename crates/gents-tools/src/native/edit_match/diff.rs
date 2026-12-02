use std::fmt::Write as _;

use super::Patch;

#[derive(Default)]
pub(super) struct Preview {
    pub first_changed_line: usize,
    pub text: String,
    old_lines: usize,
    new_lines: usize,
}

impl Preview {
    pub(super) fn skip(&mut self, unchanged: &str) {
        let count = line_breaks(unchanged);
        self.old_lines += count;
        self.new_lines += count;
    }

    pub(super) fn record(&mut self, original: &str, patch: &Patch) {
        let consumed = &original[patch.range.clone()];
        if consumed != patch.replacement {
            let old_prefix = last_line(&original[..patch.range.start]);
            let boundary = &original[patch.range.end..];
            let suffix = boundary.split('\n').next().unwrap_or_default();
            let old = format!("{old_prefix}{consumed}{suffix}");
            let new = format!("{old_prefix}{}{suffix}", patch.replacement);
            self.record_hunk(&old, &new);
        }
        self.old_lines += line_breaks(consumed);
        self.new_lines += line_breaks(&patch.replacement);
    }

    fn record_hunk(&mut self, old: &str, new: &str) {
        let old: Vec<_> = old.split('\n').collect();
        let new: Vec<_> = new.split('\n').collect();
        let same = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let tail = old[same..]
            .iter()
            .rev()
            .zip(new[same..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let old_start = self.old_lines + same + 1;
        let new_start = self.new_lines + same + 1;
        if self.first_changed_line == 0 {
            self.first_changed_line = old_start;
        }
        let _ = writeln!(self.text, "@@ line {old_start} {new_start}");
        for (offset, line) in old[same..old.len() - tail].iter().enumerate() {
            let _ = writeln!(self.text, "-{:>5} | {line}", old_start + offset);
        }
        for (offset, line) in new[same..new.len() - tail].iter().enumerate() {
            let _ = writeln!(self.text, "+{:>5} | {line}", new_start + offset);
        }
    }
}

fn line_breaks(text: &str) -> usize {
    text.bytes().filter(|&byte| byte == b'\n').count()
}

fn last_line(text: &str) -> &str {
    text.rsplit('\n').next().unwrap_or_default()
}
