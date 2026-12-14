use gents_documents::CompiledScript;

use crate::spoken;

/// Splits streamed reply text into sentences to speak, dropping markdown that
/// reads badly aloud. The shortest sentence spoken alone and every rewrite
/// come from the resolved voice script.
pub struct Sentences {
    pending: String,
    in_code: bool,
    script: CompiledScript,
}

impl Sentences {
    pub fn new(script: CompiledScript) -> Self {
        Self {
            pending: String::new(),
            in_code: false,
            script,
        }
    }

    pub fn reset(&mut self) {
        self.pending.clear();
        self.in_code = false;
    }

    /// Adds a delta and returns every sentence it completed.
    pub fn push(&mut self, delta: &str) -> Vec<String> {
        self.pending.push_str(delta);
        let mut sentences = Vec::new();
        while let Some(end) = boundary(
            &self.pending,
            self.script.numbers().min_sentence_chars() as usize,
        ) {
            let sentence: String = self.pending.drain(..end).collect();
            if let Some(spoken) = self.speakable(&sentence) {
                sentences.push(spoken);
            }
        }
        sentences
    }

    /// The rest of the reply, once it ended.
    pub fn finish(&mut self) -> Option<String> {
        let rest = std::mem::take(&mut self.pending);
        self.speakable(&rest)
    }

    /// Code blocks are skipped whole; a line break ends every sentence, so a
    /// fence is always a sentence of its own.
    fn speakable(&mut self, sentence: &str) -> Option<String> {
        if sentence.trim_start().starts_with("```") {
            self.in_code = !self.in_code;
            return None;
        }
        if self.in_code {
            return None;
        }
        speakable(sentence, &self.script)
    }
}

/// The byte index just past the first sentence end at or after `min` chars:
/// `.`, `?` or `!` followed by whitespace, or a line break.
fn boundary(text: &str, min: usize) -> Option<usize> {
    let mut chars = text.char_indices().peekable();
    let mut count = 0;
    while let Some((index, c)) = chars.next() {
        count += 1;
        let next = chars.peek().map(|(_, next)| *next);
        let ends = match c {
            '\n' => true,
            '.' | '?' | '!' => next.is_some_and(char::is_whitespace),
            _ => false,
        };
        if ends && (count >= min || c == '\n') {
            return Some(index + c.len_utf8());
        }
    }
    None
}

fn speakable(text: &str, script: &CompiledScript) -> Option<String> {
    let cleaned: String = text
        .lines()
        .map(|line| {
            line.trim()
                .trim_start_matches(['#', '>', '-', '*', '+'])
                .trim_start()
        })
        .filter(|line| !line.starts_with('|'))
        .collect::<Vec<_>>()
        .join(" ")
        .replace(['*', '`', '_'], "");
    let cleaned = spoken::sentence(cleaned.trim(), script);
    cleaned
        .chars()
        .any(char::is_alphanumeric)
        .then_some(cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn script() -> CompiledScript {
        crate::spoken::generic_script()
    }

    #[test]
    fn sentences_come_out_as_their_ends_arrive() {
        let mut sentences = Sentences::new(script());
        assert!(sentences.push("WireGuard is a VPN protocol").is_empty());
        assert_eq!(
            sentences.push(" built into Linux. It is fast"),
            ["WireGuard is a VPN protocol built into Linux."]
        );
        assert_eq!(sentences.finish().as_deref(), Some("It is fast"));
    }

    #[test]
    fn a_short_opening_joins_the_next_sentence() {
        let mut sentences = Sentences::new(script());
        assert_eq!(
            sentences.push("Sure. I can check the logs for you. "),
            ["Sure. I can check the logs for you."]
        );
    }

    #[test]
    fn markdown_is_read_as_plain_words() {
        let mut sentences = Sentences::new(script());
        assert_eq!(
            sentences
                .push("## **Status**\n- `main` is green\n```rust\nfn main() {}\n```\nDone here.\n"),
            ["Status", "main is green", "Done here."]
        );
        assert_eq!(sentences.finish(), None);
    }

    #[test]
    fn a_sentence_reads_as_words_with_a_link_and_a_pull_request() {
        let mut sentences = Sentences::new(script());
        assert_eq!(
            sentences.push("See [the fix](https://example.com/pr) in #123. Ship v1.2.3 today.\n"),
            [
                "See the fix in pull request 123.",
                "Ship version 1.2.3 today."
            ]
        );
    }
}
