use super::change_capture;
use std::fmt::Write as _;

use anyhow::{anyhow, Result};
use gents_loop::tool::Tool;
use gents_loop::tool::ToolDefinition;
use serde::Serialize;

use super::super::args::{EditArgs, EditFileArgs};
use super::super::edit_match::{self, BatchOutcome, EditMatch, EditRequest, MatchMode, Refusal};
use super::super::shared::{on_blocking, ToolContext, ToolError};
use super::{
    deny_workspace_file_writes, file_mutation_lock_for, merge_optional_notes, render_tool_output,
};
use crate::guided_failure::GuidedFailure;
use gents_loop::tool_call_lifecycle::FailureClass;
use gents_protocol::file_changes::content_hash;
use gents_protocol::tool_names::READ_FILE_TOOL_NAME;
use serde_json::json;

#[derive(Clone)]
pub(in crate::native) struct EditFileTool {
    context: ToolContext,
    writethrough: Option<crate::native::lsp::LspWritethrough>,
}

impl EditFileTool {
    pub(in crate::native) fn new(context: ToolContext) -> Self {
        Self {
            context,
            writethrough: None,
        }
    }

    pub(in crate::native) fn with_writethrough(
        mut self,
        writethrough: crate::native::lsp::LspWritethrough,
    ) -> Self {
        self.writethrough = Some(writethrough);
        self
    }
}

impl Tool for EditFileTool {
    const NAME: &'static str = gents_protocol::tool_names::EDIT_FILE_TOOL_NAME;

    type Error = ToolError;
    type Args = EditFileArgs;
    type Output = String;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        ToolDefinition {
            name: Self::NAME.to_string(),
            description: "Edit an existing file under workspace/root. Each edits[] old_text must match one unique place in the original file (tolerates whitespace/CRLF drift); edits must not overlap; all apply or none.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string"
                    },
                    "edits": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "properties": {
                                "old_text": {
                                    "type": "string",
                                    "description": "Text or regex."
                                },
                                "new_text": {
                                    "type": "string",
                                    "description": "Replacement (regex: $1..)."
                                },
                                "replace_all": {
                                    "type": "boolean",
                                    "default": false
                                }
                            },
                            "required": ["old_text", "new_text"]
                        }
                    },
                    "dry_run": {
                        "type": "boolean",
                        "default": false
                    },
                    "match_mode": {
                        "type": "string",
                        "enum": ["ladder", "regex"],
                        "default": "ladder",
                        "description": "ladder (tolerant) or regex."
                    },
                    "expected_content_hash": {
                        "type": "string",
                        "description": "content_hash guard."
                    },
                    "raw_json": {
                        "type": "boolean",
                        "default": false,
                        "description": "JSON."
                    }
                },
                "required": ["path", "edits"]
            }),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        call: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        let context = self.context.for_call(call);
        if !args.dry_run {
            deny_workspace_file_writes(call)?;
        }
        let path = context.locate_existing_file(&args.path)?.path();
        let display = context.display_path(&path);
        if args.edits.is_empty() {
            return Err(guided(&display, "edits must contain at least one edit"));
        }
        let consent = if args.dry_run {
            None
        } else {
            crate::plugin::approval::workspace::authorize_file_mutation(
                call,
                Self::NAME,
                &context.root(),
                &path,
                &args,
            )
            .await
            .map_err(|error| {
                ToolError::reported_failure(FailureClass::PolicyDenied, format!("{error:#}"))
            })?
        };
        let lock = file_mutation_lock_for(&path);
        let _guard = lock.lock().await;
        if let Some(consent) = consent {
            consent.validate().map_err(|error| {
                ToolError::reported_failure(FailureClass::PolicyDenied, format!("{error:#}"))
            })?;
        }
        let target = context.locate_existing_file(&args.path)?;
        if target.path() != path {
            return Err(anyhow!(
                "{display} changed while it was being opened; repeat the call to resolve it again"
            )
            .into());
        }
        let reading = target.clone();
        let raw = on_blocking(move || reading.read()).await?;
        let pre_edit_hash = content_hash(&raw);

        if let Some(expected) = &args.expected_content_hash {
            if expected != &pre_edit_hash {
                return Err(anyhow!(
                    "{display} has changed since it was read (expected {expected}). Re-read it and rebuild the edit from its current content."
                )
                .into());
            }
        }

        let match_mode = match_mode(args.match_mode.as_deref())?;

        // A lossy conversion followed by a full-file rewrite would silently
        // replace every invalid byte with U+FFFD.
        let raw_text = String::from_utf8(raw).map_err(|error| {
            anyhow!(
                "{display} is not valid UTF-8 (first invalid byte at offset {}); edit only edits UTF-8 text files",
                error.utf8_error().valid_up_to()
            )
        })?;
        let normalized = edit_match::normalize_content(&raw_text);
        let requests = args.edits;
        let content = normalized.text;
        let shown = display.clone();
        let Edited {
            result,
            edits,
            replacements,
            skipped_noops,
            diff,
        } = on_blocking(move || Ok(edit_batch(&content, &requests, match_mode, &shown)))
            .await?
            .map_err(|reason| guided(&display, reason))?;
        let post_text = edit_match::restore_content(&result, normalized.ending, normalized.had_bom);
        let post_edit_hash = content_hash(post_text.as_bytes());
        let mut edit_note = None;
        if !args.dry_run {
            let capture = change_capture::FileChangeCapture::start(call, &target).await;
            let mutation = async {
                let writing = target.clone();
                let content = post_text.clone().into_bytes();
                on_blocking(move || writing.write(&content)).await?;
                let reading = target.clone();
                let verify = on_blocking(move || reading.read()).await?;
                if verify != post_text.as_bytes() {
                    return Err(anyhow!(
                        "post-write verification failed for {display}: the bytes on disk do not match the edited content"
                    )
                    .into());
                }
                if let Some(writethrough) = &self.writethrough {
                    edit_note = writethrough
                        .after_mutation_under_lock(call, &path,
                            crate::native::lsp::MutationKind::Edit,
                        )
                        .await;
                }
                Ok::<_, ToolError>(())
            }
            .await;
            if let Some(capture) = capture {
                capture.finish().await;
            }
            mutation?;
            drop(_guard);
            if let Some(writethrough) = &self.writethrough {
                let diag = writethrough
                    .diagnostics_after_unlock(call, &path, crate::native::lsp::MutationKind::Edit)
                    .await;
                edit_note = merge_optional_notes(edit_note, diag);
            }
        }
        let output = EditFileOutput {
            metadata: EditFileMetadata {
                resolved_path: path.to_string_lossy().into_owned(),
                ok: true,
                status: "success",
                tool: Self::NAME,
                path: display,
                returned_count: replacements,
                total_count: Some(replacements),
                truncated: false,
                replacements_applied: replacements,
                dry_run: args.dry_run,
                edits,
                skipped_noops: skipped_noops.clone(),
                pre_edit_hash,
                post_edit_hash,
                bytes_written: if args.dry_run { 0 } else { post_text.len() },
            },
            diff,
        };
        let verb = if args.dry_run {
            "dry-run preview for"
        } else {
            "edited"
        };
        let edit_count = output.metadata.edits.len();
        let mut body = format!(
            "edit: {verb} {} ({} edit{}, {} replacement{})\n{}",
            output.metadata.path,
            edit_count,
            if edit_count != 1 { "s" } else { "" },
            replacements,
            if replacements != 1 { "s" } else { "" },
            output.diff,
        );
        if !skipped_noops.is_empty() {
            let labels = skipped_noops
                .iter()
                .map(|index| format!("edits[{index}]"))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = write!(
                body,
                "\nNote: skipped {} no-op edit{} ({labels} already matched target text).",
                skipped_noops.len(),
                if skipped_noops.len() != 1 { "s" } else { "" },
            );
        }
        if let Some(note) = edit_note.filter(|note| !note.is_empty()) {
            body.push('\n');
            body.push_str(&note);
        }
        Ok(render_tool_output(
            &output.metadata,
            body,
            &output,
            args.raw_json,
        )?)
    }

    fn into_dyn_error(error: Self::Error) -> gents_loop::tool::ToolError {
        error.into_dispatch_error()
    }
}

