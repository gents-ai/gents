//! The help of `config source`: one grant-scoped page, and one topic per
//! workspace kind.

use std::fmt::Write as _;

use serde_json::{json, Value};

#[derive(Clone, Copy)]
pub(crate) struct SourceHelpGrants {
    pub(crate) preview: bool,
    pub(crate) pack_install: bool,
    pub(crate) pack_authority: bool,
    pub(crate) schema_tool: bool,
    pub(crate) renders: bool,
}

pub(crate) const WHAT: &str = "a source workspace held on this node as documents: a header (kind, spec, tags) and files by path (tools grant). The node builds it, attests the build with a receipt, and installs only what its receipt names.";

pub(crate) const COMMANDS: &[&str] = &[
    "source list  options: kind, tag (repeatable; all match), limit, cursor",
    "source get ID  header, files, source digest, newest build and install receipts",
    "source create ID  set: kind (plugin|lens|page|view), spec, files {PATH: TEXT}, description, display_name, tags",
    "source update ID  set: spec, files, description, display_name, tags; clear: description, display_name, tags",
    "source preview delete ID  plan_digest to authorize delete",
    "source delete ID  options.digest from preview delete; installed outputs stay installed",
    "source tag|untag ID TAG... | source grant|revoke ID DID",
    "source file list|read|edit|delete ID [PATH]  read: offset/limit; edit: old/new/replace-all",
    "source file write ID PATH  set.text, or set.base64 for bytes",
    "source build ID  set: save first, then build; options: case, install",
    "source run ID  options.input (and options.inverse for a lens); dry-runs a verified build once (no DB writes or receipt)",
    "source preview install ID  what an install publishes, with its digest",
    "source install ID  options.digest from preview install",
    "source receipts ID  options: phase (build|install|retire), limit",
];

pub(crate) const NOTES: &str = "JS/TS plugins, lenses, pages and views compile in process (no enable_pack_authority); native plugins (e.g. rust) compile offline in the command sandbox and need self_config.enable_pack_authority. A build seals the result and runs tests/NAME.json cases against the sealed bytes; only a verified build installs while files are unchanged. Installing a plugin moves pins on Tools selecting the replaced build in one transaction (selections_moved).";

pub(crate) const NEXT: &str =
    "[\"help\",\"source\",KIND] for the spec, file layout and case shape of plugin, lens, page or view.";

pub(crate) fn render_page(grants: SourceHelpGrants) -> String {
    let mut out = format!("source: {WHAT}\n");
    for line in COMMANDS {
        if !grants.preview && line.starts_with("source preview ") {
            continue;
        }
        let _ = writeln!(out, "  {line}");
    }
    let _ = write!(out, "{NOTES}");
    if grants.pack_install {
        out.push_str(" Installed plugins are not selected: pack wire node/ID selects one.");
    } else {
        out.push_str(" Installing plugins needs self_config.enable_pack_install.");
    }
    if !grants.schema_tool {
        out.push_str(" Views and migration lenses need built_ins.enable_schema_tool.");
    } else {
        out.push_str(" A lens is installed only by the view or migration that binds it.");
    }
    out.push('\n');
    let _ = writeln!(
        out,
        "Recipe: write, build and install a plugin from a source workspace"
    );
    for (index, (call, then)) in recipe().iter().enumerate() {
        let rendered = serde_json::to_string(
            &gents_session::session::output_render::Ordered::reading_order(
                call.clone(),
                &["argv", "target_id", "options", "set", "clear"],
            ),
        )
        .unwrap_or_default();
        let _ = writeln!(out, "  {} {rendered}", index + 1);
        if let Some(then) = then {
            let _ = writeln!(out, "     then {then}");
        }
    }
    let _ = write!(out, "Next: {NEXT}");
    out
}

