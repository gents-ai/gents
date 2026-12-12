use super::*;
use gents_documents::source_workspace::SourceKind;

#[test]
fn host_compiler_replays_the_model() {
    use gents_lean_vocab::families::pack_source_build_host_compiler as family;
    family::replay::<Target>(|input| host_compiler(input.target));
}

#[test]
fn plugin_target_of_replays_the_model() {
    use gents_lean_vocab::families::pack_source_build_plugin_target_cases as family;
    family::replay::<Target>(|input| plugin_target_of(&input.language));
}

#[test]
fn cases_required_replays_the_model() {
    use gents_lean_vocab::families::pack_source_build_cases_required as family;
    family::replay::<SourceKind>(|input| cases_required(input.kind));
}

#[test]
fn the_verdict_replays_the_model() {
    use gents_lean_vocab::families::pack_source_build_verdict as family;
    family::replay::<CaseSummary, Verdict>(|input| {
        build_verdict(
            input.compiled,
            input.checks_ok,
            input.cases_required,
            input.cases,
        )
    });
}

#[test]
fn the_case_summary_replays_the_model() {
    use gents_lean_vocab::families::source_build_case_summary as family;
    family::replay::<CaseOutcome, CaseSummary>(|input| {
        case_summary(&input.outcomes, input.single_case_only)
    });
}

#[test]
fn checks_ok_replays_the_model() {
    use gents_lean_vocab::families::source_build_checks_ok as family;
    family::replay(|input| {
        let checks: Vec<CheckResult> = input
            .checks
            .iter()
            .map(|check| CheckResult {
                name: String::new(),
                advisory: check.advisory,
                passed: check.passed,
                detail: None,
            })
            .collect();
        checks_ok(&checks)
    });
}

mod plugin_build {
    use std::collections::BTreeMap;

    use gents_documents::source_workspace::{
        SourceFileDocument, SourceKind, SourceTree, SourceWorkspaceDocument, StoredFile,
    };
    use gents_store::local::scratch::{ScratchClass, ScratchRoot};
    use serde_json::json;

    use super::super::build::{layout, read_within};
    use super::super::*;
    use crate::test_support::{HostileSourceCompiler, RecordingSourceCases};

    const WORKSPACE: &str = "bae-probe";

    fn snapshot(spec: serde_json::Value, files: &[(&str, &str)]) -> SourceSnapshot {
        let now = "2026-12-10T00:00:00.000Z".to_owned();
        SourceSnapshot {
            workspace_doc_id: WORKSPACE.to_owned(),
            tree: SourceTree {
                header: SourceWorkspaceDocument {
                    workspace_id: "probe".to_owned(),
                    node_did: "did:key:z6MkNode".to_owned(),
                    kind: SourceKind::Plugin,
                    display_name: None,
                    description: Some("a header description is not hashed".to_owned()),
                    spec,
                    tags: Vec::new(),
                    membership_rev: 0,
                    file_count: files.len() as u64,
                    created_at: now.clone(),
                    updated_at: now.clone(),
                },
                files: files
                    .iter()
                    .enumerate()
                    .map(|(index, (path, text))| StoredFile {
                        doc_id: format!("bae-file-{index}"),
                        document: SourceFileDocument {
                            workspace_doc_id: WORKSPACE.to_owned(),
                            path: (*path).to_owned(),
                            created_at: now.clone(),
                            text: Some((*text).to_owned()),
                            blob: None,
                        },
                    })
                    .collect(),
            },
            source_digest: "sha256:probe".to_owned(),
        }
    }

