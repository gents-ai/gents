//! The files of a workspace: text sources and cases, and blob assets.

use super::*;
use crate::native::edit_match::{decide_batch, match_edit, BatchOutcome, EditRequest, MatchMode};
use base64::Engine as _;
use gents_documents::source_workspace::{delete_file, put_file, read_file_at, FileContent};

/// The switches and options one `source file` verb takes, and the usage that
/// names them.
struct FileVerb {
    switches: &'static [&'static str],
    options: &'static [&'static str],
    usage: &'static str,
}

fn file_verb(verb: &str) -> Result<FileVerb> {
    Ok(match verb {
        "list" => FileVerb {
            switches: &[],
            options: &[],
            usage: "source file list takes one workspace ID; it takes no options",
        },
        "read" => FileVerb {
            switches: &[],
            options: &["offset", "limit"],
            usage: "source file read takes a workspace ID, a PATH and options offset and limit",
        },
        "write" => FileVerb {
            switches: &[],
            options: &["set"],
            usage: "source file write takes a workspace ID, a PATH and set.text, or set.base64 for an asset; it takes no options",
        },
        "edit" => FileVerb {
            switches: &["replace-all"],
            options: &["old", "new"],
            usage: "source file edit takes a workspace ID, a PATH and options old, new and replace_all",
        },
        "delete" => FileVerb {
            switches: &[],
            options: &[],
            usage: "source file delete takes a workspace ID and a PATH; it takes no options",
        },
        _ => bail!("source file takes list, read, write, edit or delete"),
    })
}

/// What one attempt of `source file edit` found in the file it read.
enum Edit {
    Missing,
    Asset,
    Refused,
    Written { bytes: usize },
}

