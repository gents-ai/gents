use super::*;

fn readiness_row(node_did: &str, snapshot_json: String) -> NodeReadinessRow {
    NodeReadinessRow {
        node_did: node_did.to_string(),
        snapshot_json,
        updated_at: "2026-08-28T00:00:00Z".to_string(),
    }
}

fn readiness_snapshot(agents: Vec<AgentReadinessEntry>) -> NodeReadinessSnapshot {
    NodeReadinessSnapshot {
        format_version: NODE_READINESS_FORMAT_VERSION,
        process_state: NodeReadinessProcessState::Ready,
        active_generation: 4,
        router_generation: 4,
        default_agent_did: "a".to_string(),
        agents,
        router_failed: false,
    }
}

fn projected_unknown(row: &NodeReadinessRow) -> Option<AgentReadinessUnknownReason> {
    project_node_readiness(Some(row), "did:test:node", ["a", "b"], Some("a")).unknown_reason
}

#[test]
fn source_projection_is_sorted_and_unavailability_wins() {
    let snapshot = project_node_readiness_source(
        NodeReadinessProcessState::Ready,
        4,
        4,
        "a",
        [
            AgentReadinessSourceEntry {
                agent_did: "b".to_string(),
                dispatcher_present: true,
                unavailable_reason: Some(AgentReadinessUnavailableReason::BackendDisabled),
                startup_demoted: false,
                effective_inference: None,
            },
            AgentReadinessSourceEntry {
                agent_did: "a".to_string(),
                dispatcher_present: true,
                unavailable_reason: None,
                startup_demoted: false,
                effective_inference: None,
            },
        ],
    )
    .unwrap();
    assert_eq!(snapshot.agents[0].agent_did, "a");
    assert_eq!(snapshot.agents[1].state, AgentReadinessState::Unavailable);
}

#[test]
fn projection_accepts_only_canonical_bound_payloads_and_process_states() {
    let ready = AgentReadinessEntry {
        agent_did: "a".to_string(),
        state: AgentReadinessState::Ready,
        reason: None,
        effective_inference: None,
    };
    let unavailable = AgentReadinessEntry {
        agent_did: "b".to_string(),
        state: AgentReadinessState::Unavailable,
        reason: Some(AgentReadinessUnavailableReason::BackendDisabled),
        effective_inference: None,
    };
    let row_of = |snapshot: &NodeReadinessSnapshot| {
        readiness_row("did:test:node", serde_json::to_string(snapshot).unwrap())
    };
    let canonical = row_of(&readiness_snapshot(vec![
        ready.clone(),
        unavailable.clone(),
    ]));
    assert_eq!(projected_unknown(&canonical), None);

    let malformed_snapshots = [
        readiness_snapshot(vec![ready.clone(), ready.clone()]),
        readiness_snapshot(vec![unavailable, ready.clone()]),
        readiness_snapshot(vec![AgentReadinessEntry {
            agent_did: " a".to_string(),
            ..ready.clone()
        }]),
        readiness_snapshot(vec![AgentReadinessEntry {
            reason: Some(AgentReadinessUnavailableReason::BackendDisabled),
            ..ready.clone()
        }]),
        readiness_snapshot(vec![AgentReadinessEntry {
            state: AgentReadinessState::Unavailable,
            ..ready.clone()
        }]),
        NodeReadinessSnapshot {
            default_agent_did: "a ".to_string(),
            ..readiness_snapshot(vec![ready.clone()])
        },
    ];
    for snapshot in malformed_snapshots {
        assert_eq!(
            projected_unknown(&row_of(&snapshot)),
            Some(AgentReadinessUnknownReason::ReadinessMalformed)
        );
    }

    for bad_row in [
        readiness_row(
            "did:test:node",
            canonical.snapshot_json.replace("\"ready\"", "\"starting\""),
        ),
        readiness_row("did:test:foreign", canonical.snapshot_json.clone()),
        readiness_row(
            "did:test:node",
            format!(
                r#"{{"format_version":{NODE_READINESS_FORMAT_VERSION},"process_state":"ready","active_generation":4,"router_generation":4,"default_agent_did":"a","agents":[{{"agent_did":"a","state":"ready","reason":null,"extra":true}}]}}"#
            ),
        ),
    ] {
        assert_eq!(
            projected_unknown(&bad_row),
            Some(AgentReadinessUnknownReason::ReadinessMalformed)
        );
    }
    assert_eq!(
        project_node_readiness(Some(&canonical), "did:test:node", [" a"], Some("a")).unknown_reason,
        Some(AgentReadinessUnknownReason::ReadinessMalformed)
    );

    let invalid_default = NodeReadinessSnapshot {
        default_agent_did: "missing".to_string(),
        ..readiness_snapshot(vec![ready])
    };
    assert_eq!(
        projected_unknown(&row_of(&invalid_default)),
        Some(AgentReadinessUnknownReason::AgentNotAssigned)
    );

    let with_unknown_top_level_field = readiness_row(
        "did:test:node",
        format!(
            r#"{{"format_version":{NODE_READINESS_FORMAT_VERSION},"process_state":"ready","active_generation":4,"router_generation":4,"default_agent_did":"a","agents":[{{"agent_did":"a","state":"ready","reason":null}}],"extra":true}}"#
        ),
    );
    assert_eq!(
        project_node_readiness_summary(Some(&with_unknown_top_level_field), "did:test:node"),
        ProjectedNodeReadinessSummary::Unknown(AgentReadinessUnknownReason::ReadinessMalformed)
    );
    assert!(matches!(
        project_node_readiness_summary(Some(&canonical), "did:test:node"),
        ProjectedNodeReadinessSummary::Observed(NodeReadinessSummary {
            ready_count: 1,
            unavailable_agents: ref unavailable,
            ..
        }) if unavailable.len() == 1
    ));
}

