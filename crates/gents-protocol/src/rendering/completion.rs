use crate::output::PresentationPart;

use super::{unescape_xml_text, xml_escape_attr, xml_escape_text, xml_text_replacement};

pub const NOTIFICATION_SUMMARY_BYTES: usize = 4000;
const TRUNCATION_MARKER: &str = "...";

pub fn tool_completion_presentation(
    tool_call_id: &str,
    tool_name: &str,
    status: &str,
    result: &str,
    reason: Option<&str>,
    budget: usize,
) -> (String, Vec<PresentationPart>) {
    let frame = CompletionFrame::new(tool_call_id, tool_name, status, reason);
    frame.render(result, budget, ByteCount::Rendered)
}

pub fn replay_tool_completion_presentation(
    tool_call_id: &str,
    tool_name: &str,
    status: &str,
    result: &str,
    reason: Option<&str>,
    published: &str,
) -> Option<(String, Vec<PresentationPart>)> {
    let frame = CompletionFrame::new(tool_call_id, tool_name, status, reason);
    let body = published
        .strip_prefix(&frame.prefix)?
        .strip_suffix(&frame.suffix)?;
    if body.len() <= NOTIFICATION_SUMMARY_BYTES {
        let replay = frame.render(result, body.len(), ByteCount::Rendered);
        if replay.0 == published {
            return Some(replay);
        }
    }
    let unescaped = unescape_xml_text(body);
    [
        unescaped.strip_suffix(TRUNCATION_MARKER).map(str::len),
        Some(unescaped.len()),
    ]
    .into_iter()
    .flatten()
    .filter(|budget| *budget <= NOTIFICATION_SUMMARY_BYTES)
    .map(|budget| frame.render(result, budget, ByteCount::Normalized))
    .find(|(text, _)| text == published)
}

fn opening(tool_call_id: &str, tool_name: &str, status: &str) -> String {
    format!(
        "<tool-completion tool_call_id=\"{}\" tool_name=\"{}\" status=\"{}\">",
        xml_escape_attr(tool_call_id),
        xml_escape_attr(tool_name),
        xml_escape_attr(status),
    )
}

impl super::CompletionMetadata {
    pub fn result_text(&self, published: &str) -> Option<String> {
        let start = usize::try_from(self.result_start_byte).ok()?;
        let end = usize::try_from(self.result_end_byte).ok()?;
        published.get(start..end).map(unescape_xml_text)
    }

    pub fn provider_notice(&self, evidence: &serde_json::Value) -> String {
        let opening = opening(&self.tool_call_id, &self.tool_name, &self.status);
        let body = xml_escape_text(&evidence.to_string());
        format!("{opening}\n{body}\n</tool-completion>")
    }
}

pub fn provider_answer(raw: &str, mut bytes: usize) -> (&str, bool) {
    for (index, ch) in raw.char_indices() {
        let width = match ch {
            '"' | '\\' | '\u{8}' | '\t' | '\n' | '\u{c}' | '\r' => 2,
            '\0'..='\u{1f}' => 6,
            _ => xml_text_replacement(ch).map_or(ch.len_utf8(), str::len),
        };
        let Some(remaining) = bytes.checked_sub(width) else {
            return (&raw[..index], true);
        };
        bytes = remaining;
    }
    (raw, false)
}

struct CompletionFrame {
    prefix: String,
    suffix: String,
}

impl CompletionFrame {
    fn new(tool_call_id: &str, tool_name: &str, status: &str, reason: Option<&str>) -> Self {
        let prefix = format!("{}\n  <result>", opening(tool_call_id, tool_name, status));
        let reason = reason
            .map(|reason| format!("\n  <reason>{}</reason>", xml_escape_text(reason)))
            .unwrap_or_default();
        let suffix = format!("</result>{reason}\n</tool-completion>");
        Self { prefix, suffix }
    }

    fn render(
        &self,
        raw: &str,
        budget: usize,
        count: ByteCount,
    ) -> (String, Vec<PresentationPart>) {
        let mut result = render_result(raw, budget, count);
        if result.truncated {
            let marker = match count {
                ByteCount::Normalized => TRUNCATION_MARKER,
                ByteCount::Rendered => {
                    let size = budget.min(TRUNCATION_MARKER.len());
                    result = render_result(raw, budget - size, count);
                    &TRUNCATION_MARKER[..size]
                }
            };
            if !marker.is_empty() {
                result.literal(marker);
            }
        }
        let text = format!("{}{}{}", self.prefix, result.text, self.suffix);
        let mut parts = vec![PresentationPart::Literal {
            text: self.prefix.clone(),
        }];
        parts.append(&mut result.parts);
        parts.push(PresentationPart::Literal {
            text: self.suffix.clone(),
        });
        (text, parts)
    }
}

#[derive(Clone, Copy)]
enum ByteCount {
    Rendered,
    Normalized,
}

