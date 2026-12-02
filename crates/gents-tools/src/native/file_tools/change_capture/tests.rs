use super::*;
use crate::native::file_tools::file_mutation_lock_for;
use crate::native::shared::ToolContext;
use gents_loop::live_output::LiveToolOutputRegistry;
use gents_loop::tool::Tool;
use serde_json::Value;

/// `path` located beneath its parent directory.
fn located(path: &std::path::Path) -> Located {
    gents_fs_runner::beneath::RootDir::open(path.parent().unwrap())
        .unwrap()
        .locate_relative(
            std::path::Path::new(path.file_name().unwrap()),
            gents_fs_runner::beneath::Intent::Create,
        )
        .unwrap()
}

fn decoded_image(value: &Value) -> Vec<u8> {
    assert_eq!(value["kind"], "file");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value["data"].as_str().unwrap())
        .unwrap();
    assert_eq!(value["content_hash"], content_hash(&bytes));
    bytes
}

#[test]
fn images_distinguish_missing_empty_binary_and_unavailable_files() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file.bin");
    assert_eq!(
        serde_json::to_value(read_image(&located(&path))).unwrap()["kind"],
        "missing"
    );
    std::fs::write(&path, []).unwrap();
    assert!(decoded_image(&serde_json::to_value(read_image(&located(&path))).unwrap()).is_empty());
    std::fs::write(&path, [0, 255, 128, 13, 10]).unwrap();
    assert_eq!(
        decoded_image(&serde_json::to_value(read_image(&located(&path))).unwrap()),
        [0, 255, 128, 13, 10]
    );
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(MAX_IMAGE_BYTES + 1).unwrap();
    let large = serde_json::to_value(read_image(&located(&path))).unwrap();
    assert_eq!(large["kind"], "unavailable");
    assert_eq!(large["reason"], "tooLarge");
    assert!(large.get("data").is_none());
    assert_eq!(
        serde_json::to_value(read_image(
            &gents_fs_runner::beneath::RootDir::open(root.path())
                .unwrap()
                .locate_relative(
                    std::path::Path::new(""),
                    gents_fs_runner::beneath::Intent::Existing
                )
                .unwrap()
        ))
        .unwrap()["reason"],
        "unsupportedEntry"
    );
}

#[cfg(unix)]
#[test]
fn images_preserve_permission_observations_and_refuse_symlink_content() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("source");
    std::fs::write(&path, "private bytes").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o420)).unwrap();
    let value = serde_json::to_value(read_image(&located(&path))).unwrap();
    assert_eq!(value["permissions"]["unix_mode"], 0o420);
    assert_eq!(value["links"], 1);
    let target = located(&path);
    let moved = root.path().join("moved");
    std::fs::rename(&path, &moved).unwrap();
    symlink(&moved, &path).unwrap();
    let value = serde_json::to_value(read_image(&target)).unwrap();
    assert_eq!(value["reason"], "unsupportedEntry");
    assert!(value.get("data").is_none());
}

#[tokio::test]
async fn incomplete_images_retain_the_original_without_claiming_a_finished_mutation() {
    let registry = LiveToolOutputRegistry::default();
    let writer = registry.writer_for("physical-tool").await;
    let root = tempfile::tempdir().unwrap();
    let root_path = std::fs::canonicalize(root.path()).unwrap();
    let path = root_path.join("file");
    std::fs::write(&path, "original bytes").unwrap();
    let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
        live_output: Some(writer),
        ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            None,
            tokio_util::sync::CancellationToken::new(),
        )
    }
    .call();
    let target = gents_fs_runner::beneath::RootDir::open(&root_path)
        .unwrap()
        .locate_relative(
            std::path::Path::new("file"),
            gents_fs_runner::beneath::Intent::Existing,
        )
        .unwrap();
    async {
        let lock = file_mutation_lock_for(&path);
        let _guard = lock.lock().await;
        let capture = FileChangeCapture::start(&scope_call, &target)
            .await
            .unwrap();
        std::fs::write(&path, "partial bytes").unwrap();
        drop(capture);
    }
    .await;
    let pending = registry.deferred_writes("physical-tool").await.unwrap();
    let changes = serde_json::to_value(pending.downcast_ref::<FileChanges>().unwrap()).unwrap();
    assert_eq!(
        decoded_image(&changes["changes"][0]["before"]),
        b"original bytes"
    );
    assert_eq!(
        changes["changes"][0]["after"]["reason"],
        "mutationIncomplete"
    );
}

