//! What a reduction holds besides the model's summary: the sections a running
//! request needs to go on, and the digest used when no summary fits, built
//! without a model call. Lean `Compaction.Ladder`.

use std::borrow::Cow;
use std::fmt::Write;

use gents_protocol::message::{
    AssistantContent, Document, DocumentSourceKind, Message, ToolCall, ToolResultContent,
    UserContent,
};

use super::history::{floor_char_boundary, output_recovery, tool_call_key, tool_result_key};

const ORIGINAL_TASK_HEADING: &str = "## Original task";
const WHERE_YOU_ARE: &str = "## Where you are\n\nYou are in the middle of a request.";
const DIGEST_HEAD: &str =
    "Earlier history of this conversation, shortened without a model summary to fit the context window.";

/// What the ladder settled on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LadderChoice<T> {
    Summary,
    Rung { index: usize, size: usize, value: T },
}

/// Lean `Compaction.Ladder.choose`. `summary` is the size of the model's
/// summary, `None` when there is none. `rungs` yields each rung's size and
/// content, most detailed first, and is read only as far as needed. `None` when
/// the summary is over `hard` and there is no rung.
pub fn choose_reduction<T, E>(
    summary: Option<usize>,
    target: usize,
    hard: usize,
    rungs: impl IntoIterator<Item = Result<(usize, T), E>>,
) -> Result<Option<LadderChoice<T>>, E> {
    if summary.is_some_and(|size| size <= hard) {
        return Ok(Some(LadderChoice::Summary));
    }
    let mut within_hard = None;
    let mut smallest = None;
    for (index, rung) in rungs.into_iter().enumerate() {
        let (size, value) = rung?;
        let choice = LadderChoice::Rung { index, size, value };
        if size <= target {
            return Ok(Some(choice));
        }
        if size <= hard && within_hard.is_none() {
            within_hard = Some(choice);
        } else {
            smallest = Some(choice);
        }
    }
    Ok(within_hard.or(smallest))
}

/// How much of the history a rendering keeps, in bytes per item.
#[derive(Clone, Copy, Debug)]
pub(super) struct Detail {
    prior: usize,
    said: usize,
    earlier_results: usize,
    latest_results: usize,
    /// The newest steps kept.
    steps: usize,
}

/// The caps the latest round's results are fitted with under a model summary.
pub(super) const LATEST_RESULT_CAPS: [usize; 8] =
    [usize::MAX, 32_000, 16_000, 8_000, 4_000, 1_000, 200, 0];

/// Results no longer than this are kept whole: a marker would not be shorter.
const KEPT_WHOLE_BYTES: usize = 200;
const ARGUMENT_BYTES: usize = 200;

/// The ladder's rungs over a history of `steps` steps, most detailed first; the
/// last holds no history at all.
pub(super) fn detail_ladder(steps: usize) -> impl Iterator<Item = Detail> {
    let detail = |prior, said, earlier_results, latest_results, steps| Detail {
        prior,
        said,
        earlier_results,
        latest_results,
        steps,
    };
    let full = usize::MAX;
    let shrinking = [
        detail(full, full, full, full, steps),
        detail(full, 8_000, 16_000, 32_000, steps),
        detail(full, 4_000, 4_000, 16_000, steps),
        detail(16_000, 2_000, 1_000, 8_000, steps),
        detail(16_000, 1_000, 0, 8_000, steps),
    ];
    let fewer_steps = std::iter::successors(Some(steps / 2), |kept| Some(kept / 2))
        .take_while(|kept| *kept > 1)
        .map(move |kept| detail(16_000, 1_000, 0, 8_000, kept));
    let last_step = [
        detail(16_000, 1_000, 0, 8_000, 1),
        detail(4_000, 1_000, 0, 4_000, 1),
        detail(0, 500, 0, 1_000, 1),
        detail(0, 200, 0, 200, 1),
        detail(0, 0, 0, 0, 1),
        detail(0, 0, 0, 0, 0),
    ];
    shrinking.into_iter().chain(fewer_steps).chain(last_step)
}

struct Call<'a> {
    call: &'a ToolCall,
    result: Option<String>,
}

enum Step<'a> {
    Said { speaker: &'static str, text: String },
    Round { text: String, calls: Vec<Call<'a>> },
}

/// The history a reduction compacts, as the steps a digest keeps or drops.
/// Reasoning is left out: no later request may carry it.
pub(super) struct Digest<'a> {
    prior: Vec<&'a str>,
    steps: Vec<Step<'a>>,
}

