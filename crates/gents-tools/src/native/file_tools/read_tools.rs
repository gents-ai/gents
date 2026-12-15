use super::change_capture;
use anyhow::{anyhow, Result};
use gents_fs_runner::protocol::{
    GlobArgs as NativeGlobArgs, GrepArgs as NativeGrepArgs, ListFilesArgs as NativeListFilesArgs,
    NativeFsRunnerRequest,
};
use gents_loop::tool::Tool;
use gents_loop::tool::ToolDefinition;
use serde::Serialize;

use super::super::args::{GlobArgs, GrepArgs, ListFilesArgs, ReadFileArgs};
use super::super::native_runner::NativeFsRunner;
use super::super::shared::{cap_output, on_blocking, render_file_contents, ToolContext, ToolError};
use super::render_tool_output;
use gents_protocol::file_changes::content_hash;

#[derive(Clone)]
pub(in crate::native) struct ListFilesTool {
    native_runner: NativeFsRunner,
    default_max_entries: usize,
}

impl ListFilesTool {
    pub(in crate::native) fn new(context: ToolContext, default_max_entries: usize) -> Self {
        Self {
            native_runner: NativeFsRunner::new(&context),
            default_max_entries,
        }
    }
}

#[derive(Clone)]
pub struct ReadFileTool {
    context: ToolContext,
    default_max_chars: usize,
}

impl ReadFileTool {
    pub fn new(context: ToolContext, default_max_chars: usize) -> Self {
        Self {
            context,
            default_max_chars,
        }
    }
}

#[derive(Clone)]
pub(in crate::native) struct GlobTool {
    native_runner: NativeFsRunner,
    default_max_matches: usize,
}

impl GlobTool {
    pub(in crate::native) fn new(context: ToolContext, default_max_matches: usize) -> Self {
        Self {
            native_runner: NativeFsRunner::new(&context),
            default_max_matches,
        }
    }
}

#[derive(Clone)]
pub(in crate::native) struct GrepTool {
    native_runner: NativeFsRunner,
    default_max_matches: usize,
}

impl GrepTool {
    pub(in crate::native) fn new(context: ToolContext, default_max_matches: usize) -> Self {
        Self {
            native_runner: NativeFsRunner::new(&context),
            default_max_matches,
        }
    }
}

impl Tool for ListFilesTool {
    const NAME: &'static str = gents_protocol::tool_names::LIST_FILES_TOOL_NAME;

    type Error = ToolError;
    type Args = ListFilesArgs;
    type Output = String;

    fn footprint(
        &self,
        _args: &ListFilesArgs,
        _context: &gents_loop::tool::ToolCallEnvelope,
    ) -> gents_loop::tool::ToolFootprint {
        gents_loop::tool::ToolFootprint::Read
    }

    async fn definition(&self, prompt: String) -> ToolDefinition {
        self.definition_for(prompt, &gents_loop::tool::ToolCallEnvelope::default())
            .await
    }

    async fn definition_for(
        &self,
        _prompt: String,
        _call: &gents_loop::tool::ToolCallEnvelope,
    ) -> ToolDefinition {
        ToolDefinition {
            name: Self::NAME.to_string(),
            description: "List files under workspace/root; skips generated/.gitignore paths."
                .to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "default": "."
                    },
                    "recursive": {
                        "type": "boolean",
                        "default": false
                    },
                    "max_entries": {
                        "type": "integer",
                        "default": self.default_max_entries,
                        "minimum": 1,
                        "maximum": self.default_max_entries,
                        "description": "Max entries (capped by the tool)."
                    },
                    "raw_json": {
                        "type": "boolean",
                        "default": false,
                        "description": "JSON."
                    }
                }
            }),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        call: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        let output = self
            .native_runner
            .run(
                call,
                NativeFsRunnerRequest::ListFiles(NativeListFilesArgs {
                    path: args.path,
                    recursive: args.recursive,
                    max_entries: args
                        .max_entries
                        .unwrap_or(self.default_max_entries)
                        .clamp(1, self.default_max_entries.max(1)),
                    raw_json: args.raw_json,
                    max_entries_visited: None,
                    max_wall_ms: None,
                }),
                Self::NAME,
            )
            .await?;
        if args.raw_json {
            gents_session::session::output_render::render_json_text(output, &["entries", "matches"])
                .map_err(Into::into)
        } else {
            Ok(output)
        }
    }

    fn deferred_writes(
        &self,
        _output: &Self::Output,
    ) -> Option<gents_loop::live_output::DeferredToolWrites> {
        Some(change_capture::unchanged_output())
    }

    fn into_dyn_error(error: Self::Error) -> gents_loop::tool::ToolError {
        error.into_dispatch_error()
    }
}

