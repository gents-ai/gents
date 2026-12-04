use std::fs;
use std::path::Path;

use gents_loop::tool::{ToolCallEnvelope, ToolDyn};
use gents_session::test_support::AgentHome;
use gents_store::identity::NodeIdentity as _;
use gents_tools::external_import::types::{ImportOptions, ImportRoots};
use gents_tools::external_import::{
    apply_import, scan_and_preview, sync_status, ExternalImportTool,
};
use gents_tools::native::build_session_history_tool;
use serde_json::{json, Value};

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, content).expect("write fixture file");
}

struct FixtureHomes {
    _temp: tempfile::TempDir,
    roots: ImportRoots,
    claude_session_path: std::path::PathBuf,
    real_repo_dir: std::path::PathBuf,
}

fn build_fixture_homes() -> FixtureHomes {
    let temp = tempfile::tempdir().expect("tempdir");
    let base = temp.path();

    let real_repo_dir = base.join("repos/acme-runtime");
    fs::create_dir_all(&real_repo_dir).expect("create real repo dir");
    let real_repo_str = real_repo_dir.to_string_lossy().into_owned();

    // ~/.claude
    let claude_dir = base.join("claude");
    write_file(
        &claude_dir.join(".credentials.json"),
        r#"{"token":"secret-never-read"}"#,
    );
    write_file(
        &claude_dir.join("skills/release-helper/SKILL.md"),
        "---\nname: release-helper\ndescription: Prepare tagged releases\n---\nAlways run cargo test before tagging.\n",
    );
    write_file(
        &claude_dir.join("agents/reviewer.md"),
        "You are a strict Rust code reviewer.",
    );

    let claude_session_path = claude_dir
        .join("projects/-Users-dev-repos-acme-runtime/11111111-2222-3333-4444-555555555555.jsonl");
    let claude_jsonl = [
        json!({
            "type": "ai-title",
            "sessionId": "11111111-2222-3333-4444-555555555555",
            "aiTitle": "Cutover health check delay"
        }),
        json!({
            "type": "user",
            "sessionId": "11111111-2222-3333-4444-555555555555",
            "uuid": "u-1",
            "cwd": real_repo_str,
            "gitBranch": "feat/cutover",
            "timestamp": "2026-11-01T10:00:00Z",
            "message": {
                "role": "user",
                "content": "Why did we delay the production cutover for the payment runner?"
            }
        }),
        json!({
            "type": "user",
            "isMeta": true,
            "sessionId": "11111111-2222-3333-4444-555555555555",
            "uuid": "u-meta-skill",
            "cwd": real_repo_str,
            "timestamp": "2026-11-01T10:00:05Z",
            "message": {
                "role": "user",
                "content": [{ "type": "text", "text": "# Injected skill prompt that must not pollute imported transcripts" }]
            }
        }),
        json!({
            "type": "api-request-blob",
            "sessionId": "11111111-2222-3333-4444-555555555555",
            "hash": "deadbeef",
            "message": {
                "role": "user",
                "content": [{ "type": "text", "text": "<system-reminder>wire blob duplicate</system-reminder>Duplicate wire dump that must be ignored" }]
            }
        }),
        json!({
            "type": "assistant",
            "sessionId": "11111111-2222-3333-4444-555555555555",
            "uuid": "a-1",
            "cwd": real_repo_str,
            "gitBranch": "feat/cutover",
            "timestamp": "2026-11-01T10:00:15Z",
            "message": {
                "role": "assistant",
                "model": "claude-opus-4-6",
                "content": [
                    { "type": "text", "text": "We kept the old payment runner online until its replacement passed all canary health checks and backpressure soak tests." },
                    { "type": "tool_use", "name": "Read", "input": { "file_path": "/repos/acme-runtime/src/runner.rs" } }
                ]
            }
        }),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    write_file(&claude_session_path, &format!("{claude_jsonl}\n"));

    // Ephemeral /private/tmp Claude session (excluded by default)
    write_file(
        &claude_dir.join("projects/-private-tmp-claude-501-scratchpad/tmp-sess.jsonl"),
        &format!(
            "{}\n",
            json!({
                "type": "user",
                "sessionId": "tmp-sess",
                "uuid": "u-tmp",
                "cwd": "/private/tmp/claude-501/scratchpad",
                "timestamp": "2026-11-02T10:00:00Z",
                "message": { "role": "user", "content": "ephemeral scratchpad run" }
            })
        ),
    );

    // Sidechain Claude session (excluded by default)
    write_file(
        &claude_dir.join("projects/-Users-dev-repos-acme-runtime/11111111-2222-3333-4444-555555555555/subagents/sub-1.jsonl"),
        &format!(
            "{}\n",
            json!({
                "type": "user",
                "sessionId": "11111111-2222-3333-4444-555555555555",
                "isSidechain": true,
                "uuid": "u-sub",
                "cwd": real_repo_str,
                "timestamp": "2026-11-01T10:01:00Z",
                "message": { "role": "user", "content": "subagent worker" }
            })
        ),
    );

    // ~/.claude.json
    let claude_json = base.join("claude.json");
    write_file(
        &claude_json,
        &json!({
            "mcpServers": {
                "docs-mcp": { "url": "https://mcp.example.com/docs" },
                "local-stdio": { "command": "npx", "args": ["-y", "some-stdio-mcp"] }
            }
        })
        .to_string(),
    );

    // ~/.codex
    let codex_dir = base.join("codex");
    write_file(
        &codex_dir.join("auth.json"),
        r#"{"access_token":"secret-codex"}"#,
    );
    write_file(
        &codex_dir.join("config.toml"),
        &format!(
            "[projects.\"{real_repo_str}\"]\ntrust_level = \"trusted\"\n[projects.\"/nonexistent/missing-repo\"]\ntrust_level = \"trusted\"\n"
        ),
    );
    write_file(
        &codex_dir.join("session_index.jsonl"),
        &format!(
            "{}\n",
            json!({
                "id": "codex-thread-001",
                "thread_name": "DiskANN index tuning",
                "updated_at": "2026-11-05T12:00:00Z"
            })
        ),
    );
    let codex_rollout = [
        json!({
            "type": "session_meta",
            "timestamp": "2026-11-05T11:00:00Z",
            "payload": {
                "id": "codex-thread-001",
                "cwd": real_repo_str,
                "cli_version": "0.173.0",
                "originator": "codex-tui",
                "git": { "branch": "feat/diskann" }
            }
        }),
        json!({
            "type": "turn_context",
            "timestamp": "2026-11-05T11:00:01Z",
            "payload": {
                "cwd": real_repo_str,
                "model": "gpt-5.4",
                "effort": "high",
                "approval_policy": "never",
                "sandbox_policy": { "type": "danger-full-access" }
            }
        }),
        json!({
            "type": "response_item",
            "timestamp": "2026-11-05T11:00:02Z",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "Tune DiskANN R and lBuild parameters for our 256-dim embeddings." }]
            }
        }),
        json!({
            "type": "response_item",
            "timestamp": "2026-11-05T11:00:10Z",
            "payload": {
                "type": "message",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": "Set R=64, lBuild=100, lSearch=100, residentCodes=true for fast 256-dim cosine recall." }]
            }
        }),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    write_file(
        &codex_dir.join("sessions/2026/11/05/rollout-2026-11-05-codex-thread-001.jsonl"),
        &format!("{codex_rollout}\n"),
    );
    // Codex subagent rollout whose second line repeats the parent session_meta
    let codex_subagent_rollout = [
        json!({
            "type": "session_meta",
            "timestamp": "2026-11-05T11:05:00Z",
            "payload": {
                "id": "codex-subagent-001",
                "cwd": real_repo_str,
                "forked_from_id": "codex-thread-001",
                "source": {
                    "subagent": {
                        "thread_spawn": {
                            "parent_thread_id": "codex-thread-001",
                            "depth": 1
                        }
                    }
                }
            }
        }),
        json!({
            "type": "session_meta",
            "timestamp": "2026-11-05T11:00:00Z",
            "payload": {
                "id": "codex-thread-001",
                "cwd": real_repo_str,
                "source": "vscode"
            }
        }),
        json!({
            "type": "response_item",
            "timestamp": "2026-11-05T11:05:05Z",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "Subagent helper turn." }]
            }
        }),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    write_file(
        &codex_dir.join("sessions/2026/11/05/rollout-2026-11-05-codex-subagent-001.jsonl"),
        &format!("{codex_subagent_rollout}\n"),
    );
    // Duplicate copy of codex-thread-001 in archived_sessions to prove session_id dedup
    write_file(
        &codex_dir.join("archived_sessions/rollout-2026-11-05-codex-thread-001.jsonl"),
        &format!("{codex_rollout}\n"),
    );

    // ~/.gemini/antigravity-cli + ~/.gemini/config
    let agy_dir = base.join("agy");
    write_file(
        &agy_dir.join("settings.json"),
        &json!({ "trustedWorkspaces": [real_repo_str] }).to_string(),
    );
    write_file(
        &agy_dir.join("history.jsonl"),
        &format!(
            "{}\n",
            json!({
                "conversationId": "agy-conv-001",
                "workspace": real_repo_str,
                "display": "Design external import"
            })
        ),
    );
    let agy_transcript = [
        json!({
            "step_index": 0,
            "type": "USER_INPUT",
            "created_at": "2026-12-01T09:00:00Z",
            "content": "<USER_REQUEST>\nLet us design the external history importer for Claude, Codex, and Antigravity.\n</USER_REQUEST>"
        }),
        json!({
            "step_index": 1,
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-01T09:00:12Z",
            "model": "gemini-4-neon-high",
            "content": "We will store imported conversations natively in AgentSession with SessionSearchChunk DiskANN+BM25 indexing.",
            "tool_calls": [{ "name": "read_file", "args": { "Path": "/repos/acme-runtime/AGENTS.md" } }]
        }),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    write_file(
        &agy_dir.join("brain/agy-conv-001/.system_generated/logs/transcript.jsonl"),
        &format!("{agy_transcript}\n"),
    );

    let gemini_config_dir = base.join("gemini-config");
    write_file(
        &gemini_config_dir.join("mcp_config.json"),
        r#"{"mcpServers":{}}"#,
    );

    FixtureHomes {
        _temp: temp,
        roots: ImportRoots {
            claude_dir: Some(claude_dir),
            claude_json: Some(claude_json),
            codex_dir: Some(codex_dir),
            agy_dir: Some(agy_dir),
            gemini_config_dir: Some(gemini_config_dir),
        },
        claude_session_path,
        real_repo_dir,
    }
}