/// An earlier checkpoint's text without the sections this one states anew.
/// They are the last thing in it: a tool output may hold the same heading.
fn carried_over(checkpoint: &str) -> &str {
    let end = checkpoint.rfind(WHERE_YOU_ARE).unwrap_or(checkpoint.len());
    checkpoint[..end].trim_end()
}

/// `task` in words, unless a retained message already holds it.
pub(super) fn restated_task(task: Option<&Message>, retained: &[Message]) -> Option<String> {
    let Some(Message::User { content }) = task else {
        return None;
    };
    let prose = content.iter().find_map(|part| match part {
        UserContent::Text(text) if !text.text.is_empty() => Some(text.text.as_str()),
        _ => None,
    });
    // A message time stamp precedes the prose of a retained prompt.
    let held = retained.iter().any(|message| {
        let Message::User { content: held } = message else {
            return false;
        };
        held == content
            || prose.is_some_and(|prose| {
                held.iter().any(
                    |part| matches!(part, UserContent::Text(text) if text.text.ends_with(prose)),
                )
            })
    });
    if held {
        return None;
    }
    let parts = content
        .iter()
        .map(|part| match part {
            UserContent::Text(text) => text.text.as_str(),
            UserContent::Document(Document {
                data: DocumentSourceKind::String(data),
                ..
            }) => data,
            _ => "[attachment not repeated here]",
        })
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

fn result_text(content: &[ToolResultContent]) -> String {
    let mut text = String::new();
    for part in content {
        if !text.is_empty() {
            text.push('\n');
        }
        match part {
            ToolResultContent::Text(part) => text.push_str(&part.text),
            ToolResultContent::Image(_) => text.push_str("[image]"),
        }
    }
    text
}

impl<'a> Digest<'a> {
    pub(super) fn of(messages: &'a [Message], prior_checkpoint: Option<&'a str>) -> Self {
        let mut prior: Vec<&str> = prior_checkpoint.map(carried_over).into_iter().collect();
        let mut steps: Vec<Step<'a>> = Vec::new();
        for message in messages {
            // The summarizer reads no runtime context either.
            if crate::loop_stream::is_request_context_message(message) {
                continue;
            }
            match message {
                Message::User { content } => {
                    let mut said = String::new();
                    for item in content {
                        match item {
                            UserContent::ToolResult(result) => {
                                let key = tool_result_key(result);
                                if let Some(Step::Round { calls, .. }) = steps
                                    .iter_mut()
                                    .rev()
                                    .find(|step| matches!(step, Step::Round { .. }))
                                {
                                    if let Some(call) = calls
                                        .iter_mut()
                                        .find(|call| tool_call_key(call.call) == key)
                                    {
                                        call.result = Some(result_text(&result.content));
                                    }
                                }
                            }
                            UserContent::Text(text) => {
                                match crate::prompt::compaction_summary_body(&text.text) {
                                    Some(checkpoint) => prior.push(carried_over(checkpoint)),
                                    None => said.push_str(&text.text),
                                }
                            }
                            _ => said.push_str("[attachment]"),
                        }
                    }
                    if !said.is_empty() {
                        steps.push(Step::Said {
                            speaker: "user",
                            text: said,
                        });
                    }
                }
                Message::Assistant { content, .. } => {
                    let mut text = String::new();
                    let mut calls = Vec::new();
                    for item in content {
                        match item {
                            AssistantContent::Text(part) => text.push_str(&part.text),
                            AssistantContent::ToolCall(call) => {
                                calls.push(Call { call, result: None });
                            }
                            AssistantContent::Reasoning(_) | AssistantContent::Image(_) => {}
                        }
                    }
                    if !calls.is_empty() {
                        steps.push(Step::Round { text, calls });
                    } else if !text.is_empty() {
                        steps.push(Step::Said {
                            speaker: "assistant",
                            text,
                        });
                    }
                }
                Message::System { content } => steps.push(Step::Said {
                    speaker: "system",
                    text: content.clone(),
                }),
            }
        }
        Self { prior, steps }
    }

    pub(super) fn step_count(&self) -> usize {
        self.steps.len()
    }

    /// The newest step's calls and results, when it is a tool round.
    pub(super) fn latest_round(&self, cap: usize) -> Option<String> {
        let step @ Step::Round { .. } = self.steps.last()? else {
            return None;
        };
        let mut out = String::new();
        render_step(&mut out, step, usize::MAX, cap);
        Some(out)
    }

    fn history(&self, detail: Detail) -> String {
        let mut out = String::from(DIGEST_HEAD);
        if detail.prior > 0 {
            for checkpoint in &self.prior {
                out.push_str("\n\n");
                out.push_str(&clipped_ends(checkpoint, detail.prior));
            }
        }
        let dropped = self.steps.len().saturating_sub(detail.steps);
        if dropped > 0 {
            let _ = write!(out, "\n\n[{dropped} earlier steps left out]");
        }
        for (index, step) in self.steps.iter().enumerate().skip(dropped) {
            out.push_str("\n\n");
            let results = if index + 1 == self.steps.len() {
                detail.latest_results
            } else {
                detail.earlier_results
            };
            render_step(&mut out, step, detail.said, results);
        }
        out
    }

    /// The digest at `detail`. A `task` to restate means it interrupts the
    /// request working on it.
    pub(super) fn render(&self, detail: Detail, task: Option<&str>) -> String {
        let history = self.history(detail);
        match task {
            Some(_) => format!("{history}\n\n{}", running_request_sections(None, task)),
            None => history,
        }
    }
}

/// What follows a summary in a request that is still running: the calls that
/// just ran, where the model stands, and the request it is working on.
pub(super) fn running_request_sections(latest_round: Option<String>, task: Option<&str>) -> String {
    let mut out = String::new();
    if let Some(round) = latest_round {
        let _ = write!(out, "## Latest tool results\n\n{round}\n\n");
    }
    let _ = write!(
        out,
        "{WHERE_YOU_ARE} The tool calls above already ran and these are their results: \
continue from them, and run one again only for output that was cut."
    );
    if let Some(task) = task {
        let _ = write!(out, "\n\n{ORIGINAL_TASK_HEADING}\n\n{task}");
    }
    out
}

fn clipped(text: &str, cap: usize) -> Cow<'_, str> {
    if text.len() <= cap {
        return Cow::Borrowed(text);
    }
    let kept = floor_char_boundary(text, cap);
    Cow::Owned(format!(
        "{}… [{} bytes cut]",
        &text[..kept],
        text.len() - kept
    ))
}

