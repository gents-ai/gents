use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::eval_definition::{EvalCapture, EvalCase, EvalFixtures};

/// Lean `Eval.clusterMinNodes` and `Eval.clusterMaxNodes`.
pub const CLUSTER_NODES: RangeInclusive<u32> = 2..=8;

const CLUSTER_TOKEN_PREFIX: &str = "$node_";

/// What a cluster token binds of the node it names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClusterTokenKind {
    Did,
    PeerId,
    P2pAddr,
}

impl ClusterTokenKind {
    pub const ALL: [Self; 3] = [Self::Did, Self::PeerId, Self::P2pAddr];

    const fn suffix(self) -> &'static str {
        match self {
            Self::Did => "did",
            Self::PeerId => "peer_id",
            Self::P2pAddr => "p2p_addr",
        }
    }
}

/// The token an eval definition writes for `kind` of the 0-based node `index`.
pub fn cluster_token(index: usize, kind: ClusterTokenKind) -> String {
    format!("{CLUSTER_TOKEN_PREFIX}{index}_{}", kind.suffix())
}

/// The node each cluster token of `text` names, in order; a number no node
/// index holds reads as `u32::MAX`.
pub fn cluster_token_nodes(text: &str) -> Vec<u32> {
    let mut nodes = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(CLUSTER_TOKEN_PREFIX) {
        rest = &rest[at + CLUSTER_TOKEN_PREFIX.len()..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let names_a_kind = rest[digits..].strip_prefix('_').is_some_and(|kind| {
            ClusterTokenKind::ALL
                .iter()
                .any(|known| kind.starts_with(known.suffix()))
        });
        if digits > 0 && names_a_kind {
            nodes.push(rest[..digits].parse().unwrap_or(u32::MAX));
        }
    }
    nodes
}

/// Lean `Eval.CaseTopologyDecision`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseTopologyDecision {
    Admit,
    RefuseNodeCount,
    RefuseNodeReference,
}

/// Lean `Eval.caseNodeCount`.
pub fn case_node_count(nodes: Option<u32>) -> usize {
    nodes.map_or(1, |nodes| nodes.clamp(1, *CLUSTER_NODES.end()) as usize)
}

/// Lean `Eval.caseTopologyDecision`.
pub fn case_topology_decision(nodes: Option<u32>, reference: Option<u32>) -> CaseTopologyDecision {
    if nodes.is_some_and(|nodes| !CLUSTER_NODES.contains(&nodes)) {
        CaseTopologyDecision::RefuseNodeCount
    } else if reference.is_some_and(|node| node as usize >= case_node_count(nodes)) {
        CaseTopologyDecision::RefuseNodeReference
    } else {
        CaseTopologyDecision::Admit
    }
}

impl EvalCase {
    pub fn node_count(&self) -> usize {
        case_node_count(self.nodes)
    }

    /// Every way the case names a node its cluster does not run, `shared`
    /// being the fixtures its definition gives every case.
    pub fn topology_problems(&self, shared: Option<&EvalFixtures>) -> Vec<String> {
        if case_topology_decision(self.nodes, None) == CaseTopologyDecision::RefuseNodeCount {
            return vec![format!(
                "nodes is {}; a multi-node case declares {} to {} nodes and a single-node case declares none",
                self.nodes.unwrap_or_default(),
                CLUSTER_NODES.start(),
                CLUSTER_NODES.end()
            )];
        }
        let mut named = Named::default();
        let mut problems = Vec::new();
        for document in shared
            .into_iter()
            .chain(&self.fixtures)
            .flat_map(|fixtures| &fixtures.documents)
        {
            let what = format!("fixture document {}", document.collection);
            if value_has_cluster_tokens(&document.document) {
                problems.push(format!(
                    "{what} holds a cluster token; fixture documents are installed before cluster nodes boot, so put cluster tokens in stage prompts, seeds or captures"
                ));
            }
            named.node(what, document.node);
        }
        for stage in &self.stages {
            let stage_id = &stage.stage_id;
            named.node(format!("stage {stage_id}"), stage.node);
            let prompts = [
                Some(&stage.prompt),
                stage.continuation.as_ref().map(|next| &next.prompt),
            ];
            for prompt in prompts.into_iter().flatten() {
                named.text(&format!("stage {stage_id}: a prompt"), prompt);
            }
            if let Some(seed) = &stage.seed {
                named.tokens(&format!("stage {stage_id}: its seed"), &seed.document);
                if seed.node.is_some() {
                    problems.push(format!(
                        "stage {stage_id}: a seed is written on its stage's node; set the stage's node and drop the seed's"
                    ));
                }
            }
            for capture in &stage.capture {
                let what = format!("stage {stage_id}: capture {}", capture.name());
                if let EvalCapture::Documents {
                    filter, signed_by, ..
                } = capture
                {
                    for value in [Some(filter), signed_by.as_ref()].into_iter().flatten() {
                        named.tokens(&what, value);
                    }
                }
                named.node(what, capture.node());
            }
        }
        let count = self.node_count();
        let outside = named.0.into_iter().filter_map(|(what, node)| {
            (case_topology_decision(self.nodes, Some(node))
                == CaseTopologyDecision::RefuseNodeReference)
                .then(|| {
                    format!(
                        "{what} names node {node}; the case runs {count} node(s), numbered from 0"
                    )
                })
        });
        outside.chain(problems).collect()
    }
}

