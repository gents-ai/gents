use super::change_capture;
use std::fmt::Write as _;

use anyhow::{anyhow, Result};
use gents_loop::tool::Tool;
use gents_loop::tool::ToolDefinition;
use serde::Serialize;

use super::super::args::EditFileArgs;
use super::super::edit_match::{self, BatchFailure, EditFailure, MatchMode, Rejection};
use super::super::shared::{on_blocking, ToolContext, ToolError};
use super::{
    deny_workspace_file_writes, file_mutation_lock_for, merge_optional_notes, render_tool_output,
};
use gents_loop::tool_call_lifecycle::FailureClass;
use gents_session::file_contents::content_hash;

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
            description: "Replace text in one existing file. All edits match the original text and apply together. Overlapping edits are refused.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "edits": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "properties": {
                                "old_text": {"type": "string", "description": "Unique text or regex."},
                                "new_text": {"type": "string", "description": "Replacement (regex: $1..)."},
                                "replace_all": {"type": "boolean"}
                            },
                            "required": ["old_text", "new_text"],
                            "additionalProperties": false
                        }
                    },
                    "dry_run": {"type": "boolean"},
                    "match_mode": {"type": "string", "enum": ["ladder", "regex"], "default": "ladder"},
                    "expected_content_hash": {"type": "string", "description": "content_hash from read."},
                    "raw_json": {"type": "boolean"}
                },
                "required": ["path", "edits"],
                "additionalProperties": false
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
        let display = context.display_path(&path);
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
                    "{display} has changed since it was read (expected {expected}). Call read and rebuild the edits from the current content."
                )
                .into());
            }
        }

        let match_mode = match args.match_mode.as_deref() {
            None | Some("ladder") => MatchMode::Ladder,
            Some("regex") => MatchMode::Regex,
            Some(other) => {
                return Err(anyhow!("unknown match_mode {other:?}; valid: ladder, regex").into());
            }
        };

        // A lossy conversion followed by a full-file rewrite would silently
        // replace every invalid byte with U+FFFD.
        let raw_text = String::from_utf8(raw).map_err(|error| {
            anyhow!(
                "{display} is not valid UTF-8 (first invalid byte at offset {}); edit only edits UTF-8 text files",
                error.utf8_error().valid_up_to()
            )
        })?;
        let applied = tokio::task::spawn_blocking(move || {
            edit_match::decide_batch(&raw_text, &args.edits, match_mode)
        })
        .await
        .map_err(anyhow::Error::from)?
        .map_err(|failure| anyhow!(describe_failure(&display, failure)))?;
        let replacements = applied.replacements;
        let post_text = applied.result;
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
                match_strategy: applied
                    .strategy
                    .map_or("mixed", |strategy| strategy.as_str()),
                first_changed_line: applied.first_changed_line,
                pre_edit_hash,
                post_edit_hash,
                bytes_written: if args.dry_run { 0 } else { post_text.len() },
            },
            diff: applied.diff,
        };
        let verb = if args.dry_run {
            "dry-run preview for"
        } else {
            "edited"
        };
        let mut body = format!(
            "edit: {verb} {} ({} replacement{}, strategy {})\n{}",
            output.metadata.path,
            replacements,
            if replacements != 1 { "s" } else { "" },
            output.metadata.match_strategy,
            output.diff,
        );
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

fn describe_failure(path: &str, failure: BatchFailure) -> String {
    let mut message = format!("No edits applied to {path}.");
    match failure {
        BatchFailure::Empty => {
            let _ = write!(message, "\n{failure}");
        }
        BatchFailure::Edits(failures) => {
            for (index, rejection) in failures {
                let _ = write!(message, "\nedits[{index}]: ");
                match rejection {
                    Rejection::Overlap(others) => {
                        let conflicts = others
                            .iter()
                            .map(|other| format!("edits[{other}]"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let _ = write!(message, "overlaps {conflicts}");
                    }
                    Rejection::Match(failure) => describe_match_failure(&mut message, failure),
                }
            }
        }
    }
    message.push_str("\nCall read for the current file before rebuilding the edits.");
    message
}

fn describe_match_failure(message: &mut String, failure: EditFailure) {
    let _ = write!(message, "{failure}");
    match failure {
        EditFailure::NotFound {
            closest: Some(closest),
        } => {
            let _ = write!(
                message,
                "\n  Closest match ({}% similar) at line {}:",
                closest.similarity_pct, closest.line
            );
            if let Some((pattern, file)) = closest.first_diff {
                let _ = write!(message, "\n  your text: {pattern}\n  file has:  {file}");
            }
        }
        EditFailure::Ambiguous { previews, .. } => {
            for preview in previews {
                let _ = write!(message, "\n  line {}: {}", preview.line, preview.text);
            }
            message.push_str("\n  Add surrounding context or set replace_all=true for this edit.");
        }
        _ => {}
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
    match_strategy: &'static str,
    first_changed_line: usize,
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
