//! The help of `config source`: one page, and one topic per workspace kind.

use serde_json::{json, Value};

pub(crate) const WHAT: &str = "a source workspace held on this node as documents: a header (kind, spec, tags) and files by path (tools grant). The node builds it, attests the build with a receipt, and installs only the build its receipt names.";

pub(crate) const COMMANDS: &[&str] = &[
    "source list  options: kind, tag (repeatable; all must match), limit",
    "source show ID  header, files, source digest, newest build and install receipts",
    "source create ID  set: kind (plugin|lens|page|view), spec, files {PATH: TEXT}, description, display_name, tags",
    "source update ID  set/clear: spec, description, display_name, tags",
    "source delete ID  deletes the workspace and its files; what was installed from it stays installed",
    "source tag|untag ID TAG...",
    "source grant|revoke ID DID  lets another actor read the workspace",
    "source file list ID",
    "source file read ID PATH  options: offset, limit (lines)",
    "source file write ID PATH  set.text, or set.base64 for bytes",
    "source file edit ID PATH  options: old, new, replace-all",
    "source file delete ID PATH",
    "source build ID  set: as create, to save and build in one call; options.case: one case, for its whole output; options.install: install a verified plugin build at once",
    "source run ID  options.input; runs the verified build once without installing it",
    "source preview install ID  what an install would publish, with its digest",
    "source install ID  options.digest from the preview",
    "source receipts ID  options: phase (build|install|retire), limit",
];

pub(crate) const NOTES: &str = "A build reads the files as they are, compiles them offline in the command sandbox, seals the result, then runs each tests/NAME.json case against the sealed bytes. Only a verified build installs, and only while the files are unchanged: any write after it needs another build. An install publishes the sealed build and moves the pin of each Tools that selected the replaced build in one transaction, or publishes nothing. Installed is not selected: pack wire node/ID selects it. This runtime builds plugin workspaces; lens, page and view workspaces hold files and tags.";

pub(crate) const NEXT: &str =
    "[\"help\",\"source\",\"plugin\"] for the spec, file layout and case shape of a plugin.";

const PLUGIN: &str = "source plugin: a workspace of kind plugin builds to the plugin node/ID.
spec: {language: js|ts|rust|..., entry?: PATH (default src/main.EXT), description?, input_schema?: JSON Schema, data?: {collections: [application collections], ops: [query|insert|update|delete], stamped?: {FIELD: caller_did|session_id|request_doc_id|tool_call_doc_id|job_row_doc_id|chain_root_doc_id}}}
Files: the entry file; other files under src/ are its modules; tests/NAME.json is one case: {\"input\": JSON, \"expect\": JSON}, compared with the plugin's whole output.
Verdicts: verified (installable); no_cases (add a case); compile_failed; checks_failed; cases_failed; restricted (options.case ran one case: never installable).
Compiling needs self_config.enable_pack_authority; installing needs self_config.enable_pack_install.
Recipe:
  1 {\"argv\":[\"source\",\"build\"],\"target_id\":\"double\",\"set\":{\"kind\":\"plugin\",\"spec\":{\"language\":\"js\",\"input_schema\":{\"type\":\"object\",\"properties\":{\"n\":{\"type\":\"number\"}},\"required\":[\"n\"]}},\"files\":{\"src/main.js\":\"module.exports = (input) => ({ n: input.n * 2 });\",\"tests/two.json\":\"{\\\"input\\\":{\\\"n\\\":2},\\\"expect\\\":{\\\"n\\\":4}}\"}}}
  2 {\"argv\":[\"source\",\"preview\",\"install\"],\"target_id\":\"double\"}
  3 {\"argv\":[\"source\",\"install\"],\"target_id\":\"double\",\"options\":{\"digest\":\"<digest from 2>\"}}
  4 {\"argv\":[\"pack\",\"wire\",\"node/double\"]}
Next: [\"source\",\"show\",ID] reads the newest build receipt and whether it is current.";

const HELD: &str = "This runtime stores, tags and shares workspaces of this kind; it builds and installs plugin workspaces only. Keep the files here and see [\"help\",\"source\",\"plugin\"] for what a build does.";

/// The help topic a workspace kind names.
pub(crate) fn topic(kind: &str) -> Option<String> {
    match kind {
        "plugin" => Some(PLUGIN.to_owned()),
        "lens" | "page" | "view" => Some(format!("source {kind}: {HELD}")),
        _ => None,
    }
}

pub(crate) fn recipe() -> Vec<(Value, Option<&'static str>)> {
    vec![
        (
            json!({"argv":["source","build"],"target_id":"double","set":{"kind":"plugin","spec":{"language":"js"},"files":{"src/main.js":"module.exports = (input) => ({ n: input.n * 2 });","tests/two.json":"{\"input\":{\"n\":2},\"expect\":{\"n\":4}}"}}}),
            Some("a build that is not verified installs nothing; fix the file it names and build again"),
        ),
        (
            json!({"argv":["source","preview","install"],"target_id":"double"}),
            Some("source install with options.digest = the preview's digest"),
        ),
    ]
}
