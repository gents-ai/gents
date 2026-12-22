use std::path::Path;

use serde_json::json;

use super::*;

fn action<A>(root: &Path, tool: &str, arguments: &serde_json::Value) -> BindingAction
where
    A: Serialize + for<'de> serde::Deserialize<'de>,
{
    let args: A = serde_json::from_value(arguments.clone()).unwrap();
    let path = root.join(arguments["path"].as_str().unwrap());
    BindingAction::FileMutation {
        tool: tool.to_owned(),
        input_digest: sha256_hex(serde_json::to_vec(&args).unwrap()),
        existed: path.exists(),
        path,
        root: root.to_owned(),
    }
}

fn home() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

#[test]
fn an_edit_shows_the_diff_it_would_make_and_writes_nothing() {
    let (_dir, root) = home();
    std::fs::write(root.join("notes.txt"), "one\ntwo\nthree\n").unwrap();
    let arguments = json!({
        "path": "notes.txt",
        "edits": [{"old_text": "two", "new_text": "2"}],
    });
    let asked = action::<EditFileArgs>(&root, "edit", &arguments);
    assert!(previews_file_mutation(&asked));
    let diff = preview_file_mutation(&asked, &arguments.to_string()).unwrap();
    assert_eq!(
        diff,
        "@@ line 1\n     1 | one\n-    2 | two\n+    2 | 2\n     3 | three\n     4 |"
    );
    let kept = std::fs::read_to_string(root.join("notes.txt")).unwrap();
    assert_eq!(kept, "one\ntwo\nthree\n");
}

#[test]
fn a_write_shows_every_line_of_a_new_file_and_only_the_changed_ones_of_another() {
    let (_dir, root) = home();
    let arguments = json!({"path": "new.txt", "content": "a\nb\n"});
    let asked = action::<WriteFileArgs>(&root, "write", &arguments);
    let diff = preview_file_mutation(&asked, &arguments.to_string()).unwrap();
    assert_eq!(diff, "@@ line 1\n+    1 | a\n+    2 | b\n     1 |");
    assert!(!root.join("new.txt").exists());

    std::fs::write(root.join("new.txt"), "a\nc\n").unwrap();
    let diff = preview_file_mutation(&asked, &arguments.to_string()).unwrap();
    assert_eq!(
        diff,
        "@@ line 1\n     1 | a\n-    2 | c\n+    2 | b\n     3 |"
    );

    std::fs::write(root.join("new.txt"), "a\nb\n").unwrap();
    let same = preview_file_mutation(&asked, &arguments.to_string()).unwrap_err();
    assert_eq!(same.to_string(), "the file would stay as it is");
}

#[test]
fn arguments_the_approval_was_not_asked_for_are_refused() {
    let (_dir, root) = home();
    let asked_for = json!({"path": "new.txt", "content": "a\n"});
    let asked = action::<WriteFileArgs>(&root, "write", &asked_for);
    let other = json!({"path": "new.txt", "content": "b\n"});
    let refused = preview_file_mutation(&asked, &other.to_string()).unwrap_err();
    assert_eq!(
        refused.to_string(),
        "the recorded call is not the one this approval was asked for"
    );
}
