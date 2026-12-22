use std::path::Path;

use anyhow::{Context as _, Result};
use gents_loop::tool::{parse_tool_args, Tool};
use gents_protocol::digest::sha256_hex;
use gents_session::plugin_approval::workspace::BindingAction;
use serde::Serialize;

use super::super::args::{EditFileArgs, WriteFileArgs};
use super::super::edit_match::{self, Splice};
use super::super::shared::ToolContext;
use super::edit_file::{edit_batch, match_mode, EditFileTool};
use super::write_file::WriteFileTool;
use gents_fs_runner::beneath::Intent;

/// Whether [`preview_file_mutation`] can show what `action` would change: a
/// language server's changes are known only once it answers.
pub fn previews_file_mutation(action: &BindingAction) -> bool {
    matches!(action, BindingAction::FileMutation { tool, .. }
        if tool == EditFileTool::NAME || tool == WriteFileTool::NAME)
}

/// The diff the queued file change `action` would make to the file as it is
/// now, from the accepted `arguments` of its call. Arguments other than the
/// ones the approval was asked for are refused, so what is shown is what an
/// answer allows. Blocks on the filesystem.
pub fn preview_file_mutation(action: &BindingAction, arguments: &str) -> Result<String> {
    let BindingAction::FileMutation {
        tool,
        input_digest,
        path,
        root,
        ..
    } = action
    else {
        anyhow::bail!("this approval changes no file");
    };
    let diff = match tool.as_str() {
        EditFileTool::NAME => {
            let args: EditFileArgs = asked_for(arguments, input_digest)?;
            let mode = match_mode(args.match_mode.as_deref())?;
            let content = edit_match::normalize_content(&current(root, path)?).text;
            let shown = path.display().to_string();
            edit_batch(&content, &args.edits, mode, &shown)
                .map_err(anyhow::Error::msg)?
                .diff
        }
        WriteFileTool::NAME => {
            let args: WriteFileArgs = asked_for(arguments, input_digest)?;
            let content = current(root, path)?;
            let whole = Splice {
                start: 0,
                end: content.len(),
                text: args.content,
            };
            edit_match::render_diff(&content, &whole.text, &[&whole])
        }
        _ => anyhow::bail!("the changes of {tool} are known only once it runs"),
    };
    anyhow::ensure!(!diff.is_empty(), "the file would stay as it is");
    Ok(diff)
}

fn asked_for<A>(arguments: &str, input_digest: &str) -> Result<A>
where
    A: Serialize + for<'de> serde::Deserialize<'de>,
{
    let args: A = parse_tool_args(arguments)?;
    anyhow::ensure!(
        sha256_hex(serde_json::to_vec(&args)?) == input_digest,
        "the recorded call is not the one this approval was asked for"
    );
    Ok(args)
}

/// The text of the file at `path` beneath `root`, empty where there is none.
fn current(root: &Path, path: &Path) -> Result<String> {
    let context = ToolContext::new(root.to_owned(), false)?;
    let located = context.locate(
        path.to_str().context("path is not valid UTF-8")?,
        Intent::Create,
    )?;
    if !located.exists() {
        return Ok(String::new());
    }
    let shown = path.display();
    String::from_utf8(located.read()?).with_context(|| format!("{shown} is not UTF-8 text"))
}

#[cfg(test)]
#[path = "preview_tests.rs"]
mod tests;
