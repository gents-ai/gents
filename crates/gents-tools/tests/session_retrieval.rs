use std::fs;
use std::path::Path;

use gents_loop::tool::{ToolCallEnvelope, ToolDyn};
use gents_session::test_support::{AgentHome, ClaimedRequest, Stage};
use gents_store::identity::NodeIdentity as _;
use gents_tools::external_import::types::{ImportOptions, ImportRoots};
use gents_tools::external_import::{apply_import, ImportTarget};
use gents_tools::native::build_session_history_tool;
use serde_json::{json, Value};

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, content).expect("write fixture file");
}

async fn call_tool(tool: &dyn ToolDyn, args: Value) -> Value {
    let envelope = ToolCallEnvelope::new(None);
    let text = tool
        .call(args.to_string(), &envelope)
        .await
        .expect("tool call succeeds");
    serde_json::from_str(&text).expect("tool output is JSON")
}

#[nuclei::test]
async fn session_retrieval_search_exchange_oneline_sketch_scan_and_range_transcript() {
    let db = AgentHome::start("session-retrieval").await;
    let temp = tempfile::tempdir().expect("tempdir");
    let base = temp.path();
    let repo_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_str = repo_dir.to_string_lossy().into_owned();

    // Multi-topic imported Claude session with 10 turns spanning 3 distinct topics
    // so MMR sketch, in-session scan, range transcript, and exchange enrichment all exercise real multi-turn structure.
    let claude_dir = base.join("claude");
    let session_path = claude_dir.join("projects/-Users-dev-gents/retrieval-sess-001.jsonl");
    let turns = [
        (
            "user",
            "2026-12-01T09:00:00Z",
            "Opening ask: audit DiskANN vector recall and Regolith SST compaction latency.",
        ),
        (
            "assistant",
            "2026-12-01T09:00:10Z",
            "Starting with DiskANN: R=64 and lBuild=100 give 98% recall on 256-dim embeddings.",
        ),
        (
            "user",
            "2026-12-01T09:01:00Z",
            "Now inspect the P2P enrollment handshake and PINC post-quantum hybrid key exchange.",
        ),
        (
            "assistant",
            "2026-12-01T09:01:15Z",
            "PINC combines X25519 with ML-KEM-768 and signs identity proofs using Ed25519+ML-DSA-65. Marker: QUORUM_NEEDLE_42.",
        ),
        (
            "user",
            "2026-12-01T09:02:00Z",
            "Let's also check TLA+ liveness fairness in EpochLog.tla and SlotCertificate.tla.",
        ),
        (
            "assistant",
            "2026-12-01T09:02:20Z",
            "EpochLog weak fairness guarantees view-change progress under partial synchrony. Another mention of quorum_needle_42 here.",
        ),
        (
            "user",
            "2026-12-01T09:03:00Z",
            "Summarize the final release checklist for RC4 before tagging.",
        ),
        (
            "assistant",
            "2026-12-01T09:03:30Z",
            "Closing verdict: RC4 passes lean-regen, DiskANN recall, PINC handshake, and EpochLog TLC checks.",
        ),
    ];

    let mut lines = vec![json!({
        "type": "ai-title",
        "sessionId": "retrieval-sess-001",
        "aiTitle": "RC4 DiskANN, PINC and EpochLog Audit"
    })
    .to_string()];
    for (idx, (role, ts, text)) in turns.iter().enumerate() {
        lines.push(
            json!({
                "type": role,
                "sessionId": "retrieval-sess-001",
                "uuid": format!("turn-{idx}"),
                "cwd": repo_str,
                "timestamp": ts,
                "message": {
                    "role": role,
                    "model": "claude-opus-4-6",
                    "content": text
                }
            })
            .to_string(),
        );
    }
    write_file(&session_path, &format!("{}\n", lines.join("\n")));

    let roots = ImportRoots {
        claude_dir: Some(claude_dir),
        claude_json: None,
        codex_dir: None,
        agy_dir: None,
        gemini_config_dir: None,
        ..Default::default()
    };
    let user_access = db.home.user_access.clone();
    let node_did = db.node_identity.did().to_owned();
    let agent_did = db.agent_did().to_owned();
    let requester_did = db.home.user.did().to_owned();
    let target = ImportTarget {
        node_did: &node_did,
        agent_did: &agent_did,
        requester_did: Some(&requester_did),
    };
    let options = ImportOptions {
        include_env: false,
        ..Default::default()
    };
    let report = apply_import(&user_access, &target, &roots, &options, None)
        .await
        .expect("import succeeds");
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
    assert_eq!(report.sessions_imported, 1);

    let sessions_tool = build_session_history_tool(
        db.node.clone(),
        node_did.clone(),
        identity::Did::new(&agent_did).expect("agent did"),
    );

    // 1. Search returns enclosing exchange context + ready-to-run next_call
    let search = call_tool(
        sessions_tool.as_ref(),
        json!({
            "argv": ["search", "PINC ML-KEM-768"],
            "options": {
                "filter": { "include_archived": true },
                "limit": 5
            }
        }),
    )
    .await;
    let first_hit = &search["hits"][0];
    assert_eq!(
        first_hit["session_id"].as_str(),
        Some("ext:claude:retrieval-sess-001"),
        "expected imported session hit: {search}"
    );
    assert!(
        first_hit["exchange"]["opening_user"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "hit must include enclosing opening_user: {first_hit}"
    );
    assert!(
        first_hit["exchange"]["closing_assistant"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "hit must include enclosing closing_assistant: {first_hit}"
    );
    let next_call = first_hit["next_call"].clone();
    assert_eq!(
        next_call["argv"],
        json!(["transcript", "ext:claude:retrieval-sess-001"])
    );
    assert!(next_call["options"]["from_sequence"].is_u64());
    assert!(next_call["options"]["to_sequence"].is_u64());

    // Follow next_call straight into range-sliced transcript
    let followed = call_tool(sessions_tool.as_ref(), next_call).await;
    let followed_msgs = followed["messages"].as_array().expect("messages array");
    assert!(
        !followed_msgs.is_empty(),
        "following search next_call must return transcript slice: {followed}"
    );

    // 2. Search with oneline: true returns compact provenance + range + preview + next_call
    let oneline = call_tool(
        sessions_tool.as_ref(),
        json!({
            "argv": ["search", "PINC ML-KEM-768"],
            "options": {
                "filter": { "include_archived": true },
                "oneline": true,
                "limit": 5
            }
        }),
    )
    .await;
    let ol_hit = &oneline["hits"][0];
    let line = ol_hit["line"].as_str().expect("oneline hit has line");
    assert!(
        line.starts_with("[claude/"),
        "oneline hit should start with source/repo provenance: {line}"
    );
    assert!(
        !line.contains('\n'),
        "oneline hit must be single-line: {line}"
    );
    assert_eq!(ol_hit["source"].as_str(), Some("claude"));
    assert_eq!(
        ol_hit["next_call"]["argv"],
        json!(["transcript", "ext:claude:retrieval-sess-001"])
    );

    // 3. Range transcript slicing (from_sequence..=to_sequence) + invalid range refusal
    let slice = call_tool(
        sessions_tool.as_ref(),
        json!({
            "argv": ["transcript", "ext:claude:retrieval-sess-001"],
            "options": { "from_sequence": 2, "to_sequence": 4 }
        }),
    )
    .await;
    let slice_seqs: Vec<u64> = slice["messages"]
        .as_array()
        .expect("slice messages")
        .iter()
        .filter_map(|m| m["sequence"].as_u64())
        .collect();
    assert_eq!(slice_seqs, vec![2, 3, 4]);

    let bad_range = sessions_tool
        .call(
            json!({
                "argv": ["transcript", "ext:claude:retrieval-sess-001"],
                "options": { "from_sequence": 5, "to_sequence": 2 }
            })
            .to_string(),
            &ToolCallEnvelope::new(None),
        )
        .await;
    assert!(bad_range.is_err(), "from_sequence > to_sequence must fail");

    // 4. In-session literal scan (case-insensitive, reading order, range-scoped)
    let scan_all = call_tool(
        sessions_tool.as_ref(),
        json!({
            "argv": ["scan", "quorum_needle_42", "ext:claude:retrieval-sess-001"]
        }),
    )
    .await;
    let match_seqs: Vec<u64> = scan_all["matches"]
        .as_array()
        .expect("scan matches")
        .iter()
        .filter_map(|m| m["sequence"].as_u64())
        .collect();
    assert_eq!(
        match_seqs,
        vec![3, 5],
        "expected both case-insensitive matches in reading order: {scan_all}"
    );
    assert_eq!(
        scan_all["matches"][0]["next_call"]["options"]["from_sequence"],
        json!(2)
    );
    assert_eq!(
        scan_all["matches"][0]["next_call"]["options"]["to_sequence"],
        json!(4)
    );

    let scan_scoped = call_tool(
        sessions_tool.as_ref(),
        json!({
            "argv": ["scan", "quorum_needle_42", "ext:claude:retrieval-sess-001"],
            "options": { "from_sequence": 4, "to_sequence": 7 }
        }),
    )
    .await;
    let scoped_seqs: Vec<u64> = scan_scoped["matches"]
        .as_array()
        .expect("scoped matches")
        .iter()
        .filter_map(|m| m["sequence"].as_u64())
        .collect();
    assert_eq!(scoped_seqs, vec![5]);

    // 5. Zero-LLM MMR sketch on indexed session: anchors opening & closing in chronological order within max_chars
    let sketch = call_tool(
        sessions_tool.as_ref(),
        json!({
            "argv": ["sketch", "ext:claude:retrieval-sess-001"],
            "options": { "units": 4, "max_chars": 1200 }
        }),
    )
    .await;
    assert_eq!(sketch["method"].as_str(), Some("mmr_indexed"));
    assert!(
        sketch["chars_used"].as_u64().unwrap_or(u64::MAX) <= 1200,
        "sketch must honor max_chars budget: {sketch}"
    );
    let sketch_units = sketch["units"].as_array().expect("sketch units");
    assert!(!sketch_units.is_empty() && sketch_units.len() <= 4);
    assert_eq!(sketch_units[0]["kind"].as_str(), Some("opening"));
    assert_eq!(
        sketch_units.last().and_then(|u| u["kind"].as_str()),
        Some("closing")
    );
    let starts: Vec<u64> = sketch_units
        .iter()
        .filter_map(|u| u["turn_start"].as_u64())
        .collect();
    assert!(
        starts.windows(2).all(|pair| pair[0] <= pair[1]),
        "sketch units must be in chronological order: {starts:?}"
    );

    // 6. Native unindexed session works seamlessly with sketch + ACP isolation blocks unauthorized actor
    let _native = ClaimedRequest::client_signed(&db.home, &db.binding)
        .ids("req-native-sketch", "sess-native-sketch")
        .content("Native session marker")
        .drive(Stage::Admitted)
        .await;
    let native_sketch = call_tool(
        sessions_tool.as_ref(),
        json!({ "argv": ["sketch", "sess-native-sketch"] }),
    )
    .await;
    assert_eq!(
        native_sketch["session_id"].as_str(),
        Some("sess-native-sketch")
    );
    assert_eq!(native_sketch["source"].as_str(), Some("native"));

    let stranger_did =
        identity::Did::new("did:key:z6MkiTBz1ymuepAQ4HEHYSF1H8quG5GLVVQR3djdX3mDooWp")
            .expect("stranger did");
    let stranger_tool = build_session_history_tool(db.node.clone(), node_did.clone(), stranger_did);
    let stranger_sketch = stranger_tool
        .call(
            json!({ "argv": ["sketch", "ext:claude:retrieval-sess-001"] }).to_string(),
            &ToolCallEnvelope::new(None),
        )
        .await;
    assert!(
        stranger_sketch.is_err(),
        "unauthorized actor must not sketch imported session"
    );
    let stranger_scan = stranger_tool
        .call(
            json!({ "argv": ["scan", "quorum_needle_42", "ext:claude:retrieval-sess-001"] })
                .to_string(),
            &ToolCallEnvelope::new(None),
        )
        .await;
    assert!(
        stranger_scan.is_err(),
        "unauthorized actor must not scan imported session"
    );
}
