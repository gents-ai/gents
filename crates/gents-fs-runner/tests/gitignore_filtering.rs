use gents_fs_runner::execute_request_with_base;
use gents_fs_runner::protocol::{GrepArgs, ListFilesArgs, NativeFsRunnerRequest};
use serde_json::Value;

use crate::support;
use support::{run_glob, unique_root};

#[test]
fn walk_respects_gitignore_in_walked_tree() {
    let root = unique_root("basic");
    std::fs::write(root.join(".gitignore"), "junk/\n").unwrap();
    std::fs::create_dir_all(root.join("junk")).unwrap();
    std::fs::write(root.join("junk/hit.txt"), "needle\n").unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/hit.txt"), "needle\n").unwrap();

    let glob_value = run_glob(&root, "**/*.txt");
    let grep_output = execute_request_with_base(
        root.clone(),
        None,
        NativeFsRunnerRequest::Grep(GrepArgs {
            pattern: "needle".to_string(),
            path: None,
            case_sensitive: true,
            max_matches: 100,
            raw_json: true,
            max_entries_visited: None,
            max_bytes_read: None,
            max_wall_ms: None,
        }),
    )
    .unwrap();
    let grep_value: Value = serde_json::from_str(&grep_output).unwrap();

    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(glob_value["returned_count"], 1, "{glob_value}");
    assert_eq!(glob_value["matches"][0]["path"], "src/hit.txt");
    assert_eq!(grep_value["returned_count"], 1, "{grep_value}");
    assert_eq!(grep_value["matches"][0]["path"], "src/hit.txt");
}

#[test]
fn gitignore_negation_is_honored() {
    let root = unique_root("negation");
    std::fs::write(root.join(".gitignore"), "*.log\n!keep.log\n").unwrap();
    std::fs::write(root.join("drop.log"), "x").unwrap();
    std::fs::write(root.join("keep.log"), "x").unwrap();

    let value = run_glob(&root, "**/*.log");

    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(value["returned_count"], 1, "{value}");
    assert_eq!(value["matches"][0]["path"], "keep.log");
}

#[test]
fn nested_gitignore_scopes_to_its_directory() {
    let root = unique_root("nested");
    std::fs::create_dir_all(root.join("sub/local")).unwrap();
    std::fs::write(root.join("sub/.gitignore"), "local/\n").unwrap();
    std::fs::write(root.join("sub/local/a.txt"), "x").unwrap();
    std::fs::create_dir_all(root.join("local")).unwrap();
    std::fs::write(root.join("local/b.txt"), "x").unwrap();

    let value = run_glob(&root, "**/*.txt");

    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(value["returned_count"], 1, "{value}");
    assert_eq!(value["matches"][0]["path"], "local/b.txt");
}

#[test]
fn dotfiles_remain_visible_to_walks_and_listings() {
    let root = unique_root("dotfiles");
    std::fs::create_dir_all(root.join(".github/workflows")).unwrap();
    std::fs::write(root.join(".github/workflows/ci.yml"), "x").unwrap();

    let glob_value = run_glob(&root, ".github/workflows/*.yml");
    let list_output = execute_request_with_base(
        root.clone(),
        None,
        NativeFsRunnerRequest::ListFiles(ListFilesArgs {
            path: None,
            recursive: false,
            max_entries: 100,
            raw_json: true,
            max_entries_visited: None,
            max_wall_ms: None,
        }),
    )
    .unwrap();
    let list_value: Value = serde_json::from_str(&list_output).unwrap();

    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(glob_value["returned_count"], 1, "{glob_value}");
    let entries = list_value["entries"].as_array().unwrap();
    assert!(
        entries.iter().any(|entry| entry["path"] == ".github"),
        "{entries:?}"
    );
}

#[test]
fn default_ignored_names_are_reported_only_when_the_walk_skipped_one() {
    let root = support::unique_root("default-ignored-report");
    std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
    std::fs::write(root.join("node_modules/pkg/index.js"), "needle").unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/main.rs"), "needle").unwrap();

    let skipped = support::run_grep(&root, "needle", true);
    let plain = support::run_grep(&root.join("src"), "needle", true);
    let globbed = support::run_glob(&root, "**/*.rs");

    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(skipped["returned_count"], 1, "{skipped}");
    assert_eq!(
        skipped["default_ignored"],
        serde_json::json!(["node_modules"])
    );
    assert_eq!(
        globbed["default_ignored"],
        serde_json::json!(["node_modules"])
    );
    assert!(plain.get("default_ignored").is_none(), "{plain}");
}

#[test]
fn gents_tmp_is_default_ignored_by_walks() {
    let root = unique_root("gents-tmp");
    std::fs::create_dir_all(root.join(".gents-tmp/profile")).unwrap();
    std::fs::write(root.join(".gents-tmp/profile/data.txt"), "needle\n").unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/hit.txt"), "needle\n").unwrap();

    let glob_value = run_glob(&root, "**/*.txt");
    let grep_value = support::run_grep(&root, "needle", true);

    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(glob_value["returned_count"], 1, "{glob_value}");
    assert_eq!(glob_value["matches"][0]["path"], "src/hit.txt");
    assert_eq!(
        glob_value["default_ignored"],
        serde_json::json!([".gents-tmp"])
    );
    assert_eq!(grep_value["returned_count"], 1, "{grep_value}");
    assert_eq!(grep_value["matches"][0]["path"], "src/hit.txt");
}