#[test]
fn malformed_configured_id_preserves_all_canonical_ids_independent_of_order() {
    for configured in [vec!["bad ", "a", "b"], vec!["a", "bad ", "b"]] {
        let projection = project_node_readiness(None, "did:test:node", configured, Some("default"));
        assert_eq!(
            projection.unknown_reason,
            Some(AgentReadinessUnknownReason::ReadinessMalformed)
        );
        assert_eq!(
            projection.agents.keys().cloned().collect::<Vec<_>>(),
            vec!["a".to_string(), "b".to_string(), "default".to_string()]
        );
    }
}

#[test]
fn agent_unavailable_rejections_are_exactly_routing_messages() {
    use AgentReadinessUnavailableReason as Reason;
    let ordinal = |reason: Reason| match reason {
        Reason::AgentDisabled => 0,
        Reason::RuntimeConfigurationInvalid => 1,
        Reason::BackendNotConfigured => 2,
        Reason::BackendDisabled => 3,
        Reason::BackendTemporarilyUnavailable => 4,
        Reason::CredentialsRequired => 5,
        Reason::SubscriptionNotEntitled => 6,
        Reason::InferenceProfileInvalid => 7,
        Reason::ToolConfigurationInvalid => 8,
        Reason::ToolSurfaceUnavailable => 9,
        Reason::WorkspaceRootReaderMissing => 10,
        Reason::ExecutorStartFailed => 11,
    };
    assert_eq!(
        Reason::ALL.map(ordinal),
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]
    );
    for reason in Reason::ALL {
        assert!(is_behavior_unavailable_rejection(reason.public_message()));
    }
    assert!(is_behavior_unavailable_rejection(
        BEHAVIOR_NOT_ASSIGNED_MESSAGE
    ));
    for other in [
        "",
        "request must select a behavior",
        "request admission denied: invalid signature",
        "runtime configuration is invalid: missing backend",
        "Runtime configuration is invalid",
    ] {
        assert!(!is_behavior_unavailable_rejection(other), "{other:?}");
    }
}

