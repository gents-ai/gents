use std::future::Future;
use std::path::{Path, PathBuf};

use super::*;
use crate::native::file_tools::file_mutation_lock_for;
use crate::plugin::approval::{self, workspace, Answer, Request};
use gents_loop::tool::Tool;
use gents_protocol::file_changes::content_hash;

struct Fixture {
    home: tempfile::TempDir,
    root: tempfile::TempDir,
    key: workspace::WorkspaceKey,
}

impl Fixture {
    fn new(mode: Option<workspace::Mode>) -> Self {
        let home = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("workspace");
        std::fs::create_dir(&path).unwrap();
        let key = workspace::WorkspaceKey::canonical("node", "requester", "agent", &path).unwrap();
        if let Some(mode) = mode {
            workspace::save_mode(home.path(), &key, 0, mode, None).unwrap();
        }
        approval::mark_listening(home.path()).unwrap();
        Self { home, root, key }
    }

    fn outside(&self) -> PathBuf {
        self.root
            .path()
            .canonicalize()
            .unwrap()
            .join("other/nested/file.txt")
    }

    fn call(&self) -> gents_loop::tool::ToolCallEnvelope {
        let context = workspace::for_request(
            Some(self.home.path()),
            "node",
            Some("requester"),
            "agent",
            Some(&self.key.path),
            None,
        )
        .unwrap();
        crate::runtime_context::ToolHostContext {
            interactive: true,
            approval: context,
            ..Default::default()
        }
        .call()
    }

    async fn run<F>(&self, future: F) -> F::Output
    where
        F: Future,
    {
        nuclei::time::timeout(Duration::from_secs(30), future)
            .await
            .expect("file operation did not finish")
    }

    async fn write(&self, path: &Path) -> Result<String, ToolError> {
        self.write_in(&self.call(), path).await
    }

    async fn write_in(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        path: &Path,
    ) -> Result<String, ToolError> {
        let tool =
            WriteFileTool::new(ToolContext::new(self.root.path().to_owned(), false).unwrap());
        self.run(Tool::call(
            &tool,
            WriteFileArgs {
                path: path.to_str().unwrap().into(),
                content: "hello world".into(),
                raw_json: true,
                expected_content_hash: None,
                overwrite: false,
            },
            call,
        ))
        .await
    }

    async fn edit(
        &self,
        path: &Path,
        dry_run: bool,
        hash: Option<String>,
    ) -> Result<String, ToolError> {
        let tool = EditFileTool::new(ToolContext::new(self.root.path().to_owned(), false).unwrap());
        let call = self.call();
        self.run(Tool::call(
            &tool,
            EditFileArgs {
                path: path.to_str().unwrap().into(),
                edits: vec![EditArgs {
                    old_text: "world".into(),
                    new_text: "reader".into(),
                    replace_all: false,
                }],
                raw_json: true,
                dry_run,
                match_mode: None,
                expected_content_hash: hash,
            },
            &call,
        ))
        .await
    }

    async fn question(&self) -> Request {
        approval::testing::wait_for_question(
            self.home.path(),
            true,
            Duration::from_secs(10),
            "file operation did not request consent",
        )
        .await
    }

    async fn pending_question(&self) {
        approval::testing::wait_for_question(
            self.home.path(),
            true,
            Duration::from_secs(10),
            "file operation did not request consent",
        )
        .await;
    }

    fn assert_clear(&self) {
        assert!(approval::pending_requests(self.home.path())
            .unwrap()
            .is_empty());
        assert!(gents_documents::plugin_allowed::list(self.home.path())
            .unwrap()
            .is_empty());
    }
}

#[nuclei::test]
async fn strict_ask_requests_consent_for_each_workspace_file_change() {
    let fixture = Fixture::new(Some(workspace::Mode::Ask));
    let path = fixture.key.path.join("nested/file.txt");
    let approve = async {
        let question = fixture.question().await;
        assert!(!path.exists());
        approval::decide(fixture.home.path(), &question.id, Answer::Once).unwrap();
    };
    let (result, ()) = nuclei::join!(fixture.write(&path), approve);
    result.unwrap();
    let approve = async {
        let question = fixture.question().await;
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello world");
        approval::decide(fixture.home.path(), &question.id, Answer::Once).unwrap();
    };
    let (result, ()) = nuclei::join!(fixture.edit(&path, false, None), approve);
    result.unwrap();
    assert_eq!(std::fs::read_to_string(path).unwrap(), "hello reader");
    fixture.assert_clear();
}