impl ConfigCommandTool {
    pub(super) async fn source_put_files(
        &self,
        workspace_doc_id: &str,
        files: &BTreeMap<String, String>,
    ) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        self.execution.enter_mutation();
        Ok(self
            .core
            .access()?
            .transact_write("source.files", |txn| {
                Box::pin(async move {
                    for (path, text) in files {
                        put_file(
                            txn,
                            workspace_doc_id,
                            path,
                            FileContent::Text(text),
                            Utc::now(),
                        )
                        .await?;
                    }
                    Ok::<_, SourceWorkspaceError>(())
                })
            })
            .await?)
    }

    async fn source_put(&self, workspace_doc_id: &str, path: &str, bytes: &[u8]) -> Result<()> {
        let content = match std::str::from_utf8(bytes) {
            Ok(text) if !path.starts_with("assets/") => FileContent::Text(text),
            _ => FileContent::Blob(bytes),
        };
        self.execution.enter_mutation();
        self.core
            .access()?
            .transact_write("source.file", |txn| {
                Box::pin(
                    async move { put_file(txn, workspace_doc_id, path, content, Utc::now()).await },
                )
            })
            .await?;
        Ok(())
    }

    pub(super) async fn source_file(&self, argv: &[String]) -> Result<String> {
        let Some((verb, rest)) = argv.split_first() else {
            bail!("source file takes list, read, write, edit or delete");
        };
        let verb_arguments = file_verb(verb)?;
        let parsed = ParsedArgs::parse_allowed(
            rest,
            verb_arguments.switches,
            Some((verb_arguments.options, verb_arguments.usage)),
        )?;
        let (id, path) = match parsed.positionals.as_slice() {
            [id] if verb == "list" => (id, None),
            [id, path] if verb != "list" => (id, Some(path.as_str())),
            _ if verb == "list" => bail!("source file list takes one workspace ID"),
            _ => bail!("source file {verb} takes a workspace ID and a PATH"),
        };
        let workspace = self.source_workspace(id).await?;
        let doc_id = workspace.doc_id.as_str();
        let missing = |path: &str| -> anyhow::Error {
            CommandGuidance {
                message: format!("source {id} has no file {path:?}."),
                next_call: json!({"argv":["source","file","list",id]}),
            }
            .into()
        };
        match (verb.as_str(), path) {
            ("list", None) => ordered! {
                "id": id,
                "files": file_index(&self.source_tree(&workspace).await?),
                "next_call": json!({"argv":["source","file","read",id,"<PATH>"]}),
            }
            .pretty(),
            ("read", Some(path)) => {
                let file = self
                    .core
                    .access()?
                    .transact_readonly("source.file_read", |txn| {
                        Box::pin(async move { read_file_at(txn, doc_id, path).await })
                    })
                    .await?
                    .ok_or_else(|| missing(path))?
                    .document;
                let Some(text) = &file.text else {
                    let bytes = file.bytes().unwrap_or_default();
                    return ordered! {
                        "path": path,
                        "base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
                        "bytes": bytes.len(),
                        "hash": file.hash(),
                    }
                    .pretty();
                };
                let number = |name: &str| -> Result<Option<usize>> {
                    parsed
                        .one(name)?
                        .map(str::parse)
                        .transpose()
                        .with_context(|| format!("options.{name} is a number of lines"))
                };
                let (offset, limit) = (number("offset")?.unwrap_or(0), number("limit")?);
                let lines: Vec<&str> = text.lines().collect();
                let shown: Vec<&str> = lines
                    .iter()
                    .skip(offset)
                    .take(limit.unwrap_or(usize::MAX))
                    .copied()
                    .collect();
                ordered! {
                    "path": path,
                    "text": if offset == 0 && limit.is_none() { text.clone() } else { shown.join("\n") },
                    "lines": lines.len(),
                    "hash": file.hash(),
                }
                .pretty()
            }
            ("write", Some(path)) => {
                let fields = SourceFields::of(&parsed, &["text", "base64"])?;
                let bytes = match (fields.text("text")?, fields.text("base64")?) {
                    (Some(Some(text)), None) => text.as_bytes().to_vec(),
                    (None, Some(Some(encoded))) => base64::engine::general_purpose::STANDARD
                        .decode(encoded)
                        .context("set.base64 is not base64")?,
                    _ => bail!("source file write takes set.text, or set.base64 for an asset"),
                };
                self.source_put(doc_id, path, &bytes).await?;
                ordered! {
                    "written": path,
                    "bytes": bytes.len(),
                    "next_call": json!({"argv":["source","build",id]}),
                }
                .pretty()
            }
            ("edit", Some(path)) => {
                let old = parsed
                    .one("old")?
                    .context("source file edit needs options.old")?;
                let request = EditRequest {
                    old_text: old,
                    new_text: parsed.one("new")?.unwrap_or_default(),
                    replace_all: parsed.switches.contains("replace-all"),
                    match_mode: MatchMode::Ladder,
                };
                self.execution.enter_mutation();
                let edit = self
                    .core
                    .access()?
                    .transact_signed_conflict_rebuild("source.file_edit", |txn| {
                        let request = &request;
                        Box::pin(async move {
                            let Some(file) = read_file_at(txn, doc_id, path).await? else {
                                return Ok(Edit::Missing);
                            };
                            let Some(text) = file.document.text else {
                                return Ok(Edit::Asset);
                            };
                            let BatchOutcome::Applied { result } =
                                decide_batch(&text, &[match_edit(&text, request)])
                            else {
                                return Ok(Edit::Refused);
                            };
                            put_file(txn, doc_id, path, FileContent::Text(&result), Utc::now())
                                .await?;
                            Ok::<_, SourceWorkspaceError>(Edit::Written {
                                bytes: result.len(),
                            })
                        })
                    })
                    .await?;
                match edit {
                    Edit::Missing => Err(missing(path)),
                    Edit::Asset => bail!("{path} is an asset; write it whole with set.base64"),
                    Edit::Refused => Err(CommandGuidance {
                        message: format!(
                            "{path} was not edited: options.old was not found exactly once (options.replace_all replaces every occurrence), or the edit changes nothing."
                        ),
                        next_call: json!({"argv":["source","file","read",id,path]}),
                    }
                    .into()),
                    Edit::Written { bytes } => ordered! {
                        "edited": path,
                        "bytes": bytes,
                        "next_call": json!({"argv":["source","build",id]}),
                    }
                    .pretty(),
                }
            }
            ("delete", Some(path)) => {
                self.execution.enter_mutation();
                self.core
                    .access()?
                    .transact_write("source.file_delete", |txn| {
                        Box::pin(async move { delete_file(txn, doc_id, path, Utc::now()).await })
                    })
                    .await?;
                ordered! {
                    "deleted": path,
                    "next_call": json!({"argv":["source","file","list",id]}),
                }
                .pretty()
            }
            _ => bail!("source file takes list, read, write, edit or delete"),
        }
    }
}