/// What names a node, and the node it names.
#[derive(Default)]
struct Named(Vec<(String, u32)>);

impl Named {
    fn node(&mut self, what: String, node: Option<u32>) {
        self.0.extend(node.map(|node| (what, node)));
    }

    fn text(&mut self, what: &str, text: &str) {
        for node in cluster_token_nodes(text) {
            self.0
                .push((format!("{what} holds a cluster token that"), node));
        }
    }

    fn tokens(&mut self, what: &str, value: &Value) {
        match value {
            Value::String(text) => self.text(what, text),
            Value::Array(items) => items.iter().for_each(|item| self.tokens(what, item)),
            Value::Object(fields) => fields.values().for_each(|nested| self.tokens(what, nested)),
            _ => {}
        }
    }
}

fn value_has_cluster_tokens(value: &Value) -> bool {
    match value {
        Value::String(text) => !cluster_token_nodes(text).is_empty(),
        Value::Array(items) => items.iter().any(value_has_cluster_tokens),
        Value::Object(fields) => fields.values().any(value_has_cluster_tokens),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_documents_refuse_cluster_tokens_while_capture_signed_by_admits_in_bounds() {
        let case: EvalCase = serde_json::from_value(serde_json::json!({
            "case_id": "tokens",
            "split": "train",
            "nodes": 2,
            "fixtures": {
                "documents": [{
                    "collection": "Note",
                    "node": 0,
                    "document": {"owner": "$node_1_did"}
                }]
            },
            "stages": [{
                "stage_id": "s0",
                "prompt": "Check $node_1_did.",
                "capture": [{
                    "kind": "documents",
                    "name": "notes",
                    "collection": "Note",
                    "filter": {"owner": {"_eq": "$node_0_did"}},
                    "signed_by": "$node_1_did",
                    "fields": ["_docID"]
                }],
                "checks": []
            }]
        }))
        .unwrap();
        let problems = case.topology_problems(None);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("fixture document Note holds a cluster token"),
            "{problems:?}"
        );
    }

    #[test]
    fn a_cluster_token_is_read_back_as_the_node_it_was_written_for() {
        for kind in ClusterTokenKind::ALL {
            for index in [0, 1, 7, 12] {
                assert_eq!(
                    cluster_token_nodes(&format!("at {} now", cluster_token(index, kind))),
                    [index as u32]
                );
            }
        }
        assert_eq!(
            cluster_token_nodes("$node_1_did,$node_0_peer_id $node_3_p2p_addr"),
            [1, 0, 3]
        );
        assert_eq!(
            cluster_token_nodes("$node_99999999999999999999_did"),
            [u32::MAX]
        );
        for other in [
            "$trial $session",
            "$node_did",
            "$node_1",
            "$node_1_port",
            "$node_x_did",
        ] {
            assert_eq!(cluster_token_nodes(other), [0u32; 0], "{other}");
        }
    }

    #[test]
    fn case_topology_matches_lean() {
        use gents_lean_vocab::families::eval_case_topology::{replay, CaseTopologyOutput};
        replay::<CaseTopologyDecision>(|input| {
            let narrowed = |value: Option<u64>| value.map(|value| u32::try_from(value).unwrap());
            let (nodes, reference) = (narrowed(input.nodes), narrowed(input.reference));
            CaseTopologyOutput {
                node_count: case_node_count(nodes) as u64,
                decision: case_topology_decision(nodes, reference),
            }
        });
    }
}