/// Keeps both ends of an earlier checkpoint: it states its goal first and its
/// latest work last.
fn clipped_ends(text: &str, cap: usize) -> Cow<'_, str> {
    if text.len() <= cap {
        return Cow::Borrowed(text);
    }
    let head = floor_char_boundary(text, cap / 4);
    let mut tail = text.len() - (cap - cap / 4);
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    Cow::Owned(format!(
        "{}… [{} bytes cut] …{}",
        &text[..head],
        tail - head,
        &text[tail..]
    ))
}

fn render_step(out: &mut String, step: &Step<'_>, said: usize, results: usize) {
    match step {
        Step::Said { speaker, text } => {
            let _ = write!(out, "[{speaker}] {}", clipped(text, said));
        }
        Step::Round { text, calls } => {
            if !text.is_empty() {
                let _ = writeln!(out, "[assistant] {}", clipped(text, said));
            }
            for (index, Call { call, result }) in calls.iter().enumerate() {
                if index > 0 {
                    out.push('\n');
                }
                let arguments = call.function.arguments.to_string();
                let _ = writeln!(
                    out,
                    "[call {}] {} {}",
                    tool_call_key(call),
                    call.function.name,
                    clipped(&arguments, ARGUMENT_BYTES),
                );
                let Some(result) = result else {
                    out.push_str("[no result]");
                    continue;
                };
                if result.len() <= results.max(KEPT_WHOLE_BYTES) {
                    out.push_str(result);
                } else if results == 0 {
                    let _ = write!(
                        out,
                        "[output left out: {} bytes; read it again with {}]",
                        result.len(),
                        output_recovery(call),
                    );
                } else {
                    let kept = floor_char_boundary(result, results);
                    let _ = write!(
                        out,
                        "{}\n[output truncated: {kept} of {} bytes shown; read the rest with {}]",
                        &result[..kept],
                        result.len(),
                        output_recovery(call),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choose_reduction_matches_the_lean_model() {
        gents_lean_vocab::families::contracts_reduction_ladder::replay(|case| {
            let number = |value: u64| usize::try_from(value).expect("size fits");
            let choice = choose_reduction(
                case.summary.map(number),
                number(case.target),
                number(case.hard),
                case.rungs
                    .iter()
                    .map(|size| Ok::<_, std::convert::Infallible>((number(*size), ()))),
            )
            .unwrap_or_else(|never| match never {})
            .expect("modeled ladders have a rung");
            match choice {
                LadderChoice::Summary => None,
                LadderChoice::Rung { index, .. } => Some(u64::try_from(index).expect("index fits")),
            }
        });
    }
}