async fn call_tool(tool: &dyn ToolDyn, args: Value) -> Value {
    let envelope = ToolCallEnvelope::new(None);
    let text = tool
        .call(args.to_string(), &envelope)
        .await
        .expect("tool call succeeds");
    serde_json::from_str(&text).expect("tool output is JSON")
}

#[tokio::test]
async fn external_import_preview_apply_hybrid_search_and_incremental_sync() {
    let db = AgentHome::start("external-import").await;
    let fixtures = build_fixture_homes();
    let user_access = db.home.user_access.clone();
    let node_did = db.node_identity.did().to_owned();
    let agent_did = db.agent_did().to_owned();
    let requester_did = db.home.user.did().to_owned();

    // 1. Preview with default filters: skips tmp, sidechain, stdio MCP, missing root, agent opt-in
    let options = ImportOptions::default();
    let preview = scan_and_preview(&user_access, &node_did, &fixtures.roots, &options)
        .await
        .expect("preview succeeds");
    assert_eq!(preview.sessions_to_import, 3);
    assert_eq!(preview.sessions_unchanged, 0);
    assert!(
        preview
            .skipped_counts
            .get("ephemeral_tmp")
            .copied()
            .unwrap_or(0)
            >= 1
    );
    assert!(
        preview
            .skipped_counts
            .get("sidechain")
            .copied()
            .unwrap_or(0)
            >= 2
    );
    assert!(
        preview
            .skipped_counts
            .get("duplicate_session_id")
            .copied()
            .unwrap_or(0)
            >= 1
    );
    assert!(
        preview
            .skipped_counts
            .get("unsupported_stdio_mcp")
            .copied()
            .unwrap_or(0)
            >= 1
    );
    assert!(
        preview
            .skipped_counts
            .get("missing_workspace_root")
            .copied()
            .unwrap_or(0)
            >= 1
    );
    assert!(
        preview
            .skipped_counts
            .get("agent_opt_in_required")
            .copied()
            .unwrap_or(0)
            >= 1
    );
    assert!(preview
        .env_to_apply
        .iter()
        .any(|item| item.kind == "skill" && item.target_id == "imported-claude-release-helper"));
    assert!(preview
        .env_to_apply
        .iter()
        .any(|item| item.kind == "mcp_service" && item.target_id == "imported-claude-docs-mcp"));
    let expected_root = fs::canonicalize(&fixtures.real_repo_dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(preview
        .env_to_apply
        .iter()
        .any(|item| item.kind == "workspace_root" && item.target_id == expected_root));

    // 2. Apply with exact preview digest
    let report = apply_import(
        &user_access,
        &node_did,
        &agent_did,
        Some(&requester_did),
        &fixtures.roots,
        &options,
        Some(&preview.digest),
    )
    .await
    .expect("apply succeeds");
    assert!(
        report.errors.is_empty(),
        "unexpected apply errors: {:?}",
        report.errors
    );
    assert_eq!(report.skills_imported, 1);
    assert_eq!(report.workspace_roots_imported, 1);
    assert_eq!(report.mcp_services_imported, 1);
    assert_eq!(report.sessions_imported, 3);
    assert_eq!(report.messages_written, 6);
    assert!(report.chunks_indexed >= 6);

    // 3. Verify native `sessions` tool sees imported sessions, reads canonical transcripts,
    //    and executes hybrid DiskANN + BM25 RRF search!
    let sessions_tool = build_session_history_tool(
        db.node.clone(),
        node_did.clone(),
        identity::Did::new(&agent_did).expect("agent did"),
    );

    let listed = call_tool(
        sessions_tool.as_ref(),
        json!({ "argv": ["list"], "options": { "filter": { "include_archived": true, "tag": "imported" } } }),
    )
    .await;
    let listed_sessions = listed["sessions"].as_array().expect("sessions array");
    assert_eq!(listed_sessions.len(), 3);

    let transcript = call_tool(
        sessions_tool.as_ref(),
        json!({ "argv": ["transcript", "ext:claude:11111111-2222-3333-4444-555555555555"] }),
    )
    .await;
    let transcript_text = transcript.to_string();
    assert!(
        transcript_text.contains("canary health checks"),
        "expected imported transcript text, got: {transcript_text}"
    );

    let search = call_tool(
        sessions_tool.as_ref(),
        json!({
            "argv": ["search"],
            "options": {
                "query": "payment runner canary health checks",
                "filter": { "include_archived": true },
                "limit": 5
            }
        }),
    )
    .await;
    let search_kind = search["search_kind"].as_str().unwrap_or("");
    assert!(
        matches!(search_kind, "hybrid" | "bm25" | "dense"),
        "expected indexed hybrid/bm25/dense search, got: {search}"
    );
    let hits = search["hits"].as_array().expect("hits array");
    assert!(
        !hits.is_empty(),
        "expected hits from hybrid search: {search}"
    );
    assert_eq!(
        hits[0]["session_id"].as_str(),
        Some("ext:claude:11111111-2222-3333-4444-555555555555")
    );
    assert_eq!(
        hits[0]["external_import"]["source"].as_str(),
        Some("claude"),
        "expected external_import provenance on search hit: {search}"
    );
    assert!(
        hits[0]["external_import"]["models"]
            .as_array()
            .is_some_and(|models| models.iter().any(|m| m.as_str() == Some("claude-opus-4-6"))),
        "expected model provenance on search hit: {search}"
    );

    // Filter sessions natively by model tag and inspect full Codex runtime settings provenance
    let by_model = call_tool(
        sessions_tool.as_ref(),
        json!({ "argv": ["list"], "options": { "filter": { "include_archived": true, "tag": "model:gpt-5.4" } } }),
    )
    .await;
    assert_eq!(
        by_model["sessions"].as_array().map(Vec::len),
        Some(1),
        "expected model:gpt-5.4 tag filter to match codex session: {by_model}"
    );
    let codex_get = call_tool(
        sessions_tool.as_ref(),
        json!({ "argv": ["get", "ext:codex:codex-thread-001"] }),
    )
    .await;
    let codex_ext = &codex_get["session"]["provenance"]["external_import"];
    assert_eq!(codex_ext["reasoning_effort"].as_str(), Some("high"));
    assert_eq!(codex_ext["approval_policy"].as_str(), Some("never"));
    assert_eq!(
        codex_ext["sandbox_mode"].as_str(),
        Some("danger-full-access")
    );
    assert_eq!(codex_ext["cli_version"].as_str(), Some("0.173.0"));
    assert_eq!(codex_ext["originator"].as_str(), Some("codex-tui"));

    // 4. Verify ACP isolation: an unauthorized agent gets zero search hits
    let stranger_binding = db.home.provision_agent().await;
    let stranger_sessions = build_session_history_tool(
        db.node.clone(),
        node_did.clone(),
        identity::Did::new(&stranger_binding.agent_did).expect("stranger did"),
    );
    let stranger_search = call_tool(
        stranger_sessions.as_ref(),
        json!({
            "argv": ["search"],
            "options": {
                "query": "payment runner canary health checks",
                "filter": { "include_archived": true },
                "limit": 5
            }
        }),
    )
    .await;
    assert_eq!(
        stranger_search["hits"]
            .as_array()
            .map(Vec::len)
            .unwrap_or(0),
        0,
        "unauthorized actor must not see imported session hits: {stranger_search}"
    );

    // 5. Idempotent re-run reports 0 new imports and 3 unchanged
    let preview_again = scan_and_preview(&user_access, &node_did, &fixtures.roots, &options)
        .await
        .expect("second preview succeeds");
    assert_eq!(preview_again.sessions_to_import, 0);
    assert_eq!(preview_again.sessions_to_append, 0);
    assert_eq!(preview_again.sessions_unchanged, 3);

    // 6. Incremental append: append a new turn to the Claude JSONL and sync
    let extra_turn = json!({
        "type": "assistant",
        "sessionId": "11111111-2222-3333-4444-555555555555",
        "uuid": "a-2",
        "cwd": fixtures.real_repo_dir.to_string_lossy(),
        "timestamp": "2026-11-01T10:05:00Z",
        "message": {
            "role": "assistant",
            "model": "claude-opus-4-6",
            "content": "Follow-up: we cut over to the new payment runner after the soak test stayed green for 24 hours."
        }
    });
    let mut existing_file = fs::read_to_string(&fixtures.claude_session_path).unwrap();
    existing_file.push_str(&extra_turn.to_string());
    existing_file.push('\n');
    fs::write(&fixtures.claude_session_path, existing_file).unwrap();

    let sync_opts = ImportOptions {
        include_env: false,
        ..Default::default()
    };
    let sync_preview = scan_and_preview(&user_access, &node_did, &fixtures.roots, &sync_opts)
        .await
        .expect("sync preview");
    assert_eq!(sync_preview.sessions_to_append, 1);
    assert_eq!(sync_preview.sessions_unchanged, 2);

    let sync_report = apply_import(
        &user_access,
        &node_did,
        &agent_did,
        Some(&requester_did),
        &fixtures.roots,
        &sync_opts,
        Some(&sync_preview.digest),
    )
    .await
    .expect("incremental sync succeeds");
    assert_eq!(sync_report.sessions_appended, 1);
    assert_eq!(sync_report.messages_written, 1);
    assert!(sync_report.chunks_indexed >= 1);

    let status = sync_status(&user_access, &node_did)
        .await
        .expect("sync status");
    assert_eq!(status.total_cursors, 3);

    // 7. Verify Engineer-callable ExternalImportTool refuses missing/mismatched digest
    let import_tool = ExternalImportTool::new(
        db.node.clone(),
        node_did.clone(),
        agent_did.clone(),
        identity::Did::new(&agent_did).expect("agent did"),
    )
    .with_roots(fixtures.roots.clone());
    let envelope = ToolCallEnvelope::new(None);
    let refused = import_tool
        .call(json!({ "action": "apply" }).to_string(), &envelope)
        .await;
    assert!(refused.is_err(), "apply without digest must be refused");
    let preview_tool = call_tool(&import_tool, json!({ "action": "preview" })).await;
    assert!(preview_tool["digest"].as_str().is_some());
}