#[tokio::test]
async fn previews_and_rejected_edits_do_not_publish_file_images() {
    use crate::native::args::{EditFileArgs, FileReplacement};
    use crate::native::file_tools::edit_file::EditFileTool;
    let registry = LiveToolOutputRegistry::default();
    let writer = registry.writer_for("preview-tool").await;
    let root = tempfile::tempdir().unwrap();
    let root_path = std::fs::canonicalize(root.path()).unwrap();
    let path = root_path.join("file");
    std::fs::write(&path, b"original\r\nbytes\r\n").unwrap();
    let tool = EditFileTool::new(ToolContext::new(root_path.clone(), false).unwrap());
    let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
        live_output: Some(writer),
        ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            None,
            tokio_util::sync::CancellationToken::new(),
        )
    }
    .call();
    async {
        let args = |dry_run, expected_content_hash| EditFileArgs {
            path: "file".into(),
            edits: vec![FileReplacement {
                old_text: "original".into(),
                new_text: "updated".into(),
                replace_all: false,
            }],
            raw_json: true,
            dry_run,
            match_mode: None,
            expected_content_hash,
        };
        tool.call(args(true, None), &scope_call).await.unwrap();
        assert!(registry.deferred_writes("preview-tool").await.is_none());
        assert_eq!(std::fs::read(&path).unwrap(), b"original\r\nbytes\r\n");
        assert!(tool
            .call(args(false, Some("stale".into())), &scope_call)
            .await
            .is_err());
        assert!(registry.deferred_writes("preview-tool").await.is_none());
        tool.call(args(false, None), &scope_call).await.unwrap();
    }
    .await;
    let writes = registry.deferred_writes("preview-tool").await.unwrap();
    let changes = serde_json::to_value(writes.downcast_ref::<FileChanges>().unwrap()).unwrap();
    assert_eq!(
        decoded_image(&changes["changes"][0]["before"]),
        b"original\r\nbytes\r\n"
    );
    assert_eq!(
        decoded_image(&changes["changes"][0]["after"]),
        b"updated\r\nbytes\r\n"
    );
}

#[test]
fn retained_images_reject_corruption_unsupported_versions_and_ambiguous_paths() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    std::fs::write(&path, "observed bytes").unwrap();
    let changes = ChangeBatch {
        version: FILE_CHANGES_VERSION,
        tool_call_doc_id: "physical-tool".into(),
        changes: vec![FileChange {
            root: root.path().to_str().unwrap().into(),
            path: "file".into(),
            before: FileImage::Missing,
            after: read_image(&located(&path)),
        }],
    };
    let valid = serde_json::to_value(changes).unwrap();
    assert!(FileChanges::decode("physical-tool", valid.clone()).is_ok());
    let invalid = [
        ("/version", serde_json::json!(FILE_CHANGES_VERSION + 1)),
        ("/tool_call_doc_id", serde_json::json!("foreign-tool")),
        ("/changes/0/path", serde_json::json!("../outside")),
        ("/changes/0/root", serde_json::json!("")),
        ("/changes/0/after/content_hash", serde_json::json!("wrong")),
        ("/changes/0/after/data", serde_json::json!("not base64")),
        (
            "/changes/0/after/permissions/unix_mode",
            serde_json::json!(0o10000),
        ),
        ("/changes/0/after/links", serde_json::json!(0)),
        ("/changes", serde_json::json!([])),
        (
            "/changes",
            serde_json::json!([valid["changes"][0], valid["changes"][0]]),
        ),
    ];
    for (pointer, value) in invalid {
        let mut changed = valid.clone();
        *changed.pointer_mut(pointer).unwrap() = value;
        assert!(
            FileChanges::decode("physical-tool", changed).is_err(),
            "{pointer}"
        );
    }
    let mut oversized = valid;
    oversized["changes"][0]["after"]["data"] =
        serde_json::json!("A".repeat((MAX_IMAGE_BYTES.div_ceil(3) * 4 + 4) as usize));
    assert!(FileChanges::decode("physical-tool", oversized).is_err());
}

#[test]
fn replaced_directory_entry_cannot_reuse_an_open_file_image() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    std::fs::write(&path, "same bytes").unwrap();
    let target = located(&path);
    let opened = target.open(gents_fs_runner::beneath::Access::Read).unwrap();
    let original = opened.metadata().unwrap();
    std::fs::rename(&path, root.path().join("retained-original")).unwrap();
    std::fs::write(&path, "same bytes").unwrap();
    let replacement = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    replacement
        .set_modified(original.modified().unwrap())
        .unwrap();
    let current = replacement.metadata().unwrap();
    assert_eq!(original.len(), current.len());
    assert_eq!(original.modified().unwrap(), current.modified().unwrap());
    let image = serde_json::to_value(read_open_image(&target, opened).unwrap()).unwrap();
    assert_eq!(image["reason"], "changedDuringRead");
    assert!(image.get("data").is_none());
}

#[test]
fn unlinked_directory_entry_cannot_be_reported_as_a_captured_file() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    std::fs::write(&path, "retained descriptor bytes").unwrap();
    let target = located(&path);
    let opened = target.open(gents_fs_runner::beneath::Access::Read).unwrap();
    std::fs::remove_file(&path).unwrap();
    let image = serde_json::to_value(read_open_image(&target, opened).unwrap()).unwrap();
    assert_eq!(image["reason"], "changedDuringRead");
    assert!(image.get("data").is_none());
}

#[cfg(unix)]
#[test]
fn changed_inode_metadata_is_detected_with_unchanged_modification_time() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("file");
    std::fs::write(&path, "original").unwrap();
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    let before = file.metadata().unwrap();
    std::fs::hard_link(&path, root.path().join("temporary-link")).unwrap();
    let after = file.metadata().unwrap();
    assert!(!image_metadata_unchanged(&before, &after).unwrap());
}
