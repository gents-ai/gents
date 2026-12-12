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
    "source build ID  set: as create, to save and build in one call; options.case: one case, for its whole output; options.install: install a verified plugin or page build at once, or preview a view's install",
    "source run ID  options.input; runs a verified plugin or lens build once without installing it; options.inverse runs a lens backwards",
    "source preview install ID  what an install would publish, with its digest",
    "source install ID  options.digest from the preview",
    "source receipts ID  options: phase (build|install|retire), limit",
];

pub(crate) const NOTES: &str = "A build reads the files as they are, compiles them offline in the command sandbox, seals the result, then runs each tests/NAME.json case against the sealed bytes. Only a verified build installs, and only while the files are unchanged: any write after it needs another build. An install publishes the sealed build and moves the pin of each Tools that selected the replaced build in one transaction (listed in pins_moved / selections_moved), or publishes nothing. A plugin installed is not selected: pack wire node/ID selects it. Lens, page and view builds run in process; a view, and a collection update that binds a migration lens, need the schema tool; a lens is installed only by what binds it.";

pub(crate) const NEXT: &str =
    "[\"help\",\"source\",KIND] for the spec, file layout and case shape of plugin, lens, page or view.";

const PLUGIN: &str = "source plugin: a workspace of kind plugin builds to the plugin node/ID.
spec: {language: js|ts|rust|..., entry?: PATH (default src/main.EXT), description?, input_schema?: JSON Schema, data?: {collections: [application collections], ops: [query|insert|update|delete], stamped?: {FIELD: caller_did|session_id|request_doc_id|tool_call_doc_id|job_row_doc_id|chain_root_doc_id}}}
Files: the entry file; other files under src/ are its modules; tests/NAME.json is one case: {\"input\": JSON, \"expect\": JSON}, compared with the plugin's whole output. JS/TS plugins compile offline without an external javy toolchain and accept module.exports, export default, or export function main.
Verdicts: verified (installable); no_cases (add a case); compile_failed; checks_failed; cases_failed; restricted (options.case ran one case: never installable).
Compiling needs self_config.enable_pack_authority; installing needs self_config.enable_pack_install.
Recipe:
  1 {\"argv\":[\"source\",\"build\"],\"target_id\":\"double\",\"set\":{\"kind\":\"plugin\",\"spec\":{\"language\":\"js\",\"input_schema\":{\"type\":\"object\",\"properties\":{\"n\":{\"type\":\"number\"}},\"required\":[\"n\"]}},\"files\":{\"src/main.js\":\"module.exports = (input) => ({ n: input.n * 2 });\",\"tests/two.json\":\"{\\\"input\\\":{\\\"n\\\":2},\\\"expect\\\":{\\\"n\\\":4}}\"}}}
  2 {\"argv\":[\"source\",\"preview\",\"install\"],\"target_id\":\"double\"}
  3 {\"argv\":[\"source\",\"install\"],\"target_id\":\"double\",\"options\":{\"digest\":\"<digest from 2>\"}}
  4 {\"argv\":[\"pack\",\"wire\",\"node/double\"]}
Next: [\"source\",\"show\",ID] reads the newest build receipt and whether it is current.";

const LENS: &str = "source lens: a WebAssembly lens DefraDB runs over documents, for a migration or a view.
spec: {mode: preset|module, use: migration|view, preset?: copy|rename|remove|set_default|filter, entry?: PATH (module; default src/lens.wat, text or binary), arguments?: JSON, inverse?: bool}
Preset arguments: copy, rename {src, dst}; remove {target}; set_default {dst, value}; filter {src, value} (view only). copy and rename ship an inverse.
tests/NAME.json: {\"input\": [DOC], \"expect\": [DOC], \"roundtrip\"?: true}. A migration case must keep each document and its _docID.
The build checks the module's imports and exports, seals it, then runs the cases against the sealed module. Its artifact_digest is the lens ID a view or migration pins.
Use: a view binds it with spec.lens {source, cid}; the schema tool applies a migration lens with collection update options.migration {\"Lenses\":[{\"Source\":ID}]}. source install does not install a lens alone: the view or migration that binds it publishes it.";

const PAGE: &str = "source page: an ES module, TypeScript, or JSX page (and stylesheet) installed as the Page document ID.
spec: {entry: PATH, css?: PATH, display_name?, data?: [{surface, tools}]}
entry may be .js, .mjs, .tsx, .ts, .jsx or .mts and import relative files in the workspace; non-plain entries and multi-file graphs compile in-process via oxc into one flat ESM module (no dynamic import(), cycle, or top-level await).
The module's default export is {id: ID, name, register}; external imports allow only @gents/ux-sdk, react and react/jsx-runtime; compiled module and css are each at most 1 MiB. No case is required.
source build ID with options.install installs a verified build at once; source install replaces the page's module and css.";

const VIEW: &str = "source view: a DefraDB view over application collections, optionally read through a lens.
spec: {query: GRAPHQL, sdl: SDL, lens?: {source: LENS, cid: LENS_ID}} with the lens built for use view.
tests/NAME.json: {\"documents\": {COLLECTION: [DOC]}, \"expect\": [DOC]}, run against a private copy of the source collections.
ACP rules: no view or @downsample target may carry @policy. Over a source (or joined/parent/@chunk) collection with @policy, only a virtual view (@materialized(if: false)) is admitted (never materialized, @downsample, or reading through an existing materialized/downsample copy).
Install creates the lens and the view in one transaction and needs the get-collection and add-view (and add-lens) node permissions.";

/// The help topic a workspace kind names.
pub(crate) fn topic(kind: &str) -> Option<String> {
    match kind {
        "plugin" => Some(PLUGIN.to_owned()),
        "lens" => Some(LENS.to_owned()),
        "page" => Some(PAGE.to_owned()),
        "view" => Some(VIEW.to_owned()),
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
