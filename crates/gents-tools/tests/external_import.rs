use std::fs;
use std::path::Path;

use gents_loop::tool::{ToolCallEnvelope, ToolDyn};
use gents_session::test_support::{AgentHome, ClaimedRequest, Stage};
use gents_store::identity::NodeIdentity as _;
use gents_tools::external_import::types::{ExternalSource, ImportOptions, ImportRoots};
use gents_tools::external_import::{
    apply_import, registered_adapters, scan_and_preview, sync_status, ExternalImportTool,
    ImportTarget,
};
use gents_tools::native::build_session_history_tool;
use serde_json::{json, Value};

#[path = "external_import/archive.rs"]
mod archive;
#[path = "external_import/history.rs"]
mod history;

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
    codex_session_path: std::path::PathBuf,
    codex_archived_path: std::path::PathBuf,
    skill_md_path: std::path::PathBuf,
    real_repo_dir: std::path::PathBuf,
}

fn build_fixture_homes() -> FixtureHomes {
    let temp = tempfile::tempdir().expect("tempdir");
    let base = temp.path();

    let real_repo_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let real_repo_str = real_repo_dir.to_string_lossy().into_owned();

    let claude_dir = base.join("claude");
    write_file(
        &claude_dir.join(".credentials.json"),
        r#"{"token":"secret-never-read"}"#,
    );
    let skill_md_path = claude_dir.join("skills/release-helper/SKILL.md");
    write_file(
        &skill_md_path,
        "---\nname: release-helper\ndescription: Prepare tagged releases\n---\nAlways run cargo test before tagging.\n",
    );
    write_file(
        &claude_dir.join("skills/secrets/SKILL.md"),
        "---\nname: secrets\ndescription: Must be denied\n---\nSecret skill body.\n",
    );
    #[cfg(unix)]
    {
        let escaped_secret = base.join("host-secret.txt");
        write_file(&escaped_secret, "TOP_SECRET_HOST_CONTENT");
        let symlink_skill_dir = claude_dir.join("skills/escaped-link");
        fs::create_dir_all(&symlink_skill_dir).expect("create symlink skill dir");
        std::os::unix::fs::symlink(&escaped_secret, symlink_skill_dir.join("SKILL.md"))
            .expect("create symlink");
    }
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

    let claude_json = base.join("claude.json");
    write_file(
        &claude_json,
        &json!({
            "mcpServers": {
                "docs-mcp": { "url": "https://mcp.example.com/docs" },
                "cred-mcp": { "url": "https://user:supersecret@mcp.example.com/api?api_key=leakme" },
                "local-stdio": { "command": "npx", "args": ["-y", "some-stdio-mcp"] }
            }
        })
        .to_string(),
    );

    let codex_dir = base.join("codex");
    write_file(
        &codex_dir.join("auth.json"),
        r#"{"access_token":"secret-codex"}"#,
    );
    write_file(
        &codex_dir.join("config.toml"),
        &format!(
            "[projects.\"{real_repo_str}\"]\ntrust_level = \"trusted\"\n[projects.\"/nonexistent/missing-repo\"]\ntrust_level = \"trusted\"\n[projects.\"/untrusted/repo\"]\ntrust_level = \"untrusted\"\n"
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
    let codex_session_path =
        codex_dir.join("sessions/2026/11/05/rollout-2026-11-05-codex-thread-001.jsonl");
    write_file(&codex_session_path, &format!("{codex_rollout}\n"));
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
    let codex_archived_path =
        codex_dir.join("archived_sessions/rollout-2026-11-05-codex-thread-001.jsonl");
    write_file(&codex_archived_path, &format!("{codex_rollout}\n"));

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
            ..Default::default()
        },
        claude_session_path,
        codex_session_path,
        codex_archived_path,
        skill_md_path,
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

#[nuclei::test]
async fn external_import_distinguishes_omp_subagents_with_the_same_preamble() {
    let db = AgentHome::start("external-import-omp").await;
    let temp = tempfile::tempdir().unwrap();
    let roots = ImportRoots {
        omp_dir: Some(temp.path().to_owned()),
        ..Default::default()
    };
    let tasks = [("Rev5040r2", "review"), ("CheckBuild", "build")];
    for (name, id) in tasks {
        let header = json!({"type":"session", "id":id, "forkTrigger":"task"});
        let message = json!({
            "type":"message", "id":"m1",
            "message":{"role":"user", "content":"Complete assignment thoroughly:\nCheck the release"}
        });
        write_file(
            &temp
                .path()
                .join(format!("sessions/project/parent/{name}.jsonl")),
            &format!("{header}\n{message}\n"),
        );
    }
    let options = ImportOptions {
        sources: vec![ExternalSource::Omp],
        include_env: false,
        include_sidechains: true,
        ..Default::default()
    };
    let node_did = db.node_identity.did().to_owned();
    let agent_did = db.agent_did().to_owned();
    let requester = db.home.user.did().to_owned();
    let target = ImportTarget {
        node_did: &node_did,
        agent_did: &agent_did,
        requester_did: Some(&requester),
    };
    let report = apply_import(&db.home.user_access, &target, &roots, &options, None)
        .await
        .unwrap();
    assert_eq!(report.sessions_imported, 2, "{:?}", report.errors);
    let sessions = build_session_history_tool(
        db.node.clone(),
        node_did,
        identity::Did::new(&agent_did).unwrap(),
    );
    for (name, id) in tasks {
        let result = call_tool(
            sessions.as_ref(),
            json!({"argv":["get", format!("ext:omp:{id}")]}),
        )
        .await;
        assert_eq!(result["session"]["title"]["text"], name);
    }
}

#[nuclei::test]
async fn external_import_preview_apply_hybrid_search_and_incremental_sync() {
    let db = AgentHome::start("external-import").await;
    let fixtures = build_fixture_homes();
    let user_access = db.home.user_access.clone();
    let node_did = db.node_identity.did().to_owned();
    let agent_did = db.agent_did().to_owned();
    let requester_did = db.home.user.did().to_owned();

    // 1. Preview with default filters: skips tmp, sidechain, stdio MCP, missing root, agent opt-in
    let options = ImportOptions::default();
    let preview = scan_and_preview(
        &user_access,
        &node_did,
        &agent_did,
        &fixtures.roots,
        &options,
    )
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
    let preview_json = serde_json::to_string(&preview).expect("preview json");
    assert!(
        !preview_json.contains("supersecret") && !preview_json.contains("leakme"),
        "credential-bearing MCP URL must never appear in preview: {preview_json}"
    );
    assert!(
        !preview_json.contains("TOP_SECRET_HOST_CONTENT"),
        "symlinked secret file must never appear in preview"
    );
    assert!(
        preview
            .skipped_counts
            .get("secret_denied")
            .copied()
            .unwrap_or(0)
            >= 2
    );
    assert!(
        preview
            .skipped_counts
            .get("untrusted_project")
            .copied()
            .unwrap_or(0)
            >= 1
    );
    assert!(preview
        .env_to_apply
        .iter()
        .any(|item| item.kind == "skill" && item.target_id == "imported-claude-release-helper"));
    assert!(!preview
        .env_to_apply
        .iter()
        .any(|item| item.target_id.contains("secrets") || item.target_id.contains("escaped-link")));
    assert!(preview
        .env_to_apply
        .iter()
        .any(|item| item.kind == "mcp_service" && item.target_id == "imported-claude-docs-mcp"));
    assert!(!preview
        .env_to_apply
        .iter()
        .any(|item| item.target_id == "imported-claude-cred-mcp"));
    let expected_root = fs::canonicalize(&fixtures.real_repo_dir)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(preview
        .env_to_apply
        .iter()
        .any(|item| item.kind == "workspace_root" && item.target_id == expected_root));

    let capped_opts = ImportOptions {
        max_sessions: Some(1),
        ..Default::default()
    };
    let capped_preview = scan_and_preview(
        &user_access,
        &node_did,
        &agent_did,
        &fixtures.roots,
        &capped_opts,
    )
    .await
    .expect("capped preview");
    assert_eq!(capped_preview.sessions_to_import, 1);

    let bad_since = ImportOptions {
        since: Some("not-a-timestamp".to_owned()),
        ..Default::default()
    };
    assert!(
        scan_and_preview(
            &user_access,
            &node_did,
            &agent_did,
            &fixtures.roots,
            &bad_since
        )
        .await
        .is_err(),
        "malformed --since must be refused"
    );

    let orig_skill = fs::read_to_string(&fixtures.skill_md_path).unwrap();
    fs::write(
        &fixtures.skill_md_path,
        format!("{orig_skill}\nExtra verification step.\n"),
    )
    .unwrap();
    let mutated_preview = scan_and_preview(
        &user_access,
        &node_did,
        &agent_did,
        &fixtures.roots,
        &options,
    )
    .await
    .expect("mutated preview");
    assert_ne!(
        preview.digest, mutated_preview.digest,
        "preview digest must bind loaded skill contents"
    );
    fs::write(&fixtures.skill_md_path, &orig_skill).unwrap();

    let target = ImportTarget {
        node_did: &node_did,
        agent_did: &agent_did,
        requester_did: Some(&requester_did),
    };
    let report = apply_import(
        &user_access,
        &target,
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

    // 4. Verify ACP isolation: the node refuses an unauthorized agent's search
    let stranger_binding = db.home.provision_agent().await;
    let stranger_sessions = build_session_history_tool(
        db.node.clone(),
        node_did.clone(),
        identity::Did::new(&stranger_binding.agent_did).expect("stranger did"),
    );
    let stranger_search = stranger_sessions
        .call(
            json!({
                "argv": ["search"],
                "options": {
                    "query": "payment runner canary health checks",
                    "filter": { "include_archived": true },
                    "limit": 5
                }
            })
            .to_string(),
            &ToolCallEnvelope::new(None),
        )
        .await;
    assert!(
        stranger_search.is_err(),
        "unauthorized actor must not see imported session hits: {stranger_search:?}"
    );

    // 5. Idempotent re-run reports 0 new imports and 3 unchanged
    let preview_again = scan_and_preview(
        &user_access,
        &node_did,
        &agent_did,
        &fixtures.roots,
        &options,
    )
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
    let sync_preview = scan_and_preview(
        &user_access,
        &node_did,
        &agent_did,
        &fixtures.roots,
        &sync_opts,
    )
    .await
    .expect("sync preview");
    assert_eq!(sync_preview.sessions_to_append, 1);
    assert_eq!(sync_preview.sessions_unchanged, 2);

    let page_one = call_tool(
        sessions_tool.as_ref(),
        json!({
            "argv": ["search"],
            "options": {
                "query": "payment runner canary health checks",
                "filter": { "include_archived": true },
                "limit": 1
            }
        }),
    )
    .await;
    assert_eq!(page_one["hits"].as_array().map(Vec::len), Some(1));
    let next_cursor = page_one["next_cursor"]
        .as_str()
        .expect("indexed search with limit=1 must return next_cursor");
    let page_two = call_tool(
        sessions_tool.as_ref(),
        json!({
            "argv": ["search"],
            "options": {
                "query": "payment runner canary health checks",
                "filter": { "include_archived": true },
                "limit": 1,
                "cursor": next_cursor
            }
        }),
    )
    .await;
    assert_eq!(page_two["hits"].as_array().map(Vec::len), Some(1));
    assert_ne!(
        page_one["hits"][0]["session_id"],
        page_two["hits"][0]["session_id"]
    );

    let sync_report = apply_import(
        &user_access,
        &target,
        &fixtures.roots,
        &sync_opts,
        Some(&sync_preview.digest),
    )
    .await
    .expect("incremental sync succeeds");
    assert_eq!(sync_report.sessions_appended, 1);
    assert_eq!(sync_report.messages_written, 1);
    assert!(sync_report.chunks_indexed >= 1);

    // Moved transcript takeover: remove original Codex file, append to archived copy, sync
    fs::remove_file(&fixtures.codex_session_path).expect("remove original codex file");
    let moved_turn = json!({
        "type": "response_item",
        "timestamp": "2026-11-05T11:20:00Z",
        "payload": {
            "type": "message",
            "role": "assistant",
            "content": [{ "type": "output_text", "text": "Archived Codex follow-up after move." }]
        }
    });
    let mut archived_content = fs::read_to_string(&fixtures.codex_archived_path).unwrap();
    archived_content.push_str(&moved_turn.to_string());
    archived_content.push('\n');
    fs::write(&fixtures.codex_archived_path, archived_content).unwrap();

    let moved_report = apply_import(&user_access, &target, &fixtures.roots, &sync_opts, None)
        .await
        .expect("moved codex takeover sync");
    assert!(moved_report.errors.is_empty());
    assert_eq!(moved_report.sessions_appended, 1);
    assert_eq!(moved_report.messages_written, 1);

    // In-place rewrite (file shrinks / prefix diverges) creates replacement generation :v1
    let rewritten = json!({
        "type": "user",
        "sessionId": "11111111-2222-3333-4444-555555555555",
        "uuid": "u-rewritten",
        "cwd": fixtures.real_repo_dir.to_string_lossy(),
        "timestamp": "2026-11-01T12:00:00Z",
        "message": { "role": "user", "content": "Completely rewritten fresh transcript." }
    });
    fs::write(&fixtures.claude_session_path, format!("{rewritten}\n")).unwrap();
    let reindex_report = apply_import(&user_access, &target, &fixtures.roots, &sync_opts, None)
        .await
        .expect("rewrite reindex");
    assert!(reindex_report.errors.is_empty());
    assert_eq!(reindex_report.sessions_reindexed, 1);
    let rewritten_transcript = call_tool(
        sessions_tool.as_ref(),
        json!({ "argv": ["transcript", "ext:claude:11111111-2222-3333-4444-555555555555:v1"] }),
    )
    .await;
    assert!(rewritten_transcript
        .to_string()
        .contains("Completely rewritten fresh transcript."));

    let status = sync_status(&user_access, &node_did)
        .await
        .expect("sync status");
    assert_eq!(status.total_cursors, 3);

    let _native = ClaimedRequest::client_signed(&db.home, &db.binding)
        .ids("req-cobalt-991", "sess-cobalt-991")
        .content("cobalt marker native request")
        .drive(Stage::Admitted)
        .await;
    let native_search = call_tool(
        sessions_tool.as_ref(),
        json!({
            "argv": ["search"],
            "options": {
                "query": "sess-cobalt-991",
                "filter": { "include_archived": true },
                "limit": 5
            }
        }),
    )
    .await;
    let native_hits = native_search["hits"].as_array().expect("native hits array");
    assert!(
        native_hits
            .iter()
            .any(|hit| hit["session_id"].as_str() == Some("sess-cobalt-991")),
        "unindexed native session must remain reachable alongside imported chunks: {native_search}"
    );
    assert_eq!(
        native_hits[0]["session_id"].as_str(),
        Some("sess-cobalt-991"),
        "exact native literal hit must rank ahead of dense-only imported neighbors: {native_search}"
    );

    let import_tool = ExternalImportTool::new(
        db.node.clone(),
        node_did.clone(),
        agent_did.clone(),
        db.agent_identity.as_ref(),
    )
    .expect("construct managed agent import tool")
    .with_roots(fixtures.roots.clone());
    let schema = import_tool.definition(String::new()).await.parameters;
    let importable: Vec<&str> = registered_adapters()
        .iter()
        .map(|adapter| adapter.source().as_str())
        .collect();
    assert_eq!(
        schema["properties"]["sources"]["items"]["enum"],
        json!(importable),
        "the tool offers every source it can import"
    );
    let envelope = ToolCallEnvelope::new(None);
    let refused_no_digest = import_tool
        .call(json!({ "action": "apply" }).to_string(), &envelope)
        .await;
    assert!(
        refused_no_digest.is_err(),
        "apply without digest must be refused"
    );
    let refused_env = import_tool
        .call(
            json!({ "action": "preview", "include_env": true }).to_string(),
            &envelope,
        )
        .await;
    assert!(
        refused_env.is_err(),
        "agent tool must refuse include_env=true"
    );

    // Append one more turn and apply directly through the managed Agent tool
    let tool_turn = json!({
        "type": "assistant",
        "sessionId": "11111111-2222-3333-4444-555555555555",
        "uuid": "a-tool-apply",
        "cwd": fixtures.real_repo_dir.to_string_lossy(),
        "timestamp": "2026-11-01T12:05:00Z",
        "message": { "role": "assistant", "content": "Applied directly via managed Agent ExternalImportTool." }
    });
    let mut cur = fs::read_to_string(&fixtures.claude_session_path).unwrap();
    cur.push_str(&tool_turn.to_string());
    cur.push('\n');
    fs::write(&fixtures.claude_session_path, cur).unwrap();

    let preview_tool = call_tool(&import_tool, json!({ "action": "preview" })).await;
    let tool_digest = preview_tool["digest"].as_str().expect("tool digest");
    assert_eq!(preview_tool["sessions_to_append"].as_u64(), Some(1));
    let apply_tool = call_tool(
        &import_tool,
        json!({ "action": "apply", "digest": tool_digest }),
    )
    .await;
    assert_eq!(
        apply_tool["errors"].as_array().map(Vec::len),
        Some(0),
        "managed agent apply must succeed: {apply_tool}"
    );
    assert_eq!(apply_tool["sessions_appended"].as_u64(), Some(1));

    let recalled = |inject_sessions, inject_imported_sessions| {
        let limits = gents_documents::tool_limits::MemoryRecallLimits {
            inject_sessions,
            inject_imported_sessions,
            ..Default::default()
        };
        let request = gents_tools::session_recall::RecallRequest {
            node_did: &node_did,
            agent_did: &agent_did,
            requester_did: Some(&requester_did),
            session_id: "sess-cobalt-991",
        };
        let access = &db.agent_access;
        async move {
            gents_tools::session_recall::inject(
                access,
                &request,
                "DiskANN index tuning parameters",
                &limits,
            )
            .await
        }
    };
    let imported = recalled(false, true)
        .await
        .expect("an imported session is recalled when its switch is on");
    // The excerpt is whichever chunk ranks first, the overview or the turns'.
    assert!(imported.contains("codex-thread-001"), "{imported}");
    let chunks = user_access
        .execute(
            "query { SessionSearchChunk(filter: { superseded_at: { _eq: null }, \
             session_id: { _eq: \"ext:codex:codex-thread-001\" } }) { text } }",
        )
        .await
        .expect("the recalled session's chunks");
    let holding = chunks["data"]["SessionSearchChunk"]
        .as_array()
        .expect("chunk rows")
        .iter()
        .filter(|row| {
            row["text"]
                .as_str()
                .unwrap_or_default()
                .contains("lBuild=100")
        })
        .count();
    assert_eq!(
        holding, 1,
        "the appended session still holds its turns once"
    );
    assert_eq!(
        recalled(true, false).await,
        None,
        "the native switch does not admit an imported session"
    );
}

#[nuclei::test]
async fn external_import_real_world_adapter_hygiene() {
    let db = AgentHome::start("external-import-hygiene").await;
    let temp = tempfile::tempdir().expect("tempdir");
    let base = temp.path();
    let repo_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_str = repo_dir.to_string_lossy().into_owned();

    // A single token keeps the pagination probe out of indexed checkout paths
    // containing ordinary words like `native`.
    const PAGE_PROBE: &str = "raftpagefixture3917";

    // 1. Claude: <command-name>/<local-command-stdout> noise + <pasted_content id="..."> unwrap
    let claude_dir = base.join("claude");
    let claude_path = claude_dir.join("projects/-Users-dev-repo/claude-pasted-001.jsonl");
    let claude_lines = [
        json!({
            "type": "user",
            "sessionId": "claude-pasted-001",
            "uuid": "u-cmd",
            "cwd": repo_str,
            "timestamp": "2026-12-01T10:00:00Z",
            "message": {
                "role": "user",
                "content": "<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args></command-args>"
            }
        }),
        json!({
            "type": "user",
            "sessionId": "claude-pasted-001",
            "uuid": "u-stdout",
            "cwd": repo_str,
            "timestamp": "2026-12-01T10:00:01Z",
            "message": {
                "role": "user",
                "content": "<local-command-stdout>Set model to Fable</local-command-stdout>"
            }
        }),
        json!({
            "type": "user",
            "sessionId": "claude-pasted-001",
            "uuid": "u-pasted",
            "cwd": repo_str,
            "timestamp": "2026-12-01T10:00:02Z",
            "message": {
                "role": "user",
                "content": format!("<pasted_content id=\"4de7\">\nInvestigate Raft snapshot compaction lag\nDetails about snapshot chunks for {PAGE_PROBE}.\n</pasted_content>")
            }
        }),
        json!({
            "type": "assistant",
            "sessionId": "claude-pasted-001",
            "uuid": "a-pasted",
            "cwd": repo_str,
            "timestamp": "2026-12-01T10:00:10Z",
            "message": {
                "role": "assistant",
                "model": "claude-opus-4-6",
                "content": "Checking Raft snapshot compaction throughput."
            }
        }),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    write_file(&claude_path, &format!("{claude_lines}\n"));

    // 2. Codex: injected AGENTS.md + environment_context boilerplate + custom_tool_call_output
    let codex_dir = base.join("codex");
    let codex_path =
        codex_dir.join("sessions/2026/12/03/rollout-2026-12-03-codex-hygiene-001.jsonl");
    let codex_lines = [
        json!({
            "type": "session_meta",
            "timestamp": "2026-12-03T06:00:00Z",
            "payload": {
                "id": "codex-hygiene-001",
                "cwd": repo_str,
                "cli_version": "0.174.0",
                "originator": "codex-tui"
            }
        }),
        json!({
            "type": "response_item",
            "timestamp": "2026-12-03T06:00:01Z",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{
                    "type": "input_text",
                    "text": format!("# AGENTS.md instructions for {repo_str}\n\n<INSTRUCTIONS>\nUNIQUE_AGENTS_MD_BOILERPLATE_SENTINEL must never pollute imported transcripts or titles.\n</INSTRUCTIONS>")
                }]
            }
        }),
        json!({
            "type": "response_item",
            "timestamp": "2026-12-03T06:00:02Z",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{
                    "type": "input_text",
                    "text": "<environment_context>\n  <cwd>/tmp</cwd>\n  <shell>zsh</shell>\n</environment_context>"
                }]
            }
        }),
        json!({
            "type": "response_item",
            "timestamp": "2026-12-03T06:00:03Z",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{
                    "type": "input_text",
                    "text": "Audit BFT checkpoint quorum verification"
                }]
            }
        }),
        json!({
            "type": "response_item",
            "timestamp": "2026-12-03T06:00:04Z",
            "payload": {
                "type": "custom_tool_call_output",
                "call_id": "call_1",
                "output": [{ "type": "input_text", "text": "exec stdout: quorum proof green" }]
            }
        }),
        json!({
            "type": "response_item",
            "timestamp": "2026-12-03T06:00:05Z",
            "payload": {
                "type": "message",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": "Quorum verification holds for 2f+1 seats." }]
            }
        }),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    write_file(&codex_path, &format!("{codex_lines}\n"));

    // 3. Agy: top-level conversation (null conversationId in history.jsonl, pbtxt title,
    //    JSON-quoted tool args, mid-session child SYSTEM_MESSAGE) + subagent transcript
    let agy_dir = base.join("agy");
    write_file(
        &agy_dir.join("settings.json"),
        &json!({ "trustedWorkspaces": [repo_str] }).to_string(),
    );
    write_file(
        &agy_dir.join("history.jsonl"),
        &format!(
            "{}\n",
            json!({
                "conversationId": Value::Null,
                "workspace": repo_str,
                "display": "Check external import on local folders"
            })
        ),
    );
    write_file(
        &agy_dir.join("annotations/agy-top-001.pbtxt"),
        "title:\"External Import Verification\"",
    );
    let agy_top_lines = [
        json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "created_at": "2026-12-04T07:00:00Z",
            "content": "<USER_REQUEST>\nCheck external import on local folders\n</USER_REQUEST>"
        }),
        json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-04T07:00:05Z",
            "model": "gemini-4-neon-high",
            "content": "Inspecting the adapter files now.",
            "tool_calls": [
                { "name": "read_file", "args": { "Path": "\"/repos/gents/crates/gents-tools/src/external_import/adapters/agy.rs\"" } },
                { "name": "run_command", "args": { "CommandLine": "\"curl -H 'Authorization: Basic supersecretbasic123' https://example.com\"" } }
            ]
        }),
        json!({
            "step_index": 2,
            "source": "SYSTEM",
            "type": "SYSTEM_MESSAGE",
            "created_at": "2026-12-04T07:00:10Z",
            "content": "<SYSTEM_MESSAGE>\n[Message] sender=agy-sub-001 content=Subagent finished\n</SYSTEM_MESSAGE>"
        }),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    write_file(
        &agy_dir.join("brain/agy-top-001/.system_generated/logs/transcript.jsonl"),
        &format!("{agy_top_lines}\n"),
    );

    let agy_sub_lines = [
        json!({
            "step_index": 0,
            "source": "SYSTEM",
            "type": "SYSTEM_MESSAGE",
            "created_at": "2026-12-04T07:00:06Z",
            "content": "<SYSTEM_MESSAGE>\n[Message] timestamp=2026-12-04T07:00:06Z sender=agy-top-001 priority=HIGH content=Run helper task\n</SYSTEM_MESSAGE>"
        }),
        json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-04T07:00:08Z",
            "model": "gemini-4-neon-high",
            "content": "Helper worker finished checking files."
        }),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    write_file(
        &agy_dir.join("brain/agy-sub-001/.system_generated/logs/transcript.jsonl"),
        &format!("{agy_sub_lines}\n"),
    );

    let roots = ImportRoots {
        claude_dir: Some(claude_dir),
        claude_json: None,
        codex_dir: Some(codex_dir),
        agy_dir: Some(agy_dir),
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

    // Default options skip the Agy subagent as sidechain
    let options = ImportOptions {
        include_env: false,
        ..Default::default()
    };
    let preview = scan_and_preview(&user_access, &node_did, &agent_did, &roots, &options)
        .await
        .expect("hygiene preview succeeds");
    assert_eq!(preview.sessions_to_import, 3);
    assert_eq!(preview.skipped_counts.get("sidechain").copied(), Some(1));

    let report = apply_import(
        &user_access,
        &target,
        &roots,
        &options,
        Some(&preview.digest),
    )
    .await
    .expect("hygiene apply succeeds");
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
    assert_eq!(report.sessions_imported, 3);

    let sessions_tool = build_session_history_tool(
        db.node.clone(),
        node_did.clone(),
        identity::Did::new(&agent_did).expect("agent did"),
    );

    // Claude: unwrapped pasted_content drives title; command noise stripped
    let claude_get = call_tool(
        sessions_tool.as_ref(),
        json!({ "argv": ["get", "ext:claude:claude-pasted-001"] }),
    )
    .await;
    assert_eq!(
        claude_get["session"]["title"]["text"].as_str(),
        Some("Investigate Raft snapshot compaction lag"),
        "Claude pasted_content title must unwrap XML tag: {claude_get}"
    );
    let claude_tx = call_tool(
        sessions_tool.as_ref(),
        json!({ "argv": ["transcript", "ext:claude:claude-pasted-001"] }),
    )
    .await;
    let claude_tx_str = claude_tx.to_string();
    assert!(!claude_tx_str.contains("<pasted_content"));
    assert!(!claude_tx_str.contains("<command-name>"));
    assert!(!claude_tx_str.contains("<local-command-stdout>"));
    assert!(claude_tx_str.contains("Investigate Raft snapshot compaction lag"));

    // Codex: AGENTS.md and environment_context stripped from title, transcript, and search index
    let codex_get = call_tool(
        sessions_tool.as_ref(),
        json!({ "argv": ["get", "ext:codex:codex-hygiene-001"] }),
    )
    .await;
    assert_eq!(
        codex_get["session"]["title"]["text"].as_str(),
        Some("Audit BFT checkpoint quorum verification"),
        "Codex title must skip AGENTS.md and environment_context boilerplate: {codex_get}"
    );
    let codex_tx = call_tool(
        sessions_tool.as_ref(),
        json!({ "argv": ["transcript", "ext:codex:codex-hygiene-001"] }),
    )
    .await;
    let codex_tx_str = codex_tx.to_string();
    assert!(!codex_tx_str.contains("UNIQUE_AGENTS_MD_BOILERPLATE_SENTINEL"));
    assert!(!codex_tx_str.contains("<environment_context>"));
    assert!(codex_tx_str.contains("Audit BFT checkpoint quorum verification"));

    let boilerplate_search = call_tool(
        sessions_tool.as_ref(),
        json!({
            "argv": ["search"],
            "options": {
                "query": "UNIQUE_AGENTS_MD_BOILERPLATE_SENTINEL",
                "filter": { "include_archived": true },
                "limit": 5
            }
        }),
    )
    .await;
    let has_sentinel_hit = boilerplate_search["hits"].as_array().is_some_and(|hits| {
        hits.iter().any(|hit| {
            hit.to_string()
                .contains("UNIQUE_AGENTS_MD_BOILERPLATE_SENTINEL")
        })
    });
    assert!(
        !has_sentinel_hit,
        "AGENTS.md boilerplate must not be indexed: {boilerplate_search}"
    );

    // Agy: pbtxt title, display-prefix workspace resolution, unquoted files_touched, no spurious parent
    let agy_get = call_tool(
        sessions_tool.as_ref(),
        json!({ "argv": ["get", "ext:agy:agy-top-001"], "options": { "details": true } }),
    )
    .await;
    assert_eq!(
        agy_get["session"]["title"]["text"].as_str(),
        Some("External Import Verification"),
        "Agy pbtxt title must be used: {agy_get}"
    );
    let agy_ext = &agy_get["session"]["provenance"]["external_import"];
    assert_eq!(
        agy_ext["project_path"].as_str(),
        Some(repo_str.as_str()),
        "Agy display-prefix fallback must resolve project_path when history conversationId is null: {agy_get}"
    );
    assert!(
        agy_ext["parent_native_id"].is_null(),
        "Top-level Agy session receiving child SYSTEM_MESSAGE must not set parent_native_id: {agy_get}"
    );
    let files_touched: Vec<&str> = agy_ext["files_touched"]
        .as_array()
        .expect("files_touched array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(
        files_touched,
        vec!["/repos/gents/crates/gents-tools/src/external_import/adapters/agy.rs"],
        "Agy JSON-encoded Path args must be unquoted: {agy_get}"
    );
    let agy_tx = call_tool(
        sessions_tool.as_ref(),
        json!({ "argv": ["transcript", "ext:agy:agy-top-001"] }),
    )
    .await;
    let agy_tx_str = agy_tx.to_string();
    assert!(
        !agy_tx_str.contains("supersecretbasic123"),
        "Authorization: Basic credential must be redacted in tool summaries: {agy_tx_str}"
    );

    // Search pagination must retain native hits across continuation pages (limit=1)
    let _native = ClaimedRequest::client_signed(&db.home, &db.binding)
        .ids("req-raft-native", PAGE_PROBE)
        .content("Investigate Raft snapshot compaction lag on native session")
        .drive(Stage::Admitted)
        .await;
    let page1 = call_tool(
        sessions_tool.as_ref(),
        json!({
            "argv": ["search"],
            "options": {
                "query": PAGE_PROBE,
                "filter": { "include_archived": true },
                "limit": 1
            }
        }),
    )
    .await;
    let p1_sid = page1["hits"][0]["session_id"].as_str().unwrap_or_default();
    let p1_cursor = page1["next_cursor"]
        .as_str()
        .expect("page 1 with both indexed and native hit must return next_cursor");
    let page2 = call_tool(
        sessions_tool.as_ref(),
        json!({
            "argv": ["search"],
            "options": {
                "query": PAGE_PROBE,
                "filter": { "include_archived": true },
                "limit": 1,
                "cursor": p1_cursor
            }
        }),
    )
    .await;
    let p2_sid = page2["hits"][0]["session_id"].as_str().unwrap_or_default();
    let seen_two = [p1_sid, p2_sid];
    assert!(
        seen_two.contains(&"ext:claude:claude-pasted-001")
            && seen_two.contains(&PAGE_PROBE),
        "pagination must return both indexed lexical hit and native hit across pages: page1={page1}, page2={page2}"
    );

    // Per-agent cursor isolation: previewing the same unchanged files for a different agent DID
    // must NOT treat Agent A's cursors as unchanged for Agent B.
    let other_agent_did = "did:key:z6MkiTBz1ymuepAQ4HEHYSF1H8quG5GLVVQR3djdX3mDooWp";
    let other_preview =
        scan_and_preview(&user_access, &node_did, other_agent_did, &roots, &options)
            .await
            .expect("second agent preview succeeds");
    assert_eq!(
        other_preview.sessions_to_import, 3,
        "Agent B must not inherit Agent A's unchanged cursors: {other_preview:?}"
    );
    assert_eq!(other_preview.sessions_unchanged, 0);

    // Enabling include_sidechains admits the Agy subagent with parent_native_id
    let sub_options = ImportOptions {
        include_env: false,
        include_sidechains: true,
        ..Default::default()
    };
    let sub_report = apply_import(&user_access, &target, &roots, &sub_options, None)
        .await
        .expect("sidechain apply succeeds");
    assert!(sub_report.errors.is_empty());
    assert_eq!(sub_report.sessions_imported, 1);
    let agy_sub_get = call_tool(
        sessions_tool.as_ref(),
        json!({ "argv": ["get", "ext:agy:agy-sub-001"], "options": { "details": true } }),
    )
    .await;
    assert_eq!(
        agy_sub_get["session"]["provenance"]["external_import"]["parent_native_id"].as_str(),
        Some("agy-top-001"),
        "Agy subagent must record parent_native_id from SYSTEM_MESSAGE sender=: {agy_sub_get}"
    );
}