impl Tool for ReadFileTool {
    const NAME: &'static str = gents_protocol::tool_names::READ_FILE_TOOL_NAME;

    type Error = ToolError;
    type Args = ReadFileArgs;
    type Output = String;

    fn footprint(
        &self,
        _args: &ReadFileArgs,
        _context: &gents_loop::tool::ToolCallEnvelope,
    ) -> gents_loop::tool::ToolFootprint {
        gents_loop::tool::ToolFootprint::Read
    }

    async fn definition(&self, prompt: String) -> ToolDefinition {
        self.definition_for(prompt, &gents_loop::tool::ToolCallEnvelope::default())
            .await
    }

    async fn definition_for(
        &self,
        _prompt: String,
        call: &gents_loop::tool::ToolCallEnvelope,
    ) -> ToolDefinition {
        let base = self.context.for_call(call).base();
        ToolDefinition {
            name: Self::NAME.to_string(),
            description: format!("Read a UTF-8 file with line numbers and content_hash. Relative paths start at {} for file tools and bash. A shell cd affects only that command.", base.display()),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string"
                    },
                    "start_line": {
                        "type": "integer",
                        "default": 1,
                        "minimum": 1
                    },
                    "end_line": {
                        "type": "integer",
                        "minimum": 1
                    },
                    "max_chars": {
                        "type": "integer",
                        "default": self.default_max_chars,
                        "minimum": 1,
                        "maximum": self.default_max_chars
                    },
                    "raw_json": {
                        "type": "boolean",
                        "default": false,
                        "description": "JSON (no line nums)."
                    }
                },
                "required": ["path"]
            }),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        call: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        let context = self.context.for_call(call);
        let located = context.locate_existing_file(&args.path).map_err(|error| {
            if std::path::Path::new(&args.path).is_relative() {
                error.context(format!(
                    "relative path base (bash starting directory): {}",
                    context.base().display()
                ))
            } else {
                error
            }
        })?;
        let path = located.path();
        let bytes = on_blocking(move || located.read()).await?;
        let display_path = context.display_path(&path);
        let content_hash = content_hash(&bytes);
        if bytes[..bytes.len().min(8192)].contains(&0) {
            return Err(anyhow!(
                "{display_path} appears to be a binary file ({} bytes, content_hash={content_hash}); read only reads text files.",
                bytes.len()
            )
            .into());
        }
        let (text, lossy_utf8) = match String::from_utf8(bytes) {
            Ok(text) => (text, false),
            Err(error) => (String::from_utf8_lossy(error.as_bytes()).into_owned(), true),
        };
        let rendered = render_file_contents(&text, args.start_line, args.end_line, !args.raw_json);
        let max_chars = args
            .max_chars
            .unwrap_or(self.default_max_chars)
            .clamp(1, self.default_max_chars.max(1));
        let capped = cap_output(&rendered.content, max_chars);
        let returned_count = if rendered.returned_lines == 0 {
            0
        } else if capped.truncated {
            capped.returned_lines.min(rendered.returned_lines)
        } else {
            rendered.returned_lines
        };
        let end_line = if capped.truncated {
            if returned_count > 0 {
                rendered.start_line + returned_count - 1
            } else {
                rendered.start_line.saturating_sub(1)
            }
        } else {
            rendered.end_line
        };

        let output = ReadFileOutput {
            metadata: ReadFileMetadata {
                ok: true,
                status: "success",
                tool: Self::NAME,
                path: display_path,
                returned_count,
                total_count: Some(rendered.total_lines),
                truncated: capped.truncated,
                start_line: rendered.start_line,
                end_line,
                content_hash,
                lossy_utf8,
            },
            content: capped.text,
        };

        Ok(render_tool_output(
            &output.metadata,
            format!("content:\n{}", output.content),
            &output,
            args.raw_json,
        )?)
    }

    fn deferred_writes(
        &self,
        _output: &Self::Output,
    ) -> Option<gents_loop::live_output::DeferredToolWrites> {
        Some(change_capture::unchanged_output())
    }

    fn into_dyn_error(error: Self::Error) -> gents_loop::tool::ToolError {
        error.into_dispatch_error()
    }
}

impl Tool for GlobTool {
    const NAME: &'static str = gents_protocol::tool_names::GLOB_TOOL_NAME;

    type Error = ToolError;
    type Args = GlobArgs;
    type Output = String;