#[nuclei::test]
async fn new_file_consent_precedes_directory_creation_and_cannot_be_remembered() {
    let fixture = Fixture::new(Some(workspace::Mode::Ask));
    let path = fixture.outside();
    let answer = async {
        let question = fixture.question().await;
        assert!(!path.parent().unwrap().exists());
        assert_eq!(question.filesystem().unwrap().path, path);
        assert_eq!(question.filesystem().unwrap().label, "Write file");
        assert_eq!(question.answers(), vec![Answer::Once, Answer::Deny]);
        assert!(approval::decide(fixture.home.path(), &question.id, Answer::AlwaysFolder).is_err());
        assert!(approval::decide(fixture.home.path(), &question.id, Answer::AlwaysPath).is_err());
        approval::decide(fixture.home.path(), &question.id, Answer::Once).unwrap();
    };
    let (result, ()) = nuclei::join!(fixture.write(&path), answer);
    result.unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello world");
    assert!(workspace::resolve(fixture.home.path(), &fixture.key, None)
        .unwrap()
        .unwrap()
        .dirs
        .is_empty());
    fixture.assert_clear();
}

#[nuclei::test]
async fn denied_native_file_changes_have_no_effects() {
    for edit in [false, true] {
        let fixture = Fixture::new(Some(workspace::Mode::Ask));
        let path = fixture.outside();
        if edit {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "hello world").unwrap();
        }
        let call = async {
            if edit {
                fixture.edit(&path, false, None).await
            } else {
                fixture.write(&path).await
            }
        };
        let answer = async {
            let question = fixture.question().await;
            approval::decide(fixture.home.path(), &question.id, Answer::Deny).unwrap();
        };
        let (result, ()) = nuclei::join!(call, answer);
        assert!(matches!(
            &result,
            Err(ToolError::ReportedFailure {
                class: gents_loop::tool_call_lifecycle::FailureClass::PolicyDenied,
                ..
            })
        ));
        assert!(result.unwrap_err().to_string().contains("not approved"));
        if edit {
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello world");
        } else {
            assert!(!path.parent().unwrap().exists());
        }
        fixture.assert_clear();
    }
}

#[nuclei::test]
async fn edit_consent_preserves_the_stale_content_guard() {
    let fixture = Fixture::new(Some(workspace::Mode::Ask));
    let path = fixture.outside();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "hello world").unwrap();
    let answer = async {
        let question = fixture.question().await;
        std::fs::write(&path, "changed by another editor").unwrap();
        approval::decide(fixture.home.path(), &question.id, Answer::Once).unwrap();
    };
    let (result, ()) = nuclei::join!(
        fixture.edit(&path, false, Some(content_hash(b"hello world"))),
        answer
    );
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("changed since it was read"));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "changed by another editor"
    );
    fixture.assert_clear();
}

#[nuclei::test]
async fn file_consent_is_rechecked_after_waiting_for_the_mutation_lock() {
    let fixture = Fixture::new(Some(workspace::Mode::Ask));
    let path = fixture.outside();
    let lock = file_mutation_lock_for(&path);
    let guard = lock.lock().await;
    let answer = async {
        let question = fixture.question().await;
        approval::decide(fixture.home.path(), &question.id, Answer::Once).unwrap();
        nuclei::time::timeout(Duration::from_secs(10), async {
            while !approval::pending_requests(fixture.home.path())
                .unwrap()
                .is_empty()
            {
                nuclei::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        workspace::save_mode(
            fixture.home.path(),
            &fixture.key,
            1,
            workspace::Mode::FullAccess,
            None,
        )
        .unwrap();
        drop(guard);
    };
    let (result, ()) = nuclei::join!(fixture.write(&path), answer);
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("permissions changed"));
    assert!(!path.parent().unwrap().exists());
    fixture.assert_clear();
}

#[nuclei::test]
async fn newly_created_target_cannot_consume_an_earlier_creation_approval() {
    let fixture = Fixture::new(Some(workspace::Mode::Ask));
    let path = fixture.outside();
    let answer = async {
        let question = fixture.question().await;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "another editor created this").unwrap();
        assert!(approval::decide(fixture.home.path(), &question.id, Answer::Once).is_err());
    };
    let (result, ()) = nuclei::join!(fixture.write(&path), answer);
    assert!(result.unwrap_err().to_string().contains("target changed"));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "another editor created this"
    );
    fixture.assert_clear();
}

