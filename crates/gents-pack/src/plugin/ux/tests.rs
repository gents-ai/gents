use super::*;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("runtime CARGO_MANIFEST_DIR"),
    )
    .join("../..")
}

fn plugin_files_under(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            plugin_files_under(&path, found);
        } else if path
            .file_name()
            .is_some_and(|name| name == "plugin.js" || name == "page.js")
        {
            found.push(path);
        }
    }
}

#[test]
fn draft_module_reads_file_and_optional_sibling_css() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("page.js");
    std::fs::write(&entry, "export default { id: 'styled' }").unwrap();
    std::fs::write(dir.path().join("page.css"), ".a{color:red}").unwrap();

    let located =
        gents_fs_runner::beneath::Located::at(&entry, gents_fs_runner::beneath::Intent::Existing)
            .unwrap();
    let module = draft_module(&located).unwrap();
    assert_eq!(module.source, "export default { id: 'styled' }");
    assert_eq!(module.css.as_deref(), Some(".a{color:red}"));
    assert!(module.digest.starts_with("sha256:"));
}

#[test]
fn lint_file_reports_js_and_sibling_css_findings() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("page.js");
    std::fs::write(
        &entry,
        "export default { id: 'styled', register() { eval('1') } }",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("page.css"),
        ".a { color: var(--background) }",
    )
    .unwrap();

    let located =
        gents_fs_runner::beneath::Located::at(&entry, gents_fs_runner::beneath::Intent::Existing)
            .unwrap();
    let findings = lint_file(&located).unwrap();
    assert!(findings.iter().any(|f| f.rule == "dynamic code"));
    assert!(findings
        .iter()
        .any(|f| f.rule == "undefined css token" && f.stylesheet));
}

/// Every page/plugin example this repository ships has to pass the static lint.
#[test]
fn every_shipped_plugin_passes_the_lint() {
    let root = repo_root();
    let mut plugins = vec![root.join("apps/gents-desktop/src/ui/ux-plugins/hello/plugin.js")];
    plugin_files_under(&root.join("examples/ux-plugins"), &mut plugins);
    for plugin in plugins {
        let source = std::fs::read_to_string(&plugin).unwrap();
        let css = std::fs::read_to_string(plugin.with_extension("css")).ok();
        let findings = lint::lint_plugin(&source, css.as_deref());
        assert!(
            findings.is_empty(),
            "{}:\n{}",
            plugin.display(),
            lint::describe(&findings)
        );
    }
}

#[test]
fn the_sdk_reference_carries_the_skeleton_and_every_token() {
    assert!(reference::SDK_REFERENCE.contains("export default {"));
    assert!(reference::SDK_REFERENCE.contains("ctx.registerMany"));
    assert!(reference::SDK_REFERENCE.contains("useQuery(ctx, surface, tool, options?)"));
    let tokens: Vec<&str> = reference::frame_tokens().collect();
    assert!(tokens.contains(&"--bg"));
    for token in tokens {
        assert!(reference::SDK_REFERENCE.contains(token), "{token}");
    }
}

/// The index is what every page author reads; a section is what one block
/// costs. Ceilings sit a little above the generated sizes.
#[test]
fn the_sdk_reference_is_an_index_and_one_section_per_export() {
    let index = reference::sdk_index();
    assert!(index.contains("export default {") && index.contains("ctx.registerMany"));
    assert!(
        index.contains("`gents config pack ux lint` refuses raw hex"),
        "{index}"
    );
    assert!(
        !index.contains("<!--") && !index.contains("\n### "),
        "{index}"
    );
    assert!(index.len() <= 4_800, "the index is {} chars", index.len());
    let sections: Vec<_> = reference::sdk_sections().collect();
    assert!(sections.len() > 50, "{}", sections.len());
    for (name, section) in &sections {
        assert_eq!(reference::sdk_section(name), Some(*section));
        assert!(
            !section.is_empty() && !section.contains("### "),
            "{section}"
        );
        if *name == "tokens" {
            assert!(section.len() <= 2_800, "tokens is {} chars", section.len());
            continue;
        }
        assert!(
            index.contains(&format!("`{name}`")) || index.contains(&format!("`{name}(")),
            "{name} is missing from the index"
        );
        assert!(section.len() <= 600, "{name} is {} chars", section.len());
    }
    assert!(
        reference::sdk_section("table").is_some(),
        "names ignore case"
    );
    assert!(reference::sdk_section("Chart").is_none());
}