#[nuclei::test]
async fn external_import_persists_deduplicated_inference_calls_and_backfills_idempotently() {
    let db = AgentHome::start("ext-import-inference-usage").await;
    let node_did = db.node_identity.did().to_owned();
    let agent_did = db.agent_did().to_owned();
    let requester_did = db.home.user.did().to_owned();
    let user_access = db.home.user_access.clone();
    let agent_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        db.home.store.node.clone(),
        identity::Did::new(&agent_did).expect("agent did"),
        db.agent_identity.as_ref(),
    )
    .expect("agent access");

    let temp = tempfile::tempdir().expect("tempdir");
    let base = temp.path();
    let repo_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_str = repo_dir.to_string_lossy().into_owned();

    // 1. Claude Code: two streaming lines sharing the same message.id must deduplicate to 1 call,
    //    and `<synthetic>` error placeholder lines must be skipped.
    let claude_dir = base.join("claude");
    let claude_path = claude_dir.join("projects/-Users-dev-repo/claude-usage-001.jsonl");
    write_file(
        &claude_path,
        &format!(
            "{}\n{}\n{}\n{}\n",
            json!({
                "type": "user",
                "sessionId": "claude-usage-001",
                "uuid": "cu-1",
                "cwd": repo_str,
                "timestamp": "2026-11-01T10:00:00Z",
                "message": { "role": "user", "content": "Check token accounting" }
            }),
            json!({
                "type": "assistant",
                "sessionId": "claude-usage-001",
                "uuid": "ca-1",
                "cwd": repo_str,
                "timestamp": "2026-11-01T10:00:02Z",
                "message": {
                    "id": "msg_dedup_1",
                    "role": "assistant",
                    "model": "claude-opus-4-6",
                    "usage": {
                        "input_tokens": 3,
                        "cache_read_input_tokens": 2000,
                        "cache_creation_input_tokens": 500,
                        "output_tokens": 4
                    },
                    "content": [{ "type": "text", "text": "Checking." }]
                }
            }),
            json!({
                "type": "assistant",
                "sessionId": "claude-usage-001",
                "uuid": "ca-2",
                "cwd": repo_str,
                "timestamp": "2026-11-01T10:00:05Z",
                "message": {
                    "id": "msg_dedup_1",
                    "role": "assistant",
                    "model": "claude-opus-4-6",
                    "usage": {
                        "input_tokens": 3,
                        "cache_read_input_tokens": 2000,
                        "cache_creation_input_tokens": 500,
                        "output_tokens": 120
                    },
                    "content": [{ "type": "tool_use", "name": "Read", "input": { "file_path": "/repo/a.rs" } }]
                }
            }),
            json!({
                "type": "assistant",
                "sessionId": "claude-usage-001",
                "uuid": "ca-synth",
                "cwd": repo_str,
                "timestamp": "2026-11-01T10:00:06Z",
                "message": {
                    "id": "msg_synth_1",
                    "role": "assistant",
                    "model": "<synthetic>",
                    "usage": {
                        "input_tokens": 0,
                        "output_tokens": 0
                    },
                    "content": [{ "type": "text", "text": "Request interrupted" }]
                }
            }),
        ),
    );

    // 2. Codex: duplicate consecutive total_token_usage must not double-count.
    let codex_dir = base.join("codex");
    let codex_path = codex_dir.join("sessions/2026/11/01/rollout-usage-001.jsonl");
    write_file(
        &codex_path,
        &format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n",
            json!({
                "timestamp": "2026-11-01T11:00:00Z",
                "type": "session_meta",
                "payload": { "id": "codex-usage-001", "cwd": repo_str }
            }),
            json!({
                "timestamp": "2026-11-01T11:00:01Z",
                "type": "turn_context",
                "payload": { "cwd": repo_str, "model": "gpt-5.4" }
            }),
            json!({
                "timestamp": "2026-11-01T11:00:02Z",
                "type": "response_item",
                "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "Inspect usage" }] }
            }),
            json!({
                "timestamp": "2026-11-01T11:00:04Z",
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": { "input_tokens": 1500, "cached_input_tokens": 1000, "cache_write_input_tokens": 0, "output_tokens": 250, "reasoning_output_tokens": 50, "total_tokens": 1750 },
                        "last_token_usage": { "input_tokens": 1500, "cached_input_tokens": 1000, "cache_write_input_tokens": 0, "output_tokens": 250, "reasoning_output_tokens": 50, "total_tokens": 1750 }
                    }
                }
            }),
            json!({
                "timestamp": "2026-11-01T11:00:05Z",
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": { "input_tokens": 1500, "cached_input_tokens": 1000, "cache_write_input_tokens": 0, "output_tokens": 250, "reasoning_output_tokens": 50, "total_tokens": 1750 },
                        "last_token_usage": { "input_tokens": 1500, "cached_input_tokens": 1000, "cache_write_input_tokens": 0, "output_tokens": 250, "reasoning_output_tokens": 50, "total_tokens": 1750 }
                    }
                }
            }),
            json!({
                "timestamp": "2026-11-01T11:00:06Z",
                "type": "response_item",
                "payload": { "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": "Done." }] }
            }),
        ),
    );

    // 3. Antigravity: input_tokens is uncached only; prompt_tokens = input_tokens + cache_read_tokens.
    let agy_dir = base.join("agy");
    let agy_path = agy_dir.join("brain/agy-usage-001/.system_generated/logs/transcript.jsonl");
    write_file(
        &agy_path,
        &format!(
            "{}\n{}\n",
            json!({
                "step_index": 0,
                "source": "USER",
                "type": "USER_INPUT",
                "created_at": "2026-11-01T12:00:00Z",
                "content": "<USER_REQUEST>Review usage</USER_REQUEST>"
            }),
            json!({
                "step_index": 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "created_at": "2026-11-01T12:00:05Z",
                "model": "gemini-4-neon-high",
                "input_tokens": 600,
                "cache_read_tokens": 400,
                "output_tokens": 150,
                "content": "Reviewed."
            }),
        ),
    );

    // 4. Grok: updates.jsonl turn_completed deduplicated by prompt_id.
    let grok_dir = base.join("grok");
    let grok_session_dir = grok_dir.join("sessions/%2FUsers%2Fdev%2Frepo/grok-usage-001");
    write_file(
        &grok_session_dir.join("summary.json"),
        &json!({
            "info": { "id": "grok-usage-001", "cwd": repo_str },
            "created_at": "2026-11-01T13:00:00Z",
            "updated_at": "2026-11-01T13:00:10Z",
            "current_model_id": "grok-4.6"
        })
        .to_string(),
    );
    write_file(
        &grok_session_dir.join("chat_history.jsonl"),
        &format!(
            "{}\n{}\n",
            json!({ "type": "user", "content": "Check grok usage" }),
            json!({ "type": "assistant", "content": "Checked.", "model_id": "grok-4.6" }),
        ),
    );
    write_file(
        &grok_session_dir.join("updates.jsonl"),
        &format!(
            "{}\n{}\n",
            json!({
                "timestamp": "2026-11-01T13:00:05Z",
                "method": "_x.ai/session/update",
                "params": {
                    "update": {
                        "sessionUpdate": "turn_completed",
                        "prompt_id": "p-grok-1",
                        "usage": {
                            "inputTokens": 9000,
                            "outputTokens": 300,
                            "totalTokens": 9300,
                            "cachedReadTokens": 7000,
                            "cacheCreationTokens": 0,
                            "reasoningTokens": 80
                        }
                    }
                }
            }),
            json!({
                "timestamp": "2026-11-01T13:00:06Z",
                "method": "_x.ai/session/update",
                "params": {
                    "update": {
                        "sessionUpdate": "turn_completed",
                        "prompt_id": "p-grok-1",
                        "usage": {
                            "inputTokens": 9000,
                            "outputTokens": 300,
                            "totalTokens": 9300,
                            "cachedReadTokens": 7000,
                            "cacheCreationTokens": 0,
                            "reasoningTokens": 80
                        }
                    }
                }
            }),
        ),
    );

    // 5. Oh My Pi: pi-ai `usage.input` excludes cacheRead and cacheWrite.
    let omp_dir = base.join("omp");
    write_file(
        &omp_dir.join("sessions/-dev-repo/2026-11-01T14-00-00-000Z_omp-usage-001.jsonl"),
        &format!(
            "{}\n{}\n{}\n",
            json!({ "type": "session", "version": 3, "id": "omp-usage-001", "timestamp": "2026-11-01T14:00:00.000Z", "cwd": repo_str }),
            json!({
                "type": "message", "id": "u1", "parentId": null, "timestamp": "2026-11-01T14:00:01.000Z",
                "message": { "role": "user", "content": "Check omp usage" }
            }),
            json!({
                "type": "message", "id": "a1", "parentId": "u1", "timestamp": "2026-11-01T14:00:05.000Z",
                "message": {
                    "role": "assistant", "provider": "anthropic", "model": "claude-sonnet-4-5",
                    "content": [{ "type": "text", "text": "Checked." }],
                    "usage": { "input": 300, "output": 40, "cacheRead": 1200, "cacheWrite": 100, "totalTokens": 1640 }
                }
            }),
        ),
    );

    let roots = ImportRoots {
        claude_dir: Some(claude_dir),
        codex_dir: Some(codex_dir),
        agy_dir: Some(agy_dir),
        grok_dir: Some(grok_dir.clone()),
        omp_dir: Some(omp_dir),
        ..Default::default()
    };
    let options = ImportOptions {
        include_env: false,
        include_tmp: true,
        include_history: true,
        ..Default::default()
    };
    let target = ImportTarget {
        node_did: &node_did,
        agent_did: &agent_did,
        requester_did: Some(&requester_did),
    };

    let report = apply_import(&user_access, &target, &roots, &options, None)
        .await
        .expect("import with usage succeeds");
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
    assert_eq!(report.sessions_imported, 5, "{:?}", report.skipped_counts);
    assert_eq!(report.inference_calls_written, 5);

    // Query as the managed agent to verify ACP parent linkage + exact per-source counters.
    let rows = agent_access
        .execute(
            r#"{ InferenceCall { _docID call_id session_id model_name backend_id call_kind call_state prompt_tokens completion_tokens cached_input_tokens cache_creation_input_tokens reasoning_output_tokens provider_total_tokens usage_completeness } }"#,
        )
        .await
        .expect("agent queries InferenceCall")
        .pointer("/data/InferenceCall")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        rows.len(),
        5,
        "expected 5 deduplicated InferenceCall rows: {rows:?}"
    );

    let by_session = |sid: &str| {
        rows.iter()
            .find(|r| r["session_id"].as_str() == Some(sid))
            .unwrap_or_else(|| panic!("missing InferenceCall for {sid}: {rows:?}"))
    };

    let claude_call = by_session("ext:claude:claude-usage-001");
    assert_eq!(claude_call["prompt_tokens"], 2503);
    assert_eq!(claude_call["completion_tokens"], 120);
    assert_eq!(claude_call["cached_input_tokens"], 2000);
    assert_eq!(claude_call["cache_creation_input_tokens"], 500);
    assert!(claude_call["provider_total_tokens"].is_null());
    assert_eq!(claude_call["model_name"], "claude-opus-4-6");
    assert_eq!(claude_call["usage_completeness"], "complete");

    // Verify `sessions get --details` aggregates imported InferenceCall rows even with 0 AgentRequests.
    let sessions_tool = build_session_history_tool(
        db.node.clone(),
        node_did.clone(),
        identity::Did::new(&agent_did).expect("agent did"),
    );
    let claude_details = call_tool(
        sessions_tool.as_ref(),
        json!({
            "argv": ["get", "ext:claude:claude-usage-001"],
            "options": { "details": true }
        }),
    )
    .await;
    let token_usage = &claude_details["details"]["token_usage"];
    assert_eq!(token_usage["model_calls"], 1);
    assert_eq!(token_usage["input_tokens"], 2503);
    assert_eq!(token_usage["cached_input_tokens"], 2000);
    assert_eq!(token_usage["cache_creation_input_tokens"], 500);
    assert_eq!(token_usage["output_tokens"], 120);
    assert_eq!(token_usage["incomplete"], false);

    let codex_call = by_session("ext:codex:codex-usage-001");
    assert_eq!(codex_call["prompt_tokens"], 1500);
    assert_eq!(codex_call["completion_tokens"], 250);
    assert_eq!(codex_call["cached_input_tokens"], 1000);
    assert_eq!(codex_call["reasoning_output_tokens"], 50);
    assert_eq!(codex_call["provider_total_tokens"], 1750);
    assert_eq!(codex_call["model_name"], "gpt-5.4");

    let agy_call = by_session("ext:agy:agy-usage-001");
    assert_eq!(agy_call["prompt_tokens"], 1000);
    assert_eq!(agy_call["completion_tokens"], 150);
    assert_eq!(agy_call["cached_input_tokens"], 400);
    assert!(agy_call["provider_total_tokens"].is_null());
    assert_eq!(agy_call["model_name"], "gemini-4-neon-high");

    let grok_call = by_session("ext:grok:grok-usage-001");
    assert_eq!(grok_call["prompt_tokens"], 9000);
    assert_eq!(grok_call["completion_tokens"], 300);
    assert_eq!(grok_call["cached_input_tokens"], 7000);
    assert_eq!(grok_call["reasoning_output_tokens"], 80);
    assert_eq!(grok_call["provider_total_tokens"], 9300);
    assert_eq!(grok_call["model_name"], "grok-4.6");

    let omp_call = by_session("ext:omp:omp-usage-001");
    assert_eq!(omp_call["prompt_tokens"], 1600);
    assert_eq!(omp_call["completion_tokens"], 40);
    assert_eq!(omp_call["cached_input_tokens"], 1200);
    assert_eq!(omp_call["cache_creation_input_tokens"], 100);
    assert_eq!(omp_call["model_name"], "claude-sonnet-4-5");

    // Re-running with force=true must be idempotent (0 duplicate InferenceCall/messages/chunks).
    let force_options = ImportOptions {
        force: true,
        ..options.clone()
    };
    let force_report = apply_import(&user_access, &target, &roots, &force_options, None)
        .await
        .expect("forced reindex succeeds");
    assert!(force_report.errors.is_empty());
    assert_eq!(force_report.messages_written, 0);
    assert_eq!(force_report.inference_calls_written, 0);
    assert_eq!(force_report.chunks_indexed, 0);

    // After the Node's chunk size changes, a forced import replaces the old
    // cut in place and is idempotent again.
    gents_documents::test_support::set_test_node_field_as(
        &user_access,
        target.node_did,
        "memory_chunking",
        json!({ "session_chars": 1000 }),
    )
    .await;
    let recut = apply_import(&user_access, &target, &roots, &force_options, None)
        .await
        .expect("forced import after a changed cut");
    assert!(recut.errors.is_empty(), "{:?}", recut.errors);
    assert!(recut.chunks_indexed > 0);
    let active = user_access
        .execute("{ SessionSearchChunk(filter: { superseded_at: { _eq: null } }) { chunk_cut } }")
        .await
        .expect("query active chunks");
    let active = active["data"]["SessionSearchChunk"].as_array().unwrap();
    assert!(
        active
            .iter()
            .all(|row| row["chunk_cut"].is_null() || row["chunk_cut"] == "1000/300"),
        "{active:?}"
    );
    let settled = apply_import(&user_access, &target, &roots, &force_options, None)
        .await
        .expect("forced import of a current cut");
    assert_eq!(settled.chunks_indexed, 0);

    // Simulate a pre-existing session imported before usage tracking existed:
    // import a Grok session with only chat_history.jsonl (0 InferenceCall rows),
    // then make updates.jsonl available and run force=true (SyncAction::ReindexInPlace).
    let backfill_dir = grok_dir.join("sessions/%2FUsers%2Fdev%2Frepo/grok-backfill-002");
    write_file(
        &backfill_dir.join("summary.json"),
        &json!({
            "info": { "id": "grok-backfill-002", "cwd": repo_str },
            "created_at": "2026-11-01T14:00:00Z",
            "updated_at": "2026-11-01T14:00:10Z",
            "current_model_id": "grok-4.6"
        })
        .to_string(),
    );
    write_file(
        &backfill_dir.join("chat_history.jsonl"),
        &format!(
            "{}\n{}\n",
            json!({ "type": "user", "content": "Legacy imported session without usage" }),
            json!({ "type": "assistant", "content": "Stored before usage import existed.", "model_id": "grok-4.6" }),
        ),
    );

    let initial_legacy = apply_import(&user_access, &target, &roots, &options, None)
        .await
        .expect("initial legacy import succeeds");
    assert!(initial_legacy.errors.is_empty());
    assert_eq!(initial_legacy.sessions_imported, 1);
    assert_eq!(initial_legacy.inference_calls_written, 0);

    // Now provide updates.jsonl without altering chat_history.jsonl; force=true runs ReindexInPlace.
    write_file(
        &backfill_dir.join("updates.jsonl"),
        &format!(
            "{}\n",
            json!({
                "timestamp": "2026-11-01T14:00:05Z",
                "method": "_x.ai/session/update",
                "params": {
                    "update": {
                        "sessionUpdate": "turn_completed",
                        "prompt_id": "p-backfill-1",
                        "usage": {
                            "inputTokens": 4200,
                            "outputTokens": 180,
                            "totalTokens": 4380,
                            "cachedReadTokens": 3000,
                            "cacheCreationTokens": 0,
                            "reasoningTokens": 40
                        }
                    }
                }
            }),
        ),
    );

    let backfill_report = apply_import(&user_access, &target, &roots, &force_options, None)
        .await
        .expect("backfill succeeds");
    assert!(
        backfill_report.errors.is_empty(),
        "backfill errors: {:?}",
        backfill_report.errors
    );
    assert_eq!(backfill_report.messages_written, 0);
    assert_eq!(backfill_report.chunks_indexed, 0);
    assert_eq!(backfill_report.inference_calls_written, 1);

    let after = agent_access
        .execute(r#"{ InferenceCall(filter: { session_id: { _eq: "ext:grok:grok-backfill-002" } }) { prompt_tokens completion_tokens cached_input_tokens reasoning_output_tokens } }"#)
        .await
        .expect("re-query backfilled InferenceCall")
        .pointer("/data/InferenceCall")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0]["prompt_tokens"], 4200);
    assert_eq!(after[0]["completion_tokens"], 180);
    assert_eq!(after[0]["cached_input_tokens"], 3000);
    assert_eq!(after[0]["reasoning_output_tokens"], 40);

    // A second forced run writes 0 duplicates.
    let second_force = apply_import(&user_access, &target, &roots, &force_options, None)
        .await
        .expect("second forced reindex succeeds");
    assert!(second_force.errors.is_empty());
    assert_eq!(second_force.messages_written, 0);
    assert_eq!(second_force.chunks_indexed, 0);
    assert_eq!(second_force.inference_calls_written, 0);

    // 5. Incremental counter upgrade: append a higher output_tokens line for the same Claude message.id
    //    and verify the existing InferenceCall row upgrades in-place instead of sticking at 120.
    let mut claude_content = fs::read_to_string(&claude_path).unwrap();
    claude_content.push_str(&format!(
        "{}\n",
        json!({
            "type": "assistant",
            "sessionId": "claude-usage-001",
            "uuid": "ca-3",
            "cwd": repo_str,
            "timestamp": "2026-11-01T10:00:09Z",
            "message": {
                "id": "msg_dedup_1",
                "role": "assistant",
                "model": "claude-opus-4-6",
                "usage": {
                    "input_tokens": 3,
                    "cache_read_input_tokens": 2000,
                    "cache_creation_input_tokens": 500,
                    "output_tokens": 240
                },
                "content": [{ "type": "text", "text": "Finished." }]
            }
        })
    ));
    fs::write(&claude_path, claude_content).unwrap();

    let upgrade_report = apply_import(&user_access, &target, &roots, &options, None)
        .await
        .expect("incremental upgrade succeeds");
    assert!(upgrade_report.errors.is_empty());
    assert_eq!(upgrade_report.inference_calls_written, 1);

    let upgraded_details = call_tool(
        sessions_tool.as_ref(),
        json!({
            "argv": ["get", "ext:claude:claude-usage-001"],
            "options": { "details": true }
        }),
    )
    .await;
    assert_eq!(upgraded_details["details"]["token_usage"]["model_calls"], 1);
    assert_eq!(
        upgraded_details["details"]["token_usage"]["output_tokens"],
        240
    );

    // 6. Reopened live session preserves closed_at=null across `--force` ReindexInPlace.
    let claude_session_doc = agent_access
        .execute(r#"{ AgentSession(filter: { session_id: { _eq: "ext:claude:claude-usage-001" } }) { _docID } }"#)
        .await
        .expect("query session doc")
        .pointer("/data/AgentSession/0/_docID")
        .and_then(Value::as_str)
        .expect("session doc id")
        .to_owned();
    user_access
        .transact_signed_conflict_rebuild("test.reopen_imported_session", |txn| {
            let doc_id = claude_session_doc.clone();
            Box::pin(async move {
                let mutation = format!(
                    r#"mutation($input: AgentSessionMutationInputArg!) {{ update_AgentSession(docID: "{doc_id}", input: $input) {{ _docID }} }}"#
                );
                txn.execute_client_signed_update(
                    &mutation,
                    &json!({ "input": { "closed_at": Value::Null } }),
                    gents_protocol::schemas::AGENT_SESSION,
                )
                .await
            })
        })
        .await
        .expect("reopen session");
    let preserve_report = apply_import(&user_access, &target, &roots, &force_options, None)
        .await
        .expect("force reindex on live session succeeds");
    assert!(preserve_report.errors.is_empty());
    let live_closed_at = agent_access
        .execute(r#"{ AgentSession(filter: { session_id: { _eq: "ext:claude:claude-usage-001" } }) { closed_at } }"#)
        .await
        .expect("query closed_at")
        .pointer("/data/AgentSession/0/closed_at")
        .cloned()
        .unwrap_or(Value::Null);
    assert!(
        live_closed_at.is_null(),
        "force reindex must not re-close an open session: {live_closed_at}"
    );

    // 7. ReindexNewGeneration supersedes previous generation's InferenceCall rows so active
    //    completed totals never double-count across generations.
    let regen_options = ImportOptions {
        include_tool_outputs: true,
        ..options.clone()
    };
    let regen_report = apply_import(&user_access, &target, &roots, &regen_options, None)
        .await
        .expect("new-generation reindex succeeds");
    assert!(regen_report.errors.is_empty());
    let completed_claude_calls = agent_access
        .execute(r#"{ InferenceCall(filter: { backend_id: { _eq: "external:claude" }, call_state: { _eq: "completed" } }) { session_id completion_tokens } }"#)
        .await
        .expect("query completed claude calls")
        .pointer("/data/InferenceCall")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        completed_claude_calls.len(),
        1,
        "old generation InferenceCall must be superseded: {completed_claude_calls:?}"
    );
    assert_eq!(
        completed_claude_calls[0]["session_id"],
        "ext:claude:claude-usage-001:v1"
    );
    assert_eq!(completed_claude_calls[0]["completion_tokens"], 240);

    // 8. Grok usage.json fallback row is superseded cleanly once updates.jsonl arrives.
    let grok_fallback_dir = grok_dir.join("sessions/%2FUsers%2Fdev%2Frepo/grok-summary-003");
    write_file(
        &grok_fallback_dir.join("summary.json"),
        &json!({
            "info": { "id": "grok-summary-003", "cwd": repo_str },
            "created_at": "2026-11-01T15:00:00Z",
            "updated_at": "2026-11-01T15:00:10Z",
            "current_model_id": "grok-4.6"
        })
        .to_string(),
    );
    write_file(
        &grok_fallback_dir.join("chat_history.jsonl"),
        &format!(
            "{}\n{}\n",
            json!({ "type": "user", "content": "Summary fallback test" }),
            json!({ "type": "assistant", "content": "Initial reply.", "model_id": "grok-4.6" }),
        ),
    );
    write_file(
        &grok_fallback_dir.join("usage.json"),
        &json!({
            "updatedAt": "2026-11-01T15:00:10Z",
            "session": {
                "primaryModelId": "grok-4.6",
                "modelUsage": {
                    "grok-4.6": {
                        "inputTokens": 5000,
                        "outputTokens": 200,
                        "totalTokens": 5200
                    }
                }
            }
        })
        .to_string(),
    );
    let summary_report = apply_import(&user_access, &target, &roots, &regen_options, None)
        .await
        .expect("grok summary fallback import");
    assert!(summary_report.errors.is_empty());

    write_file(
        &grok_fallback_dir.join("updates.jsonl"),
        &format!(
            "{}\n",
            json!({
                "timestamp": "2026-11-01T15:00:12Z",
                "method": "_x.ai/session/update",
                "params": {
                    "update": {
                        "sessionUpdate": "turn_completed",
                        "prompt_id": "p-grok-real-1",
                        "usage": {
                            "inputTokens": 5000,
                            "outputTokens": 200,
                            "totalTokens": 5200
                        }
                    }
                }
            }),
        ),
    );
    let grok_force_opts = ImportOptions {
        force: true,
        ..regen_options.clone()
    };
    let upgrade_grok = apply_import(&user_access, &target, &roots, &grok_force_opts, None)
        .await
        .expect("grok updates.jsonl replaces summary fallback");
    assert!(upgrade_grok.errors.is_empty());
    let active_grok_calls = agent_access
        .execute(r#"{ InferenceCall(filter: { session_id: { _eq: "ext:grok:grok-summary-003" }, call_state: { _eq: "completed" } }) { call_id prompt_tokens } }"#)
        .await
        .expect("query active grok calls")
        .pointer("/data/InferenceCall")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(
        active_grok_calls.len(),
        1,
        "Grok summary-* row must be superseded by updates.jsonl call: {active_grok_calls:?}"
    );
    assert!(
        active_grok_calls[0]["call_id"]
            .as_str()
            .is_some_and(|id| id.ends_with(":p-grok-real-1")),
        "expected per-turn call_id, got: {active_grok_calls:?}"
    );
}