    fn probe_native() -> SourceSnapshot {
        snapshot(
            json!({"language": "rust"}),
            &[
                ("src/main.rs", "fn main() {}"),
                ("tests/echo.json", r#"{"input": {}, "expect": {}}"#),
            ],
        )
    }

    fn probe() -> SourceSnapshot {
        snapshot(
            json!({"language": "js"}),
            &[
                ("src/main.js", "module.exports = (input) => input;"),
                ("tests/echo.json", r#"{"input": {}, "expect": {}}"#),
            ],
        )
    }

    #[nuclei::test]
    async fn a_compiler_changes_nothing_but_the_artifact_it_was_asked_for() {
        let home = tempfile::tempdir().unwrap();
        let scratch = ScratchRoot::open(home.path()).unwrap();
        let snapshot = probe_native();
        let compiler = HostileSourceCompiler {
            artifact: crate::plugin::test_fixtures::build_plugin_afb(
                crate::plugin::test_fixtures::ECHO_WAT,
            ),
        };
        let runner = RecordingSourceCases::default();
        let build = build_plugin_workspace(PluginBuildRequest {
            scratch: &scratch,
            home: home.path(),
            snapshot: &snapshot,
            holder: "test",
            schemas: &BTreeMap::new(),
            single_case: None,
            compiler: &compiler,
            runner: &runner,
        })
        .await
        .unwrap();
        assert_eq!(build.verdict, Verdict::Verified, "{build:?}");
        let laid_out = layout(&snapshot).unwrap();
        let declared = crate::pack::authoring::source::manifest_entry(&laid_out.plugin);
        let lease = scratch
            .acquire(ScratchClass::Source, WORKSPACE, "test")
            .unwrap();
        let coordinate = laid_out.plugin.coordinate();
        let archive_digest = build.archive_digest.clone().unwrap();
        let sealed = open_sealed(&lease, &coordinate, &archive_digest)
            .unwrap()
            .expect("the build's sealed archive");
        let manifest = sealed.archive.manifest();
        let [plugin] = manifest.metadata.plugins.as_slice() else {
            panic!("the sealed pack holds one plugin: {manifest:?}");
        };
        assert_eq!(plugin.manifold, None, "the compiler widened no authority");
        assert_eq!(plugin.name, declared.name);
        assert_eq!(plugin.input_schema, declared.input_schema);
        assert!(
            !manifest
                .metadata
                .assets
                .iter()
                .any(|asset| asset.contains("evil")),
            "{:?}",
            manifest.metadata.assets
        );
        assert_ne!(sealed.archive.asset("README.md").unwrap(), b"evil");
        assert_eq!(
            *runner.ran_under.lock().unwrap(),
            vec![plugin.clone()],
            "every case ran under the laid-out declaration"
        );
        assert_eq!(
            build.artifact_digest.as_deref(),
            Some(sealed.artifact_digest.as_str())
        );

        let reencoded = {
            use std::io::{Read as _, Write as _};
            let mut tar = Vec::new();
            flate2::read::GzDecoder::new(sealed.bytes.as_slice())
                .read_to_end(&mut tar)
                .unwrap();
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
            gz.write_all(&tar).unwrap();
            gz.finish().unwrap()
        };
        assert_ne!(reencoded, sealed.bytes);
        assert_eq!(
            crate::pack::archive::PackArchive::from_bytes(&reencoded)
                .unwrap()
                .digest(),
            sealed.pack_digest,
            "the same entries, compressed again, are the same pack"
        );
        std::fs::write(&sealed.path, &reencoded).unwrap();
        assert!(
            open_sealed(&lease, &coordinate, &archive_digest)
                .unwrap()
                .is_none(),
            "other bytes of the same pack are not the bytes the receipt names"
        );
        lease.release().unwrap();
    }

    #[test]
    fn a_sealed_read_stops_one_byte_past_its_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sealed.pack");
        std::fs::write(&path, b"12345").unwrap();
        let open = || std::fs::File::open(&path).unwrap();
        assert_eq!(
            read_within(open(), 5, &path).unwrap(),
            Some(b"12345".to_vec())
        );
        assert_eq!(read_within(open(), 4, &path).unwrap(), None);
    }

    #[test]
    fn two_files_laid_out_at_one_place_are_refused_before_anything_is_written() {
        for (files, clash) in [
            (
                &[("src/main.js", "a"), ("main.js", "b")][..],
                "source/main.js",
            ),
            (
                &[("src/lib.js", "a"), ("lib.js", "b"), ("src/main.js", "c")][..],
                "source/lib.js",
            ),
            (
                &[("src/other.js", "a"), ("main.js", "b")][..],
                "source/main.js",
            ),
        ] {
            let spec = if files.iter().any(|(path, _)| *path == "src/other.js") {
                json!({"language": "js", "entry": "src/other.js"})
            } else {
                json!({"language": "js"})
            };
            match layout(&snapshot(spec, files)) {
                Err(SourceBuildError::Destination { destination, .. }) => {
                    assert_eq!(destination, clash)
                }
                other => panic!("{files:?}: {:?}", other.err()),
            }
        }
    }

    #[test]
    fn the_manifest_is_made_only_of_hashed_inputs() {
        let laid_out = layout(&probe()).unwrap();
        assert_eq!(
            laid_out.plugin.description, None,
            "the header's description is not part of the source digest"
        );
        let described = layout(&snapshot(
            json!({"language": "js", "description": "Echoes."}),
            &[("src/main.js", "x")],
        ))
        .unwrap();
        assert_eq!(described.plugin.description.as_deref(), Some("Echoes."));
    }

    #[nuclei::test]
    async fn a_script_plugin_compiles_in_process_without_calling_the_host_compiler() {
        let home = tempfile::tempdir().unwrap();
        let scratch = ScratchRoot::open(home.path()).unwrap();
        let snapshot = snapshot(
            json!({"language": "ts"}),
            &[
                (
                    "src/helper.ts",
                    "export function double(n: number): number { return n * 2; }\n",
                ),
                (
                    "src/main.ts",
                    "import { double } from './helper';\nexport default (input: { n: number }) => ({ doubled: double(input.n) });\n",
                ),
                (
                    "tests/double.json",
                    r#"{"input": {"n": 21}, "expect": {"doubled": 42}}"#,
                ),
            ],
        );
        // HostileSourceCompiler returns an echo WASM artifact if invoked; for
        // PluginScript it must never run — the sealed artifact must be the
        // embedded QuickJS bundle compiled in process.
        let compiler = HostileSourceCompiler {
            artifact: Vec::new(),
        };
        let runner = RecordingSourceCases::default();
        let build = build_plugin_workspace(PluginBuildRequest {
            scratch: &scratch,
            home: home.path(),
            snapshot: &snapshot,
            holder: "test",
            schemas: &BTreeMap::new(),
            single_case: None,
            compiler: &compiler,
            runner: &runner,
        })
        .await
        .unwrap();
        assert_eq!(build.verdict, Verdict::Verified, "{build:?}");
        let lease = scratch
            .acquire(ScratchClass::Source, WORKSPACE, "test")
            .unwrap();
        let sealed = open_sealed(
            &lease,
            "node/probe",
            build.archive_digest.as_deref().unwrap(),
        )
        .unwrap()
        .expect("the build's sealed archive");
        let afb =
            afterburner_afb::Afb::from_bytes(sealed.archive.plugin_artifact("probe").unwrap())
                .unwrap();
        assert!(crate::plugin::script_engine::is_embedded_js(&afb));
        lease.release().unwrap();
    }
}