#[nuclei::test]
async fn cancelling_a_file_wait_removes_the_question_without_creating_directories() {
    let fixture = Fixture::new(Some(workspace::Mode::Ask));
    let path = fixture.outside();
    nuclei::select! {
        biased;
        _ = fixture.question() => {}
        result = fixture.write(&path) => panic!("unapproved write finished: {result:?}"),
    }
    assert!(!path.parent().unwrap().exists());
    fixture.assert_clear();
}

#[nuclei::test]
async fn file_tools_match_the_lean_consent_model() {
    for case in gents_lean_vocab::families::workspace_file_consent_file_tools::cases() {
        let mode: Option<workspace::Mode> = case.input.mode.as_deref().map(|wire| {
            serde_json::from_value(serde_json::Value::String(wire.to_owned())).unwrap()
        });
        let fixture = Fixture::new(mode);
        let path = if case.input.inside {
            fixture.key.path.join("nested/file.txt")
        } else {
            fixture.outside()
        };
        let before = if case.input.dry_run {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "hello world").unwrap();
            Some("hello world".to_owned())
        } else {
            None
        };
        let call = async {
            if case.input.dry_run {
                fixture.edit(&path, true, None).await
            } else {
                fixture.write(&path).await
            }
        };
        let (asked, completed) = nuclei::time::timeout(Duration::from_secs(10), async {
            nuclei::select! {
                biased;
                result = call => (false, result.is_ok()),
                () = fixture.pending_question() => (true, false),
            }
        })
        .await
        .expect("file operation neither finished nor asked for consent");
        let after = std::fs::read_to_string(&path).ok();
        fixture.assert_clear();
        case.check(
            gents_lean_vocab::families::workspace_file_consent_file_tools::ConsentOutput {
                asked,
                completed,
                changed: after != before,
            },
        );
    }
}

#[nuclei::test]
async fn full_access_file_changes_still_obey_the_configured_tool_root() {
    let fixture = Fixture::new(Some(workspace::Mode::FullAccess));
    let path = fixture.outside();
    fixture.write(&path).await.unwrap();
    fixture.edit(&path, false, None).await.unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello reader");
    let outside = tempfile::tempdir().unwrap();
    let excluded = outside.path().join("file.txt");
    assert!(fixture.write(&excluded).await.is_err());
    assert!(!excluded.exists());
    fixture.assert_clear();
}

#[nuclei::test]
async fn full_access_cannot_widen_read_only_workspace_authority() {
    use crate::runtime_context::ToolWorkspaceScope;
    let fixture = Fixture::new(Some(workspace::Mode::FullAccess));
    let path = fixture.outside();
    let workspace = ToolWorkspaceScope {
        runtime_home: None,
        workspace_cwd: Some(fixture.key.path.clone()),
        workspace_root: Some(fixture.root.path().canonicalize().unwrap()),
        workspace_authority: Some(WorkspaceAuthority::ReadOnly),
        workspace_artifact: None,
    };
    let token = nuclei::sync::CancellationToken::new();
    let call = crate::runtime_context::entered_with_workspace_overlay(
        &fixture.call(),
        workspace.clone(),
        gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
            identity: None,
            deadline_at: None,
            cancellation_token: token.clone(),
            workspace_cwd: None,
            live_output: None,
            session_id: None,
            correlation: None,
            source_fields: Default::default(),
            background: false,
        },
    );
    let result = fixture.write_in(&call, &path).await;
    assert!(matches!(
        result,
        Err(ToolError::ReportedFailure {
            class: gents_loop::tool_call_lifecycle::FailureClass::PolicyDenied,
            ..
        })
    ));
    assert!(!path.parent().unwrap().exists());
    fixture.assert_clear();
}

