use super::change_capture;
use std::fmt::Write as _;

use anyhow::{anyhow, Result};
use gents_loop::tool::Tool;
use gents_loop::tool::ToolDefinition;
use serde::Serialize;

use super::super::args::EditFileArgs;
use super::super::edit_match::{self, EditOutcome, EditRequest, MatchMode, Operation};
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
            description: "Edit an existing file under workspace/root by replacing unique old_text with new_text (tolerates whitespace/CRLF drift).".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string"
                    },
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
                    "operation": {
                        "type": "string",
                        "enum": ["replace", "insert_after", "insert_before", "delete"],
                        "default": "replace"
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
                "required": ["path", "old_text", "new_text"]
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
                    "{display} has changed since it was read (expected {expected}). Re-read it and rebuild the edit from its current content."
                )
                .into());
            }
        }

        let operation = match args.operation.as_deref() {
            None | Some("replace") => Operation::Replace,
            Some("insert_after") => Operation::InsertAfter,
            Some("insert_before") => Operation::InsertBefore,
            Some("delete") => Operation::Delete,
            Some(other) => {
                return Err(anyhow!(
                "unknown operation {other:?}; valid: replace, insert_after, insert_before, delete"
            )
                .into())
            }
        };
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
                "{display} is not valid UTF-8 (first invalid byte at offset {}); edit_file only edits UTF-8 text files",
                error.utf8_error().valid_up_to()
            )
        })?;
        let normalized = edit_match::normalize_content(&raw_text);
        let old_text = args.old_text.replace("\r\n", "\n");
        let new_text = args.new_text.replace("\r\n", "\n");
        let request = EditRequest {
            old_text: &old_text,
            new_text: &new_text,
            replace_all: args.replace_all,
            operation,
            match_mode,
        };

        match edit_match::decide(&normalized.text, &request) {
            EditOutcome::Applied {
                result,
                strategy,
                replacements,
                first_changed_line,
                diff,
            } => {
                let post_text =
                    edit_match::restore_content(&result, normalized.ending, normalized.had_bom);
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
                            .diagnostics_after_unlock(call, &path,
                                crate::native::lsp::MutationKind::Edit,
                            )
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
                        replace_all: args.replace_all,
                        dry_run: args.dry_run,
                        match_strategy: strategy.as_str(),
                        first_changed_line,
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
                let mut body = format!(
                    "edit_file: {verb} {} ({} replacement{}, strategy {})\n{}",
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
            EditOutcome::NotFound { closest } => {
                let mut message = format!("old_text was not found in {display}.");
                if let Some(c) = closest {
                    let _ = write!(
                        message,
                        "\nClosest match ({}% similar) at line {}:",
                        c.similarity_pct, c.line
                    );
                    if let Some((pattern_line, file_line)) = c.first_diff {
                        let _ = write!(
                            message,
                            "\n  your text: {pattern_line}\n  file has:  {file_line}"
                        );
                    }
                }
                message.push_str(
                    "\nRe-read the file and build old_text from its CURRENT content; do not retry the same call.",
                );
                Err(anyhow!(message).into())
            }
            EditOutcome::Ambiguous {
                strategy,
                count,
                previews,
            } => {
                let mut message = format!(
                    "old_text matches {count} locations in {display} (strategy {}):",
                    strategy.as_str()
                );
                for preview in previews {
                    let _ = write!(message, "\n  line {}: {}", preview.line, preview.text);
                }
                message.push_str(
                    "\nAdd surrounding context to make it unique, or set replace_all=true.",
                );
                Err(anyhow!(message).into())
            }
            EditOutcome::Noop { .. } => Err(anyhow!(
                "the edit would produce identical content in {display}; nothing was written. old_text and new_text are equivalent at the matched site."
            )
            .into()),
            EditOutcome::InvalidRegex { error } => Err(anyhow!(
                "match_mode=\"regex\": pattern failed to parse: {error}"
            )
            .into()),
        }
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
    replace_all: bool,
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