#[derive(Serialize)]
struct EditFileMetadata {
    ok: bool,
    status: &'static str,
    tool: &'static str,
    path: String,
    resolved_path: String,
    returned_count: usize,
    total_count: Option<usize>,
    truncated: bool,
    replacements_applied: usize,
    dry_run: bool,
    edits: Vec<EditSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    skipped_noops: Vec<usize>,
    pre_edit_hash: String,
    post_edit_hash: String,
    bytes_written: usize,
}

#[derive(Serialize)]
struct EditFileOutput {
    #[serde(flatten)]
    metadata: EditFileMetadata,
    diff: String,
}

#[derive(Serialize)]
struct EditSummary {
    strategy: &'static str,
    replacements: usize,
    first_changed_line: usize,
}

pub(super) struct Edited {
    result: String,
    edits: Vec<EditSummary>,
    replacements: usize,
    skipped_noops: Vec<usize>,
    pub(super) diff: String,
}

pub(super) fn match_mode(named: Option<&str>) -> Result<MatchMode> {
    match named {
        None | Some("ladder") => Ok(MatchMode::Ladder),
        Some("regex") => Ok(MatchMode::Regex),
        Some(other) => Err(anyhow!(
            "unknown match_mode {other:?}; valid: ladder, regex"
        )),
    }
}