    fn footprint(
        &self,
        _args: &GlobArgs,
        _context: &gents_loop::tool::ToolCallEnvelope,
    ) -> gents_loop::tool::ToolFootprint {
        gents_loop::tool::ToolFootprint::Read
    }

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        ToolDefinition {
            name: Self::NAME.to_string(),
            description: "Find files matching a glob (*,?,**,[..],{a,b}) against full workspace/root-relative paths (use **/ for subdirs); skips generated/.gitignore.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string"
                    },
                    "path": {
                        "type": "string",
                        "default": "."
                    },
                    "max_matches": {
                        "type": "integer",
                        "default": self.default_max_matches,
                        "minimum": 1,
                        "maximum": self.default_max_matches
                    },
                    "raw_json": {
                        "type": "boolean",
                        "default": false,
                        "description": "JSON."
                    }
                },
                "required": ["pattern"]
            }),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        call: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        let output = self
            .native_runner
            .run(
                call,
                NativeFsRunnerRequest::Glob(NativeGlobArgs {
                    pattern: args.pattern,
                    path: args.path,
                    max_matches: args
                        .max_matches
                        .unwrap_or(self.default_max_matches)
                        .clamp(1, self.default_max_matches.max(1)),
                    raw_json: args.raw_json,
                    max_entries_visited: None,
                    max_wall_ms: None,
                }),
                Self::NAME,
            )
            .await?;
        if args.raw_json {
            gents_session::session::output_render::render_json_text(output, &["entries", "matches"])
                .map_err(Into::into)
        } else {
            Ok(output)
        }
    }

    fn deferred_writes(
        &self,
        _output: &Self::Output,
    ) -> Option<gents_loop::live_output::DeferredToolWrites> {
        Some(change_capture::unchanged_output())
    }

    fn into_dyn_error(error: Self::Error) -> gents_loop::tool::ToolError {
        error.into_dispatch_error()
    }
}

impl Tool for GrepTool {
    const NAME: &'static str = gents_protocol::tool_names::GREP_TOOL_NAME;

    type Error = ToolError;
    type Args = GrepArgs;
    type Output = String;

    fn footprint(
        &self,
        _args: &GrepArgs,
        _context: &gents_loop::tool::ToolCallEnvelope,
    ) -> gents_loop::tool::ToolFootprint {
        gents_loop::tool::ToolFootprint::Read
    }

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        ToolDefinition {
            name: Self::NAME.to_string(),
            description: "Search text files under workspace/root by Rust regex (literal fallback; case-insensitive default); skips generated/.gitignore/binary files.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string"
                    },
                    "path": {
                        "type": "string",
                        "default": "."
                    },
                    "case_sensitive": {
                        "type": "boolean",
                        "default": false
                    },
                    "max_matches": {
                        "type": "integer",
                        "default": self.default_max_matches,
                        "minimum": 1,
                        "maximum": self.default_max_matches
                    },
                    "raw_json": {
                        "type": "boolean",
                        "default": false,
                        "description": "JSON."
                    }
                },
                "required": ["pattern"]
            }),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        call: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        let output = self
            .native_runner
            .run(
                call,
                NativeFsRunnerRequest::Grep(NativeGrepArgs {
                    pattern: args.pattern,
                    path: args.path,
                    case_sensitive: args.case_sensitive,
                    max_matches: args
                        .max_matches
                        .unwrap_or(self.default_max_matches)
                        .clamp(1, self.default_max_matches.max(1)),
                    raw_json: args.raw_json,
                    max_entries_visited: None,
                    max_bytes_read: None,
                    max_wall_ms: None,
                }),
                Self::NAME,
            )
            .await?;
        if args.raw_json {
            gents_session::session::output_render::render_json_text(output, &["entries", "matches"])
                .map_err(Into::into)
        } else {
            Ok(output)
        }
    }

    fn deferred_writes(
        &self,
        _output: &Self::Output,
    ) -> Option<gents_loop::live_output::DeferredToolWrites> {
        Some(change_capture::unchanged_output())
    }

    fn into_dyn_error(error: Self::Error) -> gents_loop::tool::ToolError {
        error.into_dispatch_error()
    }
}

#[derive(Serialize)]
struct ReadFileMetadata {
    ok: bool,
    status: &'static str,
    tool: &'static str,
    path: String,
    returned_count: usize,
    total_count: Option<usize>,
    truncated: bool,
    start_line: usize,
    end_line: usize,
    content_hash: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    lossy_utf8: bool,
}

#[derive(Serialize)]
struct ReadFileOutput {
    #[serde(flatten)]
    metadata: ReadFileMetadata,
    content: String,
}
