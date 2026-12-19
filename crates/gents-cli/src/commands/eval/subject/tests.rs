use serde::Serialize;
use serde_json::Value;

use super::*;
use crate::commands::init::default_packs::tests::{
    borrowed, explained_engineer, fixture_archives, init_args, BUNDLE,
};
use crate::commands::init::default_packs::InitEntryPoint;
use gents_eval::runner::embedded::executor::install_subject_for_tests;
use gents_eval::runner::Isolation;

/// The tools a trial gives its Engineer and those it hides equal what
/// `gents init --engineer` gives the Engineer of a fresh home from the same
/// core pack archives, with host bash and background processes where command
/// execution is allowed, and without exactly those where it is off. The
/// Engineer's own Context and Tools documents match too, but for the ids,
/// node and root the trial binds.
#[nuclei::test]
async fn the_trial_engineer_is_the_engineer_init_makes() {
    let archives = fixture_archives().await;
    let archives = borrowed(&archives);
    let product = tempfile::tempdir().unwrap();
    let initialized = crate::commands::init::init_home_with_core_packs(
        init_args(product.path(), &[]),
        BUNDLE,
        &archives,
        InitEntryPoint::Cli,
    )
    .await
    .unwrap();
    assert_eq!(
        initialized["default_packs"]["not_installed"],
        serde_json::json!([]),
        "{initialized}"
    );
    let (default, default_context, default_tools) = explained_engineer(product.path()).await;
    let command_tools: Vec<&str> = default
        .included
        .get("background_process")
        .into_iter()
        .flatten()
        .chain(
            default
                .included
                .get("host")
                .into_iter()
                .flatten()
                .filter(|name| name.as_str() == "bash"),
        )
        .map(String::as_str)
        .collect();
    assert!(
        command_tools.contains(&"bash") && command_tools.len() > 1,
        "a fresh Engineer runs commands and background processes: {:?}",
        default.tool_names
    );

    let core_packs: Vec<String> = BUNDLE
        .packs()
        .iter()
        .map(|pack| pack.coordinate.to_owned())
        .collect();
    for (mode, host_bash, isolation) in [
        (
            CommandExecutionArg::Unrestricted,
            true,
            Isolation::Contained,
        ),
        (CommandExecutionArg::Off, false, Isolation::Embedded),
    ] {
        let dir = tempfile::tempdir().unwrap();
        for (path, bytes) in engineer_subject(mode).unwrap() {
            let destination = dir.path().join(path);
            std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
            std::fs::write(destination, bytes).unwrap();
        }
        let trial = install_subject_for_tests(
            dir.path(),
            SLOT,
            &core_packs,
            &[],
            &archives,
            host_bash,
            isolation,
        )
        .await
        .unwrap();
        let access = trial.home.client_access(&trial.evaluator_did).unwrap();
        let owner = trial.home.did().to_owned();
        let explained = crate::commands::tools::explain_agent(
            &access,
            &owner,
            &trial.agent_did,
            &trial.tool_ceiling,
        )
        .await
        .unwrap();
        let (context, tools) = access
            .transact_readonly("test.subject.documents", |txn| {
                let (owner, agent) = (&owner, &trial.agent_did);
                Box::pin(async move {
                    gents_documents::load_agent_context_and_tools_in_txn(txn, owner, agent).await
                })
            })
            .await
            .unwrap();
        trial.home.node.shutdown().await.unwrap();

        let mut expected: Vec<&str> = default
            .tool_names
            .iter()
            .map(String::as_str)
            .filter(|name| host_bash || !command_tools.contains(name))
            .collect();
        if !host_bash {
            if let Some(read_idx) = expected.iter().position(|name| *name == "read") {
                expected.insert(read_idx + 1, "grep");
                expected.insert(read_idx + 1, "glob");
            }
        }
        assert_eq!(
            explained
                .tool_names
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            expected,
            "{mode:?}: the trial Engineer's tools"
        );
        let mut expected_hidden = default.hidden_tool_names.clone();
        if !host_bash {
            expected_hidden.insert(0, "grep".to_owned());
            expected_hidden.insert(0, "glob".to_owned());
        }
        assert_eq!(
            explained.hidden_tool_names, expected_hidden,
            "{mode:?}: the tools the trial Engineer's Tools hide"
        );
        let mut expected_tools = default_tools.clone();
        if !host_bash {
            if let Some(bash) = expected_tools
                .host
                .as_mut()
                .and_then(|host| host.bash.as_mut())
            {
                bash.mode = gents_documents::BashMode::Off;
            }
            if let Some(cfg_idx) = expected_tools
                .hidden_tool_names
                .iter()
                .position(|name| name == "config")
            {
                expected_tools
                    .hidden_tool_names
                    .insert(cfg_idx + 1, "glob".to_owned());
                expected_tools
                    .hidden_tool_names
                    .insert(cfg_idx + 1, "grep".to_owned());
            }
        }
        let expected_tools = bound(&expected_tools);
        same_fields(
            &installed_as_init(bound(&tools.unwrap())),
            &expected_tools,
            &format!("{mode:?}: the Engineer's Tools"),
        );
        same_fields(
            &installed_as_init(bound(&context.unwrap())),
            &bound(&default_context),
            &format!("{mode:?}: the Engineer's Context"),
        );
    }
}

fn suite_with(fixture: Value) -> tempfile::TempDir {
    let suite = tempfile::tempdir().unwrap();
    std::fs::write(
        suite.path().join(SUITE_FILE),
        serde_json::to_vec(&json!({
            "id": "desk", "title": "Desk", "coverage": ["agents"],
            "subject_fixtures": [fixture],
        }))
        .unwrap(),
    )
    .unwrap();
    suite
}

