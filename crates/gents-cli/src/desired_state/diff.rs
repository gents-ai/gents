use super::{
    DesiredNode, DesiredStateCollectionDiff, DesiredStateDiffCollections, DesiredStateDiffReport,
    DesiredStateManifest,
};
use anyhow::{Context, Result};
use gents_documents::DesiredStateApplyPlan;
use gents_store::collection::Collection;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub(crate) fn diff_manifests(
    root: &Path,
    access_mode: &str,
    desired: &DesiredStateManifest,
    live_principal: Option<&DesiredNode>,
    live: &DesiredStateManifest,
    prune: bool,
) -> DesiredStateDiffReport {
    let result = compare_manifests(desired, live_principal, live, prune);
    let (collections, errors) = match result {
        Ok(collections) => (collections, Vec::new()),
        Err(error) => (
            DesiredStateDiffCollections::default(),
            vec![error.to_string()],
        ),
    };
    let counts = collections.counts();
    DesiredStateDiffReport {
        status: if errors.is_empty() {
            "diffed"
        } else {
            "invalid"
        },
        ok: errors.is_empty() && counts.is_exact_match(),
        root: root.display().to_string(),
        access_mode: access_mode.into(),
        node_did: desired.node.node_did.clone(),
        live_validation_errors: errors,
        counts,
        collections,
    }
}

pub(super) fn canonical_records(
    config: &DesiredStateManifest,
) -> Result<BTreeMap<(Collection, String), Value>> {
    DesiredStateApplyPlan::from_node_export_config(config)?
        .documents()
        .iter()
        .map(|document| {
            anyhow::ensure!(
                document.update["node_did"].as_str() == Some(config.node.node_did.as_str()),
                "configuration document belongs to another node"
            );
            let id = document.update[document.collection.unique_field()]
                .as_str()
                .context("canonical document is missing its logical ID")?
                .to_owned();
            Ok(((document.collection, id), document.update.clone()))
        })
        .collect()
}

fn compare_manifests(
    desired: &DesiredStateManifest,
    live_principal: Option<&DesiredNode>,
    live: &DesiredStateManifest,
    prune: bool,
) -> Result<DesiredStateDiffCollections> {
    anyhow::ensure!(
        desired.node.node_did == live.node.node_did,
        "desired and live config belong to different nodes"
    );
    if let Some(principal) = live_principal {
        anyhow::ensure!(
            principal.node_did == live.node.node_did,
            "live node does not match config scope"
        );
    }
    let desired_docs = canonical_records(desired)?;
    let mut live_docs = canonical_records(live)?;
    if live_principal.is_none() {
        live_docs.retain(|(collection, _), _| *collection != Collection::Node);
    }
    if desired.default_agent_selection.is_none() {
        live_docs.retain(|(collection, _), _| *collection != Collection::DefaultAgentSelection);
    }
    let mut collections = DesiredStateDiffCollections::default();
    for collection in Collection::ALL {
        let mut desired_rows = Vec::new();
        for ((kind, id), value) in &desired_docs {
            if *kind != collection {
                continue;
            }
            desired_rows.push((id.clone(), value.clone()));
        }
        let live_rows = live_docs
            .iter()
            .filter(|((kind, _), _)| *kind == collection)
            .map(|((_, id), value)| (id.clone(), value))
            .collect();
        *collections.get_mut(collection) = diff_collection(
            desired_rows
                .iter()
                .map(|(id, value)| (id.clone(), value))
                .collect(),
            live_rows,
        );
    }
    if prune {
        collections.record_prune_deletes(&super::prune::prune_safe_deletes(desired, live)?);
    }
    Ok(collections)
}

pub(crate) fn diff_collection<T>(
    desired: Vec<(String, &T)>,
    live: Vec<(String, &T)>,
) -> DesiredStateCollectionDiff
where
    T: PartialEq,
{
    diff_collection_by(desired, live, |desired, live| desired == live)
}

