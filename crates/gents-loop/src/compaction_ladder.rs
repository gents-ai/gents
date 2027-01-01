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
use super::reduction::ReductionOptions;

const CONTEXT_HEADING: &str = "## Request context";
const ORIGINAL_TASK_HEADING: &str = "## Original task";
const LATER_HEADING: &str = "## Later instructions\n\nSent after the original task, oldest \
first. Where one differs from the task or an earlier one, follow the later one.";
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
/// summary, `None` when there is none. `roomy` leaves headroom under `hard`.
/// `rungs` yields each rung's size and content, most detailed first, and is read
/// only as far as needed. `None` when the summary is over `hard` and there is no
/// rung.
pub fn choose_reduction<T, E>(
    summary: Option<usize>,
    target: usize,
    roomy: usize,
    hard: usize,
    rungs: impl IntoIterator<Item = Result<(usize, T), E>>,
) -> Result<Option<LadderChoice<T>>, E> {
    if summary.is_some_and(|size| size <= roomy) {
        return Ok(Some(LadderChoice::Summary));
    }
    let mut within_roomy = None;
    let mut within_hard = None;
    let mut smallest = None;
    for (index, rung) in rungs.into_iter().enumerate() {
        let (size, value) = rung?;
        let choice = LadderChoice::Rung { index, size, value };
        if size <= target {
            return Ok(Some(choice));
        }
        if size <= roomy && within_roomy.is_none() {
            within_roomy = Some(choice);
        } else if size <= hard && within_hard.is_none() {
            within_hard = Some(choice);
        } else {
            smallest = Some(choice);
        }
    }
    let summary = summary
        .is_some_and(|size| size <= hard)
        .then_some(LadderChoice::Summary);
    Ok(within_roomy.or(summary).or(within_hard).or(smallest))
}

/// How much of the history a rendering keeps, in bytes per item.
#[derive(Clone, Copy, Debug)]
pub(super) struct Detail {
    prior: usize,
    said: usize,
    earlier_results: usize,
    latest_results: usize,
    /// What the request context is cut to.
    context: usize,
    /// What the later instructions are cut to.
    later: usize,
    /// The newest steps kept.
    steps: usize,
}

/// The caps the latest round's results are fitted with under a model summary.
pub(super) const LATEST_RESULT_CAPS: [usize; 8] =
    [usize::MAX, 32_000, 16_000, 8_000, 4_000, 1_000, 200, 0];

/// Results no longer than this are kept whole: a marker would not be shorter.
const KEPT_WHOLE_BYTES: usize = 200;
const ARGUMENT_BYTES: usize = 200;
/// What the later instructions are cut to once nothing else is left to cut: a
/// checkpoint states them whole whenever one that does can fit.
const LATER_CAPS: [usize; 5] = [16_000, 4_000, 1_000, 200, 0];

/// The ladder's rungs over a history of `steps` steps, most detailed first; the
/// last holds no history at all.
pub(super) fn detail_ladder(steps: usize) -> impl Iterator<Item = Detail> {
    let detail = |prior, said, earlier_results, latest_results, context, steps| Detail {
        prior,
        said,
        earlier_results,
        latest_results,
        context,
        later: usize::MAX,
        steps,
    };
    let full = usize::MAX;
    let shrinking = [
        detail(full, full, full, full, full, steps),
        detail(full, 8_000, 16_000, 32_000, 64_000, steps),
        detail(full, 4_000, 4_000, 16_000, 32_000, steps),
        detail(16_000, 2_000, 1_000, 8_000, 32_000, steps),
        detail(16_000, 1_000, 0, 8_000, 32_000, steps),
    ];
    let fewer_steps = std::iter::successors(Some(steps / 2), |kept| Some(kept / 2))
        .take_while(|kept| *kept > 1)
        .map(move |kept| detail(16_000, 1_000, 0, 8_000, 32_000, kept));
    let last_step = [
        detail(16_000, 1_000, 0, 8_000, 32_000, 1),
        detail(4_000, 1_000, 0, 4_000, 16_000, 1),
        detail(0, 500, 0, 1_000, 4_000, 1),
        detail(0, 200, 0, 200, 1_000, 1),
        detail(0, 0, 0, 0, 200, 1),
        detail(0, 0, 0, 0, 0, 0),
    ];
    shrinking.into_iter().chain(fewer_steps).chain(last_step)
}