/// The help topic a workspace kind names, scoped to the caller's grants.
pub(crate) fn topic(kind: &str, grants: SourceHelpGrants) -> Option<String> {
    Some(match kind {
        "plugin" => {
            let authority_note = if grants.pack_authority {
                "JS/TS plugins compile in process (no enable_pack_authority needed); native plugins (e.g. rust) compile in the command sandbox (enable_pack_authority held)."
            } else {
                "JS/TS plugins compile in process (no enable_pack_authority needed); native plugins (e.g. rust) require self_config.enable_pack_authority (not granted here)."
            };
            let install_note = if grants.pack_install {
                "Installing needs self_config.enable_pack_install (granted); select with pack wire node/ID."
            } else {
                "Installing needs self_config.enable_pack_install (not granted here)."
            };
            format!(
                "source plugin: a workspace of kind plugin builds to the plugin node/ID.\n\
spec: {{language: js|ts|rust|..., entry?: PATH (default src/main.EXT), description?, input_schema?: JSON Schema, data?: {{collections: [application collections], ops: [query|insert|update|delete], stamped?: {{FIELD: caller_did|session_id|request_doc_id|tool_call_doc_id|job_row_doc_id|chain_root_doc_id}}}}}}\n\
Data wire contract (when spec.data is declared): query live rows by returning {{\"data_calls\":{{\"requests\":[{{\"id\":ID,\"query\":{{\"collection\":NAME,\"filter\":{{...}},\"order\"?:{{...}},\"limit\":N,\"offset\"?:N,\"fields\":[...]}}}}],\"state\"?:JSON}}}} (filter values accept \"$caller.did\"); the host re-invokes the plugin with {{\"data_results\":{{ID:{{\"result\":{{\"rows\":[...]}}}}|{{\"error\":STR}}}},\"state\"?:JSON}}. Mutate rows by returning {{\"writes\":[{{\"op\":\"insert\"|\"update\"|\"delete\",\"collection\":NAME,\"doc_id\"?:ID,\"fields\":{{...}},\"on_conflict\"?:\"ignore\"|\"fail\"}}]}} (omit data.stamped fields; the host fills them).\n\
Files: the entry file; other files under src/ are its modules; tests/NAME.json is one case: {{\"input\": JSON, \"expect\": JSON}}, compared with the plugin's whole output. Cases run single-round without DefraDB (assert data_calls output in round 1 and pass mocked data_results in input for round 2; test live DB after install with plugin run). JS/TS plugins compile in process via oxc + QuickJS WASM (no javy) and accept module.exports, export default, or export function main.\n\
Verdicts: verified (installable); no_cases (add a case); compile_failed; checks_failed; cases_failed; restricted (options.case ran one case: never installable).\n\
{authority_note} {install_note}\n\
Recipe:\n\
  1 {{\"argv\":[\"source\",\"build\"],\"target_id\":\"double\",\"set\":{{\"kind\":\"plugin\",\"spec\":{{\"language\":\"js\",\"input_schema\":{{\"type\":\"object\",\"properties\":{{\"n\":{{\"type\":\"number\"}}}},\"required\":[\"n\"]}}}},\"files\":{{\"src/main.js\":\"module.exports = (input) => ({{ n: input.n * 2 }});\",\"tests/two.json\":\"{{\\\"input\\\":{{\\\"n\\\":2}},\\\"expect\\\":{{\\\"n\\\":4}}}}\"}}}}}}\n\
  2 {{\"argv\":[\"source\",\"preview\",\"install\"],\"target_id\":\"double\"}}\n\
  3 {{\"argv\":[\"source\",\"install\"],\"target_id\":\"double\",\"options\":{{\"digest\":\"<digest from 2>\"}}}}\n\
  4 {{\"argv\":[\"pack\",\"wire\",\"node/double\"]}}\n\
Next: [\"source\",\"get\",ID] reads the newest build receipt and whether it is current."
            )
        }
        "lens" => {
            let schema_note = if grants.schema_tool {
                "the schema tool applies a migration lens with collection update options.migration {\"lenses\":[{\"source\":ID}]}."
            } else {
                "applying a migration lens or installing a view needs built_ins.enable_schema_tool (not granted here); collection update takes options.migration {\"lenses\":[{\"source\":ID}]}."
            };
            format!(
                "source lens: a WebAssembly lens DefraDB runs over documents, for a migration or a view.\n\
spec: {{mode: preset|module, use: migration|view, preset?: copy|rename|remove|set_default|filter, entry?: PATH (module; default src/lens.wat, text or binary), arguments?: JSON, inverse?: bool}}\n\
Preset arguments: copy, rename {{src, dst}}; remove {{target}}; set_default {{dst, value}}; filter {{src, value}} (view only). copy and rename ship an inverse.\n\
tests/NAME.json: {{\"input\": [DOC], \"expect\": [DOC], \"roundtrip\"?: true}}. A migration case must keep each document and its _docID.\n\
The build checks the module's imports and exports in process, seals it, then runs the cases against the sealed module. Its artifact_digest is the lens ID a view or migration pins.\n\
Use: a view binds it with spec.lens {{source, cid}}; {schema_note} source install does not install a lens alone: the view or migration that binds it publishes it."
            )
        }
        "page" => {
            let check_note = if grants.renders {
                "After install, verify with ux preview page/ID."
            } else {
                "After install, verify with page lint ID (this build has no page renderer)."
            };
            format!(
                "source page: an ES module, TypeScript, or JSX page (and stylesheet) installed as the Page document ID.\n\
spec: {{entry: PATH, css?: PATH, display_name?, data?: [{{surface, tools}}]}}\n\
entry may be .js, .mjs, .tsx, .ts, .jsx or .mts and import relative files in the workspace; non-plain entries and multi-file graphs compile in process via oxc into one flat ESM module (no dynamic import(), cycle, or top-level await).\n\
The module's default export is {{id: ID, name, register}}; external imports allow only @gents/ux-sdk, react and react/jsx-runtime; compiled module and css are each at most 1 MiB. No case is required.\n\
source build ID with options.install installs a verified build at once; source install replaces the page's module and css. {check_note}"
            )
        }
        "view" => {
            let schema_note = if grants.schema_tool {
                "Install creates the lens and the view in one transaction and needs the get-collection and add-view (and add-lens) node permissions. Query the installed view with db {\"argv\":[\"query\",\"find\"],\"options\":{\"collection\":COLLECTION,\"fields\":[\"FIELD\"]}}."
            } else {
                "Installing a view needs built_ins.enable_schema_tool (not granted here) plus the get-collection and add-view (and add-lens) node permissions."
            };
            format!(
                "source view: a DefraDB view over application collections, optionally read through a lens.\n\
spec: {{query: GRAPHQL, sdl: SDL, lens?: {{source: LENS, cid: LENS_ID}}}} with the lens built for use view.\n\
tests/NAME.json: {{\"documents\": {{COLLECTION: [DOC]}}, \"expect\": [DOC]}}, run against a private copy of the source collections.\n\
ACP rules: no view or @downsample target may carry @policy. Over a source (or joined/parent/@chunk) collection with @policy, only a virtual view (@materialized(if: false)) is admitted (never materialized, @downsample, or reading through an existing materialized/downsample copy).\n\
{schema_note}"
            )
        }
        _ => return None,
    })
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
