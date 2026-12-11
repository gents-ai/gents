/// Splits streamed reply text into sentences to speak, dropping markdown that
/// reads badly aloud.
#[derive(Default)]
pub struct Sentences {
    pending: String,
    in_code: bool,
}

/// A sentence shorter than this waits for the next one, so speech does not
/// start with a lone "Sure." fragment of a longer thought.
const MIN_CHARS: usize = 24;

impl Sentences {
    /// Adds a delta and returns every sentence it completed.
    pub fn push(&mut self, delta: &str) -> Vec<String> {
        self.pending.push_str(delta);
        let mut sentences = Vec::new();
        loop {
            let Some(end) = boundary(&self.pending, MIN_CHARS) else {
                break;
            };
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
        speakable(sentence)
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

fn speakable(text: &str) -> Option<String> {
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
    let cleaned = cleaned.trim();
    cleaned
        .chars()
        .any(char::is_alphanumeric)
        .then(|| cleaned.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentences_come_out_as_their_ends_arrive() {
        let mut sentences = Sentences::default();
        assert!(sentences.push("WireGuard is a VPN protocol").is_empty());
        assert_eq!(
            sentences.push(" built into Linux. It is fast"),
            ["WireGuard is a VPN protocol built into Linux."]
        );
        assert_eq!(sentences.finish().as_deref(), Some("It is fast"));
    }

    #[test]
    fn a_short_opening_joins_the_next_sentence() {
        let mut sentences = Sentences::default();
        assert_eq!(
            sentences.push("Sure. I can check the logs for you. "),
            ["Sure. I can check the logs for you."]
        );
    }

    #[test]
    fn markdown_is_read_as_plain_words() {
        let mut sentences = Sentences::default();
        assert_eq!(
            sentences
                .push("## **Status**\n- `main` is green\n```rust\nfn main() {}\n```\nDone here.\n"),
            ["Status", "main is green", "Done here."]
        );
        assert_eq!(sentences.finish(), None);
    }
}