fn diff_collection_by<T, F>(
    desired: Vec<(String, &T)>,
    live: Vec<(String, &T)>,
    matches_live: F,
) -> DesiredStateCollectionDiff
where
    F: Fn(&T, &T) -> bool,
{
    let desired_map = desired
        .into_iter()
        .collect::<std::collections::BTreeMap<_, _>>();
    let live_map = live
        .into_iter()
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut create = Vec::new();
    let mut update = Vec::new();
    let mut unchanged = Vec::new();
    let mut live_only = Vec::new();

    let all_ids = desired_map
        .keys()
        .chain(live_map.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    for id in all_ids {
        match (desired_map.get(&id), live_map.get(&id)) {
            (Some(desired), Some(live)) => {
                if matches_live(desired, live) {
                    unchanged.push(id);
                } else {
                    update.push(id);
                }
            }
            (Some(_), None) => create.push(id),
            (None, Some(_)) => live_only.push(id),
            (None, None) => {}
        }
    }

    DesiredStateCollectionDiff {
        create,
        update,
        delete: Vec::new(),
        unchanged,
        live_only,
    }
}

#[cfg(test)]
mod canonical_tests {
    use super::*;
    use serde_json::json;

    fn fixture(prompt: &str) -> DesiredStateManifest {
        serde_json::from_value(json!({
            "node": {"node_did": "did:key:owner"},
            "contexts": [{"node_did": "did:key:owner", "context_id": "context", "system_prompt": prompt, "tools_id": "kept"}],
            "tools": [{"node_did": "did:key:owner", "tools_id": "kept"},
                      {"node_did": "did:key:owner", "tools_id": "unused"}]
        })).unwrap()
    }

    #[test]
    fn prune_uses_retained_canonical_references() {
        let live = fixture("prompt");
        let mut desired = live.clone();
        desired.tools.clear();
        let deletes = super::super::prune::prune_safe_deletes(&desired, &live).unwrap();
        assert_eq!(
            deletes,
            vec![crate::desired_state::DocRef {
                collection: Collection::Tools,
                id: "unused".into()
            }]
        );
        let mut foreign = desired;
        foreign.node.node_did = "did:key:foreign".into();
        assert!(super::super::prune::prune_safe_deletes(&foreign, &live).is_err());
    }

    #[test]
    fn prune_matches_lean_prune_cases() {
        use gents_lean_vocab::families::apply_reconcile_contract_cases_prune_cases as family;
        const OWNER: &str = "did:key:owner";

        fn collection(doc: &family::DocRef<String>) -> Collection {
            match doc.collection.as_str() {
                "agent_context" => Collection::AgentContext,
                "tools" => Collection::Tools,
                "default_agent_selection" => Collection::DefaultAgentSelection,
                other => panic!("unmodeled Lean collection {other}"),
            }
        }

        fn id(doc: &family::DocRef<String>) -> String {
            assert_eq!(doc.node_did, "did:owner", "prune scopes one node");
            match doc.id.as_str() {
                "did:owner" => OWNER.to_owned(),
                other => other.to_owned(),
            }
        }

        fn manifest(rows: &[family::Row<String>]) -> DesiredStateManifest {
            let (mut contexts, mut tools, mut selection) = (Vec::new(), Vec::new(), None);
            for row in rows {
                let target = row.refs.first().map(id);
                match collection(&row.doc) {
                    Collection::AgentContext => contexts.push(
                        json!({"node_did": OWNER, "context_id": id(&row.doc), "tools_id": target}),
                    ),
                    Collection::Tools => {
                        tools.push(json!({"node_did": OWNER, "tools_id": id(&row.doc)}))
                    }
                    _ => selection = Some(json!({"node_did": OWNER})),
                }
            }
            serde_json::from_value(json!({
                "node": {"node_did": OWNER},
                "default_agent_selection": selection,
                "contexts": contexts,
                "tools": tools,
            }))
            .expect("modeled manifest")
        }

        family::replay(|input: &family::PruneInput<String>| {
            let authored: Vec<_> = input
                .authored
                .iter()
                .map(|doc| family::Row {
                    doc: doc.clone(),
                    refs: Vec::new(),
                })
                .collect();
            let live = manifest(&input.live);
            let deletes =
                super::super::prune::prune_safe_deletes(&manifest(&authored), &live).ok()?;
            Some(
                input
                    .live
                    .iter()
                    .map(|row| row.doc.clone())
                    .filter(|doc| {
                        deletes.iter().any(|deleted| {
                            deleted.collection == collection(doc) && deleted.id == id(doc)
                        })
                    })
                    .collect(),
            )
        });
    }
}