#[derive(Default)]
struct ResultPresentation {
    text: String,
    parts: Vec<PresentationPart>,
    truncated: bool,
    range_start: Option<usize>,
    range_end: usize,
}

impl ResultPresentation {
    fn flush_range(&mut self) {
        if let Some(start) = self.range_start.take() {
            self.parts.push(PresentationPart::OutputRange {
                start_byte: start as u64,
                end_byte: self.range_end as u64,
            });
        }
    }

    fn literal(&mut self, text: &str) {
        self.flush_range();
        self.text.push_str(text);
        self.parts
            .push(PresentationPart::Literal { text: text.into() });
    }

    fn range(&mut self, text: char, start: usize) {
        self.text.push(text);
        self.range_start.get_or_insert(start);
        self.range_end = start + text.len_utf8();
    }
}

fn render_result(raw: &str, mut remaining: usize, count: ByteCount) -> ResultPresentation {
    let mut result = ResultPresentation::default();
    let mut pending_space = false;
    for (index, ch) in raw.char_indices() {
        if ch.is_whitespace() {
            pending_space = !result.text.is_empty();
            continue;
        }
        let literal = xml_text_replacement(ch).or(match ch {
            '"' => Some("\""),
            '\'' => Some("'"),
            _ => None,
        });
        let width = match (count, literal) {
            (ByteCount::Rendered, Some(text)) => text.len(),
            _ => ch.len_utf8(),
        };
        let bytes = width + usize::from(pending_space);
        if bytes > remaining {
            result.truncated = true;
            break;
        }
        remaining -= bytes;
        if pending_space {
            result.literal(" ");
            pending_space = false;
        }
        match literal {
            Some(text) => result.literal(text),
            None => result.range(ch, index),
        }
    }
    result.flush_range();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rendered_completion_result_follows_the_lean_budget() {
        gents_lean_vocab::families::tools_completion_presentation_rendered_result::replay(
            |input| {
                let (text, parts) = tool_completion_presentation(
                    "call",
                    "shell",
                    "failed",
                    &input.raw,
                    Some("details"),
                    input.bytes.try_into().unwrap(),
                );
                let meta = super::super::completion_metadata(&parts).unwrap();
                let replay = replay_tool_completion_presentation(
                    "call",
                    "shell",
                    "failed",
                    &input.raw,
                    Some("details"),
                    &text,
                )
                .unwrap();
                assert_eq!(replay.0, text);
                text[meta.result_start_byte as usize..meta.result_end_byte as usize].to_owned()
            },
        );
    }

    #[test]
    fn provider_answer_follows_the_rendered_byte_budget() {
        use gents_lean_vocab::families::tools_completion_presentation_rendered_provider_answer as model;
        model::replay(|input| {
            let bytes = input.bytes.try_into().unwrap();
            let (answer, truncated) = provider_answer(&input.raw, bytes);
            let encoded = xml_escape_text(&serde_json::to_string(answer).unwrap());
            assert!(encoded.len() - 2 <= bytes);
            model::ProviderAnswer {
                answer: answer.to_owned(),
                truncated,
            }
        });
    }

    #[test]
    fn replay_preserves_an_already_published_normalized_budget_notice() {
        let raw = "&".repeat(NOTIFICATION_SUMMARY_BYTES + 1);
        let frame = CompletionFrame::new("call", "shell", "failed", None);
        let published = format!(
            "{}{}...{}",
            frame.prefix,
            "&amp;".repeat(NOTIFICATION_SUMMARY_BYTES),
            frame.suffix
        );
        let (replay, _) =
            replay_tool_completion_presentation("call", "shell", "failed", &raw, None, &published)
                .unwrap();
        assert_eq!(replay, published);
        assert!(replay_tool_completion_presentation(
            "call", "other", "failed", &raw, None, &published,
        )
        .is_none());
    }

    #[test]
    fn result_text_and_provider_notice_avoid_double_escaping() {
        let raw = r#"if a < b && c > d { "&lt;" }"#;
        let (published, parts) = tool_completion_presentation(
            "call-1",
            "agent",
            "completed",
            raw,
            None,
            NOTIFICATION_SUMMARY_BYTES,
        );
        let meta = super::super::completion_metadata(&parts).unwrap();
        let answer = meta.result_text(&published).unwrap();
        assert_eq!(answer, raw);

        let rendered = meta.provider_notice(&serde_json::json!({ "answer": answer }));
        let body = rendered
            .strip_prefix("<tool-completion tool_call_id=\"call-1\" tool_name=\"agent\" status=\"completed\">\n")
            .unwrap()
            .strip_suffix("\n</tool-completion>")
            .unwrap();
        assert!(body.contains("a &lt; b &amp;&amp; c &gt; d"));
        assert!(!body.contains("a &amp;lt; b"));
        assert!(!body.contains("&amp;amp;&amp;amp;"));
        let decoded: serde_json::Value = serde_json::from_str(&unescape_xml_text(body)).unwrap();
        assert_eq!(decoded["answer"], raw);
    }
}
