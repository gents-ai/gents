use super::change_capture;

use anyhow::{anyhow, Result};
use gents_loop::tool::Tool;
use gents_loop::tool::ToolDefinition;
use serde::Serialize;

use super::super::args::WriteFileArgs;
use super::super::shared::{on_blocking, ToolContext, ToolError};
use super::{
    deny_workspace_file_writes, file_mutation_lock_for, merge_optional_notes, render_tool_output,
};
use gents_fs_runner::beneath::{Intent, Located};
use gents_loop::tool_call_lifecycle::FailureClass;
use gents_protocol::file_changes::content_hash;

/// Stale-content guard for write, checked under the per-path mutation
/// lock. No refusal discloses the current hash, so a retry cannot replace
/// changed content without re-reading.
async fn guard_existing_file_overwrite(
    target: &Located,
    display: &str,
    expected: Option<&str>,
    overwrite: bool,
) -> Result<(), ToolError> {
    if expected.is_some() && overwrite {
        return Err(anyhow!(
            "expected_content_hash and overwrite=true conflict: pass the hash to replace only the content you read, or overwrite=true to replace it regardless, not both."
        )
        .into());
    }
    if !target.exists() {
        if let Some(expected) = expected {
            return Err(anyhow!(
                "{display} has changed since it was read: expected {expected}, but the file no longer exists. Re-read the directory, or omit expected_content_hash to create a new file."
            )
            .into());
        }
        return Ok(());
    }
    if let Some(expected) = expected {
        let reading = target.clone();
        let current = content_hash(&on_blocking(move || reading.read()).await?);
        if expected != current {
            return Err(anyhow!(
                "{display} has changed since it was read (expected {expected}). Re-read it and rebuild the write from its current content."
            )
            .into());
        }
        return Ok(());
    }
    if overwrite {
        return Ok(());
    }
    Err(anyhow!(
        "{display} already exists and write will not replace it blindly. read it and pass its content_hash as expected_content_hash (write and edit results also report the latest hash), use edit for a targeted change, or set overwrite=true to replace it regardless of its current content."
    )
    .into())
}
#[derive(Clone)]
pub struct WriteFileTool {
    context: ToolContext,
    writethrough: Option<crate::native::lsp::LspWritethrough>,
}

impl WriteFileTool {
    pub fn new(context: ToolContext) -> Self {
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

impl Tool for WriteFileTool {
    const NAME: &'static str = gents_protocol::tool_names::WRITE_FILE_TOOL_NAME;

    type Error = ToolError;
    type Args = WriteFileArgs;
    type Output = String;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        ToolDefinition {
            name: Self::NAME.to_string(),
            description: "Write a full file under workspace/root (prefer edit for edits). Overwriting an existing file requires expected_content_hash or overwrite=true (not both).".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string"
                    },
                    "content": {
                        "type": "string",
                        "description": "Full text. Existing file contents are replaced only with expected_content_hash or overwrite=true."
                    },
                    "expected_content_hash": {
                        "type": "string",
                        "description": "content_hash guard from read."
                    },
                    "overwrite": {
                        "type": "boolean",
                        "default": false,
                        "description": "Replace without hash check."
                    },
                    "raw_json": {
                        "type": "boolean",
                        "default": false,
                        "description": "JSON."
                    }
                },
                "required": ["path", "content"]
            }),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        call: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        let context = self.context.for_call(call);
        deny_workspace_file_writes(call)?;
        let path = context.locate(&args.path, Intent::Create)?.path();
        let consent = crate::plugin::approval::workspace::authorize_file_mutation(
            call,
            Self::NAME,
            &context.root(),
            &path,
            &args,
        )
        .await
        .map_err(|error| {
            ToolError::reported_failure(FailureClass::PolicyDenied, format!("{error:#}"))
        })?;
        let lock = file_mutation_lock_for(&path);
        let _guard = lock.lock().await;
        if let Some(consent) = consent {
            consent.validate().map_err(|error| {
                ToolError::reported_failure(FailureClass::PolicyDenied, format!("{error:#}"))
            })?;
        }
        let target = context.locate(&args.path, Intent::Create)?;
        if target.path() != path {
            return Err(anyhow!(
                "{} changed while it was being opened; repeat the call to resolve it again",
                context.display_path(&path)
            )
            .into());
        }
        let created = !target.exists();
        guard_existing_file_overwrite(
            &target,
            &context.display_path(&path),
            args.expected_content_hash.as_deref(),
            args.overwrite,
        )
        .await?;
        let capture = change_capture::FileChangeCapture::start(call, &target).await;
        let mutation = async {
            let writing = target.clone();
            let content = args.content.clone().into_bytes();
            on_blocking(move || writing.write(&content)).await?;
            let mut bytes_written = args.content.len();
            let mut written_hash = content_hash(args.content.as_bytes());
            let mut note = None;
            if let Some(writethrough) = &self.writethrough {
                note = writethrough
                    .after_mutation_under_lock(call, &path, crate::native::lsp::MutationKind::Write)
                    .await;
                let reading = target.clone();
                if let Ok(bytes) = on_blocking(move || reading.read()).await {
                    bytes_written = bytes.len();
                    written_hash = content_hash(&bytes);
                }
            }
            Ok::<_, ToolError>((bytes_written, written_hash, note))
        }
        .await;
        if let Some(capture) = capture {
            capture.finish().await;
        }
        let (bytes_written, written_hash, mut note) = mutation?;
        drop(_guard);
        if let Some(writethrough) = &self.writethrough {
            let diag = writethrough
                .diagnostics_after_unlock(call, &path, crate::native::lsp::MutationKind::Write)
                .await;
            note = merge_optional_notes(note, diag);
        }

        let output = WriteFileOutput {
            metadata: WriteFileMetadata {
                resolved_path: path.to_string_lossy().into_owned(),
                ok: true,
                status: "success",
                tool: Self::NAME,
                path: context.display_path(&path),
                returned_count: 0,
                total_count: Some(0),
                truncated: false,
                bytes_written,
                created,
                content_hash: written_hash,
            },
        };

        let mut body = format!(
            "write: wrote {} bytes to {}",
            output.metadata.bytes_written, output.metadata.path
        );
        if let Some(note) = note.filter(|note| !note.is_empty()) {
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
struct WriteFileMetadata {
    ok: bool,
    status: &'static str,
    tool: &'static str,
    path: String,
    resolved_path: String,
    returned_count: usize,
    total_count: Option<usize>,
    truncated: bool,
    bytes_written: usize,
    created: bool,
    content_hash: String,
}

#[derive(Serialize)]
struct WriteFileOutput {
    #[serde(flatten)]
    metadata: WriteFileMetadata,
}