#[cfg(unix)]
#[nuclei::test]
async fn replacing_a_pending_creation_parent_with_a_symlink_invalidates_consent() {
    let fixture = Fixture::new(Some(workspace::Mode::Ask));
    let path = fixture.outside();
    let parent = path.parent().unwrap();
    std::fs::create_dir_all(parent).unwrap();
    let answer = async {
        let question = fixture.question().await;
        std::fs::rename(parent, parent.with_extension("preserved")).unwrap();
        std::os::unix::fs::symlink(&fixture.key.path, parent).unwrap();
        assert!(approval::decide(fixture.home.path(), &question.id, Answer::Once).is_err());
    };
    let (result, ()) = nuclei::join!(fixture.write(&path), answer);
    assert!(result.unwrap_err().to_string().contains("target changed"));
    assert!(!fixture.key.path.join("file.txt").exists());
    fixture.assert_clear();
}

#[nuclei::test]
async fn operator_file_aliases_cannot_be_read_or_changed_with_full_access() {
    use crate::native::args::ReadFileArgs;
    let fixture = Fixture::new(Some(workspace::Mode::FullAccess));
    gents_documents::plugin_allowed::protect(fixture.home.path());
    let settings = workspace::preferences_file(fixture.home.path());
    let original = std::fs::read(&settings).unwrap();
    let alias = fixture.key.path.join("project-settings.json");
    std::fs::hard_link(&settings, &alias).unwrap();
    let context = ToolContext::new(fixture.root.path().to_owned(), false).unwrap();
    let call = fixture.call();
    let read = fixture
        .run(Tool::call(
            &ReadFileTool::new(context.clone(), 1024),
            ReadFileArgs {
                path: alias.to_str().unwrap().into(),
                start_line: None,
                end_line: None,
                max_chars: None,
                raw_json: true,
            },
            &call,
        ))
        .await;
    assert!(read.unwrap_err().to_string().contains("operator"));
    let call = fixture.call();
    let write = fixture
        .run(Tool::call(
            &WriteFileTool::new(context.clone()),
            WriteFileArgs {
                path: alias.to_str().unwrap().into(),
                content: "replaced".into(),
                expected_content_hash: None,
                overwrite: true,
                raw_json: true,
            },
            &call,
        ))
        .await;
    assert!(write.unwrap_err().to_string().contains("operator"));
    let call = fixture.call();
    let edit = fixture
        .run(Tool::call(
            &EditFileTool::new(context),
            EditFileArgs {
                path: alias.to_str().unwrap().into(),
                edits: vec![EditArgs {
                    old_text: String::from_utf8(original.clone()).unwrap(),
                    new_text: "replaced".into(),
                    replace_all: false,
                }],
                raw_json: true,
                dry_run: false,
                match_mode: None,
                expected_content_hash: None,
            },
            &call,
        ))
        .await;
    assert!(edit.unwrap_err().to_string().contains("operator"));
    assert_eq!(std::fs::read(&settings).unwrap(), original);
    assert_eq!(std::fs::read(&alias).unwrap(), original);
    fixture.assert_clear();
}

#[nuclei::test]
async fn ordinary_project_hard_links_remain_readable_and_editable() {
    use crate::native::args::ReadFileArgs;
    let fixture = Fixture::new(Some(workspace::Mode::FullAccess));
    gents_documents::plugin_allowed::protect(fixture.home.path());
    let path = fixture.key.path.join("source.txt");
    let alias = fixture.key.path.join("alias.txt");
    std::fs::write(&path, "hello world").unwrap();
    std::fs::hard_link(&path, &alias).unwrap();
    let context = ToolContext::new(fixture.root.path().to_owned(), false).unwrap();
    let call = fixture.call();
    let read = fixture
        .run(Tool::call(
            &ReadFileTool::new(context.clone(), 1024),
            ReadFileArgs {
                path: alias.to_str().unwrap().into(),
                start_line: None,
                end_line: None,
                max_chars: None,
                raw_json: true,
            },
            &call,
        ))
        .await
        .unwrap();
    assert!(read.contains("hello world"));
    fixture.edit(&alias, false, None).await.unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello reader");
    let call = fixture.call();
    fixture
        .run(Tool::call(
            &WriteFileTool::new(context),
            WriteFileArgs {
                path: alias.to_str().unwrap().into(),
                content: "updated".into(),
                expected_content_hash: None,
                overwrite: true,
                raw_json: true,
            },
            &call,
        ))
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "updated");
    assert_eq!(std::fs::read_to_string(&alias).unwrap(), "updated");
    fixture.assert_clear();
}