#[test]
fn unsupported_version_is_classified_before_current_payload_shape() {
    let row = readiness_row(
        "did:test:node",
        r#"{"format_version":1,"process_state":"ready","active_generation":4,"router_generation":4,"default_behavior_id":"a","behaviors":[{"behavior_id":"a","state":"ready","reason":null}]}"#.to_string(),
    );
    assert_eq!(
        decode_node_readiness_snapshot(&row, "did:test:node"),
        Err(AgentReadinessUnknownReason::ReadinessVersionUnsupported),
    );
    let current = readiness_row(
        "did:test:node",
        format!(r#"{{"format_version":{NODE_READINESS_FORMAT_VERSION}}}"#),
    );
    assert_eq!(
        decode_node_readiness_snapshot(&current, "did:test:node"),
        Err(AgentReadinessUnknownReason::ReadinessMalformed),
    );
    assert_eq!(
        decode_node_readiness_snapshot(&row, "did:test:other"),
        Err(AgentReadinessUnknownReason::ReadinessMalformed),
    );
}

fn ready_entry(agent_did: &str) -> AgentReadinessEntry {
    AgentReadinessEntry {
        agent_did: agent_did.to_string(),
        state: AgentReadinessState::Ready,
        reason: None,
        effective_inference: None,
    }
}

/// The exact format 3 row a pre-v4 runtime wrote for a ready node.
const FORMAT_3_READY_ROW: &str = r#"{"format_version":3,"process_state":"ready","active_generation":4,"router_generation":4,"default_agent_did":"a","agents":[{"agent_did":"a","state":"ready","reason":null}]}"#;

#[test]
fn format_4_router_failed_row_is_not_ready_with_the_router_failed_reason() {
    let snapshot = NodeReadinessSnapshot {
        router_failed: true,
        ..readiness_snapshot(vec![ready_entry("a")])
    };
    let json = serde_json::to_value(&snapshot).unwrap();
    assert_eq!(json["format_version"], 4);
    assert_eq!(json["router_failed"], true);
    let row = readiness_row("did:test:node", serde_json::to_string(&snapshot).unwrap());

    // Process Ready and generations aligned: only the router failure keeps
    // the node from accepting work.
    assert_eq!(
        project_node_readiness_summary(Some(&row), "did:test:node"),
        ProjectedNodeReadinessSummary::Unknown(AgentReadinessUnknownReason::RouterFailed),
    );
    let projection = project_node_readiness(Some(&row), "did:test:node", ["a", "b"], Some("a"));
    assert_eq!(
        projection.unknown_reason,
        Some(AgentReadinessUnknownReason::RouterFailed)
    );
    for agent in ["a", "b"] {
        assert_eq!(
            projection.agents.get(agent),
            Some(&ProjectedAgentReadiness::Unknown(
                AgentReadinessUnknownReason::RouterFailed
            )),
            "{agent}"
        );
    }
    assert_eq!(
        readiness_reason_code(AgentReadinessUnknownReason::RouterFailed),
        "router_failed"
    );

    // The router failure outranks every other not-ready cause.
    for process_state in [
        NodeReadinessProcessState::Recovering,
        NodeReadinessProcessState::ShuttingDown,
    ] {
        let row = readiness_row(
            "did:test:node",
            serde_json::to_string(&NodeReadinessSnapshot {
                process_state,
                router_generation: 3,
                ..snapshot.clone()
            })
            .unwrap(),
        );
        assert_eq!(
            projected_unknown(&row),
            Some(AgentReadinessUnknownReason::RouterFailed),
            "{process_state:?}"
        );
        // The summary projection (healthz, metrics, fleet slots) ranks it
        // first too.
        assert_eq!(
            project_node_readiness_summary(Some(&row), "did:test:node"),
            ProjectedNodeReadinessSummary::Unknown(AgentReadinessUnknownReason::RouterFailed),
            "{process_state:?}"
        );
    }
}

#[test]
fn format_4_row_without_a_router_failure_reads_exactly_like_format_3() {
    let snapshot = readiness_snapshot(vec![ready_entry("a")]);
    let json = serde_json::to_value(&snapshot).unwrap();
    assert_eq!(json["format_version"], 4);
    assert_eq!(json["router_failed"], false);
    let row = readiness_row("did:test:node", serde_json::to_string(&snapshot).unwrap());
    assert!(matches!(
        project_node_readiness_summary(Some(&row), "did:test:node"),
        ProjectedNodeReadinessSummary::Observed(summary) if summary.is_ready()
    ));
    assert_eq!(projected_unknown(&row), None);
}

/// Compatibility: this build still reads the rows a format 3 runtime wrote
/// (a peer or a predecessor process not yet upgraded), as a router that has
/// not failed.
#[test]
fn format_3_rows_still_read_as_ready_without_a_router_failure() {
    let row = readiness_row("did:test:node", FORMAT_3_READY_ROW.to_string());
    let snapshot = decode_node_readiness_snapshot(&row, "did:test:node").unwrap();
    assert_eq!(snapshot.format_version, 3);
    assert!(!snapshot.router_failed);
    assert!(matches!(
        project_node_readiness_summary(Some(&row), "did:test:node"),
        ProjectedNodeReadinessSummary::Observed(summary) if summary.is_ready()
    ));
    assert_eq!(
        project_node_readiness(Some(&row), "did:test:node", ["a"], Some("a"))
            .agents
            .get("a"),
        Some(&ProjectedAgentReadiness::Ready)
    );
}

#[test]
fn a_format_3_row_carrying_the_format_4_field_is_malformed() {
    for value in ["true", "false"] {
        let json = FORMAT_3_READY_ROW.replace(
            r#""format_version":3,"#,
            &format!(r#""format_version":3,"router_failed":{value},"#),
        );
        let row = readiness_row("did:test:node", json);
        assert_eq!(
            decode_node_readiness_snapshot(&row, "did:test:node"),
            Err(AgentReadinessUnknownReason::ReadinessMalformed),
            "{value}"
        );
    }
}

#[test]
fn readiness_versions_outside_3_through_4_are_unsupported() {
    for version in [2, NODE_READINESS_FORMAT_VERSION + 1] {
        let json = FORMAT_3_READY_ROW.replace(
            r#""format_version":3,"#,
            &format!(r#""format_version":{version},"#),
        );
        let row = readiness_row("did:test:node", json);
        assert_eq!(
            decode_node_readiness_snapshot(&row, "did:test:node"),
            Err(AgentReadinessUnknownReason::ReadinessVersionUnsupported),
            "{version}"
        );
    }
    assert_eq!(NODE_READINESS_MIN_READ_FORMAT_VERSION, 3);
    assert_eq!(NODE_READINESS_FORMAT_VERSION, 4);
}

/// The released format 3 decoder, captured verbatim from `v1.0.0-rc4`
/// `crates/gents-protocol/src/node_readiness.rs`: `NodeReadinessSnapshot`
/// (L294-L303, with its `#[serde(deny_unknown_fields)]`) and
/// `decode_node_readiness_snapshot` (L508-L550, `NODE_READINESS_FORMAT_VERSION`
/// = 3 inlined). That file is byte-identical at `v1.0.0-rc3` and at
/// `a9a3e84ebf`, the commit before the format-4 change (same blob
/// `db0ee76624`). `AgentReadinessEntry` and `is_canonical_id` are unchanged
/// since, so the current ones are used. The copy differs from the release
/// only in: the version constant inlined as a module const, `pub(super)`
/// instead of `pub`, and indentation. Fields, derives, serde attributes and
/// every decoder line are as released.
///
/// This is a captured copy compiled here, not a build of the old release.
mod released_format_3_decoder {
    use super::super::{
        is_canonical_id, AgentReadinessEntry, AgentReadinessState, AgentReadinessUnknownReason,
        NodeReadinessProcessState, NodeReadinessRow,
    };
    use serde::{Deserialize, Serialize};

    const NODE_READINESS_FORMAT_VERSION: u32 = 3;

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(super) struct NodeReadinessSnapshot {
        pub format_version: u32,
        pub process_state: NodeReadinessProcessState,
        pub active_generation: u64,
        pub router_generation: u64,
        pub default_agent_did: String,
        pub agents: Vec<AgentReadinessEntry>,
    }

    pub(super) fn decode_node_readiness_snapshot(
        row: &NodeReadinessRow,
        expected_node_did: &str,
    ) -> Result<NodeReadinessSnapshot, AgentReadinessUnknownReason> {
        if !is_canonical_id(expected_node_did)
            || row.node_did != expected_node_did
            || !is_canonical_id(&row.node_did)
        {
            return Err(AgentReadinessUnknownReason::ReadinessMalformed);
        }
        #[derive(Deserialize)]
        struct Version {
            format_version: u32,
        }
        let version = serde_json::from_str::<Version>(&row.snapshot_json)
            .map_err(|_| AgentReadinessUnknownReason::ReadinessMalformed)?;
        if version.format_version != NODE_READINESS_FORMAT_VERSION {
            return Err(AgentReadinessUnknownReason::ReadinessVersionUnsupported);
        }
        let snapshot = serde_json::from_str::<NodeReadinessSnapshot>(&row.snapshot_json)
            .map_err(|_| AgentReadinessUnknownReason::ReadinessMalformed)?;
        let entries_are_canonical = snapshot.agents.iter().all(|entry| {
            is_canonical_id(&entry.agent_did)
                && match entry.state {
                    AgentReadinessState::Ready => entry.reason.is_none(),
                    AgentReadinessState::Unavailable => entry.reason.is_some(),
                }
        }) && snapshot
            .agents
            .windows(2)
            .all(|pair| pair[0].agent_did < pair[1].agent_did);
        if !entries_are_canonical || !is_canonical_id(&snapshot.default_agent_did) {
            return Err(AgentReadinessUnknownReason::ReadinessMalformed);
        }
        if !snapshot
            .agents
            .iter()
            .any(|entry| entry.agent_did == snapshot.default_agent_did)
        {
            return Err(AgentReadinessUnknownReason::AgentNotAssigned);
        }
        Ok(snapshot)
    }
}

/// The compatibility cost of format 4, shown with the captured released
/// decoder (see [`released_format_3_decoder`]). It reads a format 3 row as
/// before. It classifies every row this build writes, healthy or failed, as
/// `readiness_version_unsupported`. Even with its version gate skipped,
/// `deny_unknown_fields` would reject the new field, so no format 3 reader
/// could read a row that carries it.
#[test]
fn the_released_format_3_decoder_rejects_every_row_this_build_writes() {
    use released_format_3_decoder::decode_node_readiness_snapshot as released_decode;
    let row = |json: String| readiness_row("did:test:node", json);

    let format_3 = released_decode(&row(FORMAT_3_READY_ROW.to_string()), "did:test:node")
        .expect("the released decoder reads a format 3 row");
    assert_eq!(format_3.format_version, 3);

    for router_failed in [false, true] {
        let written = serde_json::to_string(&NodeReadinessSnapshot {
            router_failed,
            ..readiness_snapshot(vec![ready_entry("a")])
        })
        .unwrap();
        assert_eq!(
            released_decode(&row(written.clone()), "did:test:node"),
            Err(AgentReadinessUnknownReason::ReadinessVersionUnsupported),
            "router_failed = {router_failed}"
        );
        let past_the_gate = written.replace(r#""format_version":4,"#, r#""format_version":3,"#);
        assert_ne!(past_the_gate, written, "the row carries format 4");
        assert_eq!(
            released_decode(&row(past_the_gate), "did:test:node"),
            Err(AgentReadinessUnknownReason::ReadinessMalformed),
            "router_failed = {router_failed}: deny_unknown_fields rejects the new field"
        );
    }
}

fn readiness_reason_code<T>(reason: T) -> String
where
    T: serde::Serialize,
{
    serde_json::to_value(reason)
        .expect("serialize readiness reason")
        .as_str()
        .expect("readiness reason serializes as string")
        .to_string()
}

#[test]
fn generated_agent_readiness_cases_drive_the_production_projector() {
    use crate::node_readiness::{
        project_node_readiness, project_node_readiness_source, project_node_readiness_with_storage,
        AgentReadinessSourceEntry, AgentReadinessUnavailableReason, NodeReadinessProcessState,
        NodeReadinessRow, ProjectedAgentReadiness, RuntimeStorageObservation,
        NODE_READINESS_FORMAT_VERSION,
    };
    use gents_lean_vocab::families::client_agent_readiness_projection::ReadinessOutput;

    gents_lean_vocab::families::client_agent_readiness_projection::replay::<
        AgentReadinessUnavailableReason,
        NodeReadinessProcessState,
    >(|case| {
        let selected_assigned = case.runnable || case.unavailable || case.startup_demoted;
        let default_agent_did = if selected_assigned { "20" } else { "10" };
        let sources = vec![AgentReadinessSourceEntry {
            effective_inference: None,

            agent_did: default_agent_did.to_string(),
            dispatcher_present: if selected_assigned {
                case.runnable
            } else {
                true
            },
            unavailable_reason: if selected_assigned && case.unavailable {
                Some(case.runtime_unavailable_reason)
            } else {
                None
            },
            startup_demoted: selected_assigned && case.startup_demoted,
        }];
        let mut snapshot = project_node_readiness_source(
            case.process_state,
            case.active_generation,
            case.router_generation,
            default_agent_did,
            sources,
        )
        .unwrap_or_else(|error| panic!("{} invalid generated source: {error}", case.name));
        // The row's format-4 flag, as the model's `observed process routerFailed s`.
        snapshot.router_failed = case.router_failed;
        let intact = NodeReadinessRow {
            node_did: "did:test:lean-readiness".to_string(),
            snapshot_json: serde_json::to_string(&snapshot).unwrap(),
            updated_at: "2026-08-28T00:00:00Z".to_string(),
        };
        let runtime_admissible = matches!(
            project_node_readiness(Some(&intact), "did:test:lean-readiness", ["20"], Some("20"),)
                .agents
                .get("20"),
            Some(ProjectedAgentReadiness::Ready)
        );
        if case.observation_kind == "unsupported_version" {
            snapshot.format_version = NODE_READINESS_FORMAT_VERSION + 1;
        }
        let row = NodeReadinessRow {
            snapshot_json: if case.observation_kind == "malformed" {
                "not-json".to_string()
            } else {
                serde_json::to_string(&snapshot).unwrap()
            },
            ..intact
        };
        let storage = RuntimeStorageObservation::from_unavailable(case.storage_unavailable);
        let projection = project_node_readiness_with_storage(
            case.observation_present.then_some(&row),
            "did:test:lean-readiness",
            ["20"],
            Some("20"),
            storage,
        );
        let projected = projection
            .agents
            .get("20")
            .unwrap_or_else(|| panic!("{} missing selected agent", case.name));
        for timestamp in ["1970-01-01T00:00:00Z", "2999-01-01T00:00:00Z"] {
            let mut aged_row = row.clone();
            aged_row.updated_at = timestamp.to_string();
            let aged = project_node_readiness_with_storage(
                case.observation_present.then_some(&aged_row),
                "did:test:lean-readiness",
                ["20"],
                Some("20"),
                storage,
            );
            assert_eq!(aged.agents, projection.agents, "{}: {timestamp}", case.name);
            assert_eq!(
                aged.unknown_reason, projection.unknown_reason,
                "{}: {timestamp}",
                case.name
            );
        }
        let (state, reason) = match projected {
            ProjectedAgentReadiness::Ready => ("ready", None),
            ProjectedAgentReadiness::Unavailable(reason) => {
                ("unavailable", Some(readiness_reason_code(*reason)))
            }
            ProjectedAgentReadiness::Unknown(reason) => {
                ("unknown", Some(readiness_reason_code(*reason)))
            }
        };
        if case.observation_kind == "observed" && !case.storage_unavailable {
            assert_eq!(
                state == "ready",
                runtime_admissible,
                "{} canonical observation/runtime admission parity",
                case.name
            );
        } else {
            assert_eq!(
                state, "unknown",
                "{} transport failure closes client",
                case.name
            );
        }
        ReadinessOutput {
            state: state.to_string(),
            reason,
            runtime_admissible,
        }
    });
}

/// A rejection for an Agent whose host tools read a published root it holds no
/// reader on names that cause and the grant, including this node's `--home`:
/// several nodes run on one machine, and a grant applied to another node's
/// home leaves this one exactly as it was.
#[test]
fn a_missing_root_reader_rejection_names_the_grant_and_this_nodes_home() {
    let text = workspace_root_reader_missing_message(
        "did:key:agent",
        "/Users/someone/work",
        "/Users/someone/.gents-other",
    );
    assert!(
        text.contains("not a reader of"),
        "the cause is the reader, not the tool surface: {text}"
    );
    assert_eq!(
        unavailable_rejection_reason(&text),
        Some(AgentReadinessUnavailableReason::WorkspaceRootReaderMissing),
        "a served rejection carrying the full text reads back as its reason"
    );
    assert!(is_behavior_unavailable_rejection(&text));
    assert!(text.contains(
        "--path /Users/someone/work --agent-did did:key:agent --home /Users/someone/.gents-other"
    ));
    for (root, home) in [
        ("/one/root", "/one/home"),
        ("/two/root with space", "/two/home"),
    ] {
        let served = workspace_root_reader_missing_message("did:key:agent", root, home);
        assert_eq!(
            unavailable_rejection_reason(&served),
            Some(AgentReadinessUnavailableReason::WorkspaceRootReaderMissing),
            "a grant run against another node's home is still the reader cause: {served}"
        );
    }
}

/// The reason's own wording, served where the runtime knows no root or home,
/// is the same cause and the same call.
#[test]
fn the_reader_reasons_own_wording_names_the_cause_and_the_grant() {
    let message = AgentReadinessUnavailableReason::WorkspaceRootReaderMissing.public_message();
    assert!(message.contains("not a reader of"), "{message}");
    assert!(
        message.contains("gents config workspace-root list"),
        "the fix starts with the call that shows the roots and their readers: {message}"
    );
    assert!(message.contains("grant the reader it names"), "{message}");
    assert!(
        message.contains("adding `--home` with this node's home"),
        "the fix says what a bare `gents` would miss, without a placeholder in the call: {message}"
    );
    assert!(
        !message.contains("<this node's home>"),
        "no placeholder sits inside a copy-pasteable command: {message}"
    );
    assert_eq!(
        unavailable_rejection_reason(message),
        Some(AgentReadinessUnavailableReason::WorkspaceRootReaderMissing)
    );
    assert!(matches!(
        unavailable_rejection_reason(WORKSPACE_ROOT_READER_MISSING_PREFIX),
        Some(AgentReadinessUnavailableReason::WorkspaceRootReaderMissing)
    ));
    assert!(AgentReadinessUnavailableReason::WorkspaceRootReaderMissing.degrades_node());
}

/// The generic wording still means the generic cause, so the split hides
/// nothing that already worked.
#[test]
fn the_generic_tool_surface_wording_keeps_its_own_reason() {
    assert_eq!(
        unavailable_rejection_reason("tool surface is unavailable"),
        Some(AgentReadinessUnavailableReason::ToolSurfaceUnavailable)
    );
    assert_eq!(
        unavailable_rejection_reason(
            "tool surface is unavailable: plugin gents/web_search is installed as sha256:aaa, not the pinned sha256:bbb; reinstall it or update the pin"
        ),
        Some(AgentReadinessUnavailableReason::ToolSurfaceUnavailable)
    );
    assert!(is_behavior_unavailable_rejection(
        "tool surface is unavailable: plugin gents/web_search is installed as sha256:aaa, not the pinned sha256:bbb; reinstall it or update the pin"
    ));
    assert_ne!(
        AgentReadinessUnavailableReason::WorkspaceRootReaderMissing.public_message(),
        AgentReadinessUnavailableReason::ToolSurfaceUnavailable.public_message()
    );
}