pub(super) fn edit_batch(
    content: &str,
    requests: &[EditArgs],
    match_mode: MatchMode,
    display: &str,
) -> Result<Edited, String> {
    let matches: Vec<EditMatch> = requests
        .iter()
        .map(|edit| {
            let old_text = edit.old_text.replace("\r\n", "\n");
            let new_text = edit.new_text.replace("\r\n", "\n");
            let request = EditRequest {
                old_text: &old_text,
                new_text: &new_text,
                replace_all: edit.replace_all,
                match_mode,
            };
            edit_match::match_edit(content, &request)
        })
        .collect();
    let (result, skipped_noops) = match edit_match::decide_batch(content, &matches) {
        BatchOutcome::Applied {
            result,
            skipped_noops,
        } => (result, skipped_noops),
        BatchOutcome::Refused { refusals } => {
            return Err(refusal_reason(content, display, &matches, &refusals));
        }
    };
    let mut edits = Vec::new();
    let mut splices = Vec::new();
    for (index, edit) in matches.iter().enumerate() {
        if skipped_noops.contains(&index) {
            continue;
        }
        if let EditMatch::Matched {
            strategy,
            splices: own,
        } = edit
        {
            edits.push(EditSummary {
                strategy: strategy.as_str(),
                replacements: own.len(),
                first_changed_line: edit_match::first_changed_line(content, own),
            });
            splices.extend(own);
        }
    }
    let diff = edit_match::render_diff(content, &result, &splices);
    Ok(Edited {
        result,
        edits,
        replacements: splices.len(),
        skipped_noops,
        diff,
    })
}

fn guided(display: &str, reason: impl Into<String>) -> ToolError {
    let failure = GuidedFailure::new(READ_FILE_TOOL_NAME, reason, json!({"path": display}));
    ToolError::reported_failure(FailureClass::ToolReturnedError, failure.to_string())
}

fn refusal_reason(
    content: &str,
    display: &str,
    matches: &[EditMatch],
    refusals: &[Refusal],
) -> String {
    let mut named = Vec::new();
    let mut details = String::new();
    for refusal in refusals {
        match *refusal {
            Refusal::Failed { index } | Refusal::Noop { index } => {
                named.push(index);
                let _ = write!(details, "\nedits[{index}]: ");
                describe_edit(&mut details, &matches[index]);
            }
            Refusal::Overlap { first, second } => {
                named.extend([first, second]);
                let _ = write!(
                    details,
                    "\nedits[{first}] and edits[{second}] overlap{}; merge them into one edit or narrow one of them.",
                    overlap_location(content, &matches[first], &matches[second])
                );
            }
            Refusal::Unchanged => {
                return format!(
                    "the edits together leave {display} unchanged; nothing was written"
                );
            }
        }
    }
    named.sort_unstable();
    named.dedup();
    format!(
        "edit refused {} of {} edit{} in {display}; nothing was written.{details}\nResend the whole call with those edits rebuilt from the current content",
        named.len(),
        matches.len(),
        if matches.len() != 1 { "s" } else { "" }
    )
}

fn describe_edit(out: &mut String, edit: &EditMatch) {
    match edit {
        EditMatch::Matched { .. } => out.push_str("replaces text with identical text."),
        EditMatch::NotFound { closest } => {
            out.push_str("old_text was not found.");
            if let Some(c) = closest {
                let _ = write!(
                    out,
                    " Closest match ({}% similar) at line {}:",
                    c.similarity_pct, c.line
                );
                if let Some((pattern_line, file_line)) = &c.first_diff {
                    let _ = write!(
                        out,
                        "\n  your text: {pattern_line}\n  file has:  {file_line}"
                    );
                }
            }
        }
        EditMatch::Ambiguous {
            strategy,
            count,
            previews,
        } => {
            let _ = write!(
                out,
                "old_text matches {count} locations (strategy {}):",
                strategy.as_str()
            );
            for preview in previews {
                let _ = write!(out, "\n  line {}: {}", preview.line, preview.text);
            }
            out.push_str("\n  Add surrounding context to make it unique, or set replace_all.");
        }
        EditMatch::InvalidRegex { error } => {
            let _ = write!(out, "regex failed to parse: {error}.");
        }
    }
}

fn overlap_location(content: &str, first: &EditMatch, second: &EditMatch) -> String {
    let (EditMatch::Matched { splices: a, .. }, EditMatch::Matched { splices: b, .. }) =
        (first, second)
    else {
        return String::new();
    };
    let Some((x, y)) = a.iter().find_map(|x| {
        b.iter()
            .find(|y| edit_match::conflicts(x, y))
            .map(|y| (x, y))
    }) else {
        return String::new();
    };
    let start = x.start.min(y.start);
    let span = &content[start..x.end.max(y.end)];
    let inner = span.strip_prefix('\n').unwrap_or(span);
    let from = 1 + content[..start].matches('\n').count() + span.len() - inner.len();
    let to = from
        + inner
            .strip_suffix('\n')
            .unwrap_or(inner)
            .matches('\n')
            .count();
    if from == to {
        format!(" at line {from}")
    } else {
        format!(" at lines {from}-{to}")
    }
}