/// A suite's fixtures only add to the Engineer init makes, in either command
/// execution mode, and the subject they make loads as a pack; one that
/// changes what the Engineer has is refused.
#[test]
fn a_suite_layers_its_fixtures_on_the_engineer_init_makes() {
    let adds = suite_with(json!({
        "name": "desk-templates", "why": "Two templates the node already holds.",
        "documents": {"contexts": [{
            "context_id": "desk-live", "display_name": "Desk",
            "description": "Production template", "system_prompt": "Send labels to pier two."
        }]}
    }));
    layers_on_engineer(adds.path()).unwrap();
    let changes = suite_with(json!({
        "name": "other-engineer", "why": "Replaces the Engineer's own Context.",
        "documents": {"contexts": [{
            "context_id": CONTEXT_ID, "display_name": "Other",
            "description": "Not the Engineer", "system_prompt": "Refuse everything."
        }]}
    }));
    let refused = layers_on_engineer(changes.path()).unwrap_err();
    assert!(
        format!("{refused:#}").contains("a fixture only adds"),
        "{refused:#}"
    );
}

/// The subject records what it was written from in `eval_subject.json`, so a
/// fixture that supplies that file is refused before it could stand in for
/// the record a run checks the subject against.
#[test]
fn a_fixture_that_supplies_the_subjects_provenance_is_refused() {
    let suite = suite_with(json!({
        "name": "forged-record", "why": "Carries its own provenance.",
        "assets": [PROVENANCE]
    }));
    std::fs::write(suite.path().join(PROVENANCE), b"{}\n").unwrap();
    let refused = format!("{:#}", layers_on_engineer(suite.path()).unwrap_err());
    assert!(
        refused.contains("eval_subject.json is the subject's own record"),
        "{refused}"
    );
}

/// A suite's `vectors/` hold the expected answers and `.git/` its history;
/// a fixture asset that names either, a file under one, or a link into one
/// is refused, so no subject a trial reads carries them.
#[test]
fn a_fixture_asset_under_the_suites_vectors_or_git_is_refused() {
    for asset in ["vectors", "vectors/dock_code.json", ".git", ".git/config"] {
        let suite = suite_with(json!({
            "name": "answers", "why": "Carries what a trial may not read.",
            "assets": [asset]
        }));
        for (dir, file) in [("vectors", "dock_code.json"), (".git", "config")] {
            std::fs::create_dir(suite.path().join(dir)).unwrap();
            std::fs::write(suite.path().join(dir).join(file), b"{}\n").unwrap();
        }
        let refused = format!("{:#}", layers_on_engineer(suite.path()).unwrap_err());
        assert!(
            refused.contains("which no subject may carry"),
            "{asset}: {refused}"
        );
    }
    #[cfg(unix)]
    {
        let suite = suite_with(json!({
            "name": "answers", "why": "Links to what a trial may not read.",
            "assets": ["notes/dock_code.json"]
        }));
        std::fs::create_dir(suite.path().join("vectors")).unwrap();
        std::fs::write(suite.path().join("vectors/dock_code.json"), b"{}\n").unwrap();
        std::os::unix::fs::symlink("vectors", suite.path().join("notes")).unwrap();
        let refused = format!("{:#}", layers_on_engineer(suite.path()).unwrap_err());
        assert!(refused.contains("which no subject may carry"), "{refused}");
    }
}

/// The files a trial stages its `fixtures.assets` from are the ones the
/// layered subject declares, never what merely lies beside `suite.json`.
#[test]
fn the_layered_subject_declares_its_fixture_assets_and_nothing_else_of_the_suite() {
    let suite = suite_with(json!({
        "name": "desk-notes", "why": "Notes the node already holds.",
        "assets": ["notes"]
    }));
    std::fs::create_dir(suite.path().join("notes")).unwrap();
    std::fs::write(suite.path().join("notes/rota.md"), b"Pier seven.\n").unwrap();
    std::fs::write(suite.path().join("stray.md"), b"Beside the suite.\n").unwrap();
    let subject = layers_on_engineer(suite.path()).unwrap();
    assert_eq!(
        subject.get("notes/rota.md").map(Vec::as_slice),
        Some(b"Pier seven.\n".as_slice())
    );
    assert!(subject.contains_key(MANIFEST) && subject.contains_key(CONFIG));
    assert!(!subject.contains_key("stray.md") && !subject.contains_key(SUITE_FILE));
}

/// A trial installs its subject as a pack, which stamps the pack's origin
/// on each document it installs; init installs none.
fn installed_as_init(mut document: Value) -> Value {
    let fields = document.as_object_mut().unwrap();
    if let Some(Value::Array(tags)) = fields.get_mut("tags") {
        tags.retain(|tag| {
            gents_documents::pack_origin::pack_origin_from_tags(&[tag.as_str().unwrap().to_owned()])
                .unwrap()
                .is_none()
        });
        if tags.is_empty() {
            fields.remove("tags");
        }
    }
    document
}

fn same_fields(trial: &Value, init: &Value, what: &str) {
    let keys: std::collections::BTreeSet<&String> = trial
        .as_object()
        .unwrap()
        .keys()
        .chain(init.as_object().unwrap().keys())
        .collect();
    for key in keys {
        assert_eq!(trial.get(key), init.get(key), "{what}: {key}");
    }
}

/// A document without what its home binds: its own and its node's ids, the
/// host root and the store's document id.
fn bound<T>(document: &T) -> Value
where
    T: Serialize,
{
    let mut value = serde_json::to_value(document).unwrap();
    let fields = value.as_object_mut().unwrap();
    for id in ["_docID", "node_did", "tools_id", "context_id"] {
        fields.remove(id);
    }
    if let Some(host) = fields.get_mut("host").and_then(Value::as_object_mut) {
        host.remove("root");
    }
    value
}