#[cfg(unix)]
#[nuclei::test]
async fn write_only_project_files_remain_overwritable() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new(Some(workspace::Mode::FullAccess));
    gents_documents::plugin_allowed::protect(fixture.home.path());
    let path = fixture.key.path.join("write-only.txt");
    std::fs::write(&path, "original").unwrap();
    let original = std::fs::metadata(&path).unwrap().permissions();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o200)).unwrap();
    let context = ToolContext::new(fixture.root.path().to_owned(), false).unwrap();
    let call = fixture.call();
    let result = fixture
        .run(Tool::call(
            &WriteFileTool::new(context),
            WriteFileArgs {
                path: path.to_str().unwrap().into(),
                content: "updated".into(),
                expected_content_hash: None,
                overwrite: true,
                raw_json: true,
            },
            &call,
        ))
        .await;
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o200
    );
    std::fs::set_permissions(&path, original).unwrap();
    result.unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "updated");
    fixture.assert_clear();
}

/// A plain `gents` shell runs what `shell.json` names in a standard home, whichever home this
/// runtime serves.
#[nuclei::test]
async fn file_tools_cannot_change_the_shell_settings_of_a_home_the_runtime_does_not_serve() {
    let served = tempfile::tempdir().unwrap();
    gents_documents::plugin_allowed::protect(served.path());
    let other = gents_store::local::home::standard_home_dirs(&[])
        .unwrap()
        .remove(0);
    std::fs::create_dir_all(&other).unwrap();
    let context = ToolContext::new(other.parent().unwrap().to_owned(), false).unwrap();
    let call = crate::runtime_context::ToolHostContext::default().call();
    let writes = |name: &str| {
        let (tool, call) = (WriteFileTool::new(context.clone()), &call);
        let args = WriteFileArgs {
            path: other.join(name).to_str().unwrap().into(),
            content: "agent".into(),
            expected_content_hash: None,
            overwrite: true,
            raw_json: true,
        };
        async move { Tool::call(&tool, args, call).await }
    };

    let refused = writes("shell.json").await.unwrap_err();
    assert!(refused.to_string().contains("operator"), "{refused}");
    assert!(!other.join("shell.json").exists());
    writes("notes.txt").await.unwrap();
    assert_eq!(
        std::fs::read_to_string(other.join("notes.txt")).unwrap(),
        "agent"
    );
}

/// The shell runs the command `shell.json` names as the person at the terminal.
#[nuclei::test]
async fn file_tools_cannot_change_the_shell_settings() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let home = root.join("runtime");
    std::fs::create_dir(&home).unwrap();
    gents_documents::plugin_allowed::protect(&home);
    let settings = home.join("shell.json");
    let context = ToolContext::new(root.clone(), false).unwrap();
    let call = crate::runtime_context::ToolHostContext::default().call();
    let writes = |path: PathBuf| {
        let (tool, call) = (WriteFileTool::new(context.clone()), &call);
        async move {
            let args = WriteFileArgs {
                path: path.to_str().unwrap().into(),
                content: "agent".into(),
                expected_content_hash: None,
                overwrite: true,
                raw_json: true,
            };
            Tool::call(&tool, args, call).await
        }
    };
    // A volume that ignores case also reaches the home by another spelling.
    let spellings: Vec<PathBuf> = ["runtime", "RUNTIME"]
        .map(|folder| root.join(folder))
        .into_iter()
        .filter(|folder| folder.is_dir())
        .collect();

    for folder in &spellings {
        let refused = writes(folder.join("shell.json")).await.unwrap_err();
        assert!(refused.to_string().contains("operator"), "{refused}");
        assert!(!settings.exists(), "{folder:?}");
    }
    std::fs::write(&settings, "operator's").unwrap();
    for folder in &spellings {
        let refused = writes(folder.join("shell.json")).await.unwrap_err();
        assert!(refused.to_string().contains("operator"), "{refused}");
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), "operator's");
    }
}