/// The rungs below [`detail_ladder`]'s: no history, and the later instructions
/// cut.
pub(super) fn cut_instruction_ladder() -> impl Iterator<Item = Detail> {
    LATER_CAPS.into_iter().map(|later| Detail {
        prior: 0,
        said: 0,
        earlier_results: 0,
        latest_results: 0,
        context: 0,
        later,
        steps: 0,
    })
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

/// The running request's own words that a reduction replaces.
pub(super) struct Restated {
    context: Option<String>,
    task: Option<String>,
    later: Vec<String>,
}

impl Restated {
    pub(super) fn of(options: &ReductionOptions, retained: &[Message]) -> Self {
        let replaced = |message: &Message| {
            if held(message, retained) {
                None
            } else {
                words(message)
            }
        };
        let mut instructions = options.instructions.iter();
        Self {
            context: options.request_context.as_ref().and_then(replaced),
            task: instructions.next().and_then(replaced),
            later: instructions.filter_map(replaced).collect(),
        }
    }

    /// Whether the reduction interrupts the request working on these words.
    fn interrupts(&self) -> bool {
        self.task.is_some() || !self.later.is_empty()
    }

    /// What follows a summary or a digest: for a request it interrupts
    /// (`mid_request`), the calls that just ran and where the model stands, then
    /// the words replaced. The task is stated whole, the context cut to
    /// `context_cap` bytes and the later instructions to `later_cap`, the newest
    /// first served.
    pub(super) fn sections(
        &self,
        mid_request: bool,
        latest_round: Option<String>,
        context_cap: usize,
        later_cap: usize,
    ) -> String {
        let mut out = String::new();
        if let Some(round) = latest_round {
            let _ = write!(out, "## Latest tool results\n\n{round}\n\n");
        }
        if mid_request {
            let _ = write!(
                out,
                "{WHERE_YOU_ARE} The tool calls so far already ran: continue from their results, \
and run one again only for output that was cut.\n\n"
            );
        }
        if let Some(context) = &self.context {
            let _ = write!(
                out,
                "{CONTEXT_HEADING}\n\n{}\n\n",
                clipped_ends(context, context_cap)
            );
        }
        if let Some(task) = &self.task {
            let _ = write!(out, "{ORIGINAL_TASK_HEADING}\n\n{task}\n\n");
        }
        if !self.later.is_empty() {
            let mut room = later_cap;
            let mut shown = Vec::new();
            for instruction in self.later.iter().rev() {
                if room == 0 {
                    break;
                }
                shown.push(clipped_ends(instruction, room));
                room = room.saturating_sub(instruction.len());
            }
            let _ = write!(out, "{LATER_HEADING}\n\n");
            let left_out = self.later.len() - shown.len();
            if left_out > 0 {
                let _ = write!(
                    out,
                    "[{left_out} of them left out for lack of room, the oldest first: they may \
have changed the task, so check before acting on it]\n\n"
                );
            }
            for (index, instruction) in shown.iter().rev().enumerate() {
                let _ = write!(out, "### {}\n\n{instruction}\n\n", left_out + index + 1);
            }
        }
        out.truncate(out.trim_end().len());
        out
    }
}

/// Whether a retained message already holds all of `message`.
fn held(message: &Message, retained: &[Message]) -> bool {
    let Message::User { content } = message else {
        return false;
    };
    retained
        .iter()
        .any(|message| matches!(message, Message::User { content: held } if sent_as(content, held)))
}

/// Whether `held` is `said` as it is sent: unchanged, or timed, with the stamp
/// joined to its first part or standing before it
/// (`message_time::project_message`).
fn sent_as(said: &[UserContent], held: &[UserContent]) -> bool {
    let is_stamp = |text: &str| text.starts_with("[at: ") && text.ends_with("]\n");
    if said == held {
        return true;
    }
    match (said, held) {
        ([UserContent::Text(first), rest @ ..], [UserContent::Text(timed), held_rest @ ..])
            if rest == held_rest =>
        {
            timed.text.strip_suffix(&first.text).is_some_and(is_stamp)
        }
        (_, [UserContent::Text(stamp), held_rest @ ..]) => {
            is_stamp(&stamp.text) && said == held_rest
        }
        _ => false,
    }
}

fn words(message: &Message) -> Option<String> {
    let Message::User { content } = message else {
        return None;
    };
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
            // Stated again whole by `Restated`, not as a step.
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
        } else {
            let left_out = self.prior.iter().map(|text| text.len()).sum::<usize>();
            if left_out > 0 {
                let _ = write!(
                    out,
                    "\n\n[a summary of earlier work left out for lack of room: {left_out} bytes]"
                );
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

    /// The digest at `detail`, followed by the request's words it replaces.
    pub(super) fn render(&self, detail: Detail, restated: &Restated) -> String {
        let mut out = self.history(detail);
        let sections = restated.sections(restated.interrupts(), None, detail.context, detail.later);
        if !sections.is_empty() {
            out.push_str("\n\n");
            out.push_str(&sections);
        }
        out
    }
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
    use gents_protocol::message::Text;

    #[test]
    fn a_task_is_held_only_by_a_message_with_all_of_it() {
        let said = |parts: &[&str]| Message::User {
            content: parts
                .iter()
                .map(|text| {
                    UserContent::Text(Text {
                        text: (*text).to_owned(),
                    })
                })
                .collect(),
        };
        let task = said(&["ok", "Only touch the parser."]);
        let stamp = "[at: 2026-01-01T00:00:00Z]\n";
        let timed = format!("{stamp}ok");
        let options = ReductionOptions {
            instructions: vec![task.clone()],
            ..Default::default()
        };
        for (retained, restated) in [
            (said(&["ok"]), true),
            (said(&["looks ok", "Only touch the parser."]), true),
            (task.clone(), false),
            (said(&[&timed, "Only touch the parser."]), false),
            (said(&[stamp, "ok", "Only touch the parser."]), false),
        ] {
            let interrupts = Restated::of(&options, std::slice::from_ref(&retained)).interrupts();

            assert_eq!(interrupts, restated, "{retained:?}");
        }
    }

    #[test]
    fn a_checkpoint_left_out_of_a_digest_is_named() {
        let smallest = detail_ladder(0).last().expect("a smallest rung");

        let restated = Restated::of(&ReductionOptions::default(), &[]);
        let digest = Digest::of(&[], Some("EARLIER WORK")).render(smallest, &restated);

        assert!(digest.contains("earlier work left out"), "{digest}");
    }

    #[test]
    fn choose_reduction_matches_the_lean_model() {
        gents_lean_vocab::families::contracts_reduction_ladder::replay(|case| {
            let number = |value: u64| usize::try_from(value).expect("size fits");
            let choice = choose_reduction(
                case.summary.map(number),
                number(case.target),
                number(case.roomy),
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
