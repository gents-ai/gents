use std::fs;
use std::path::Path;

use gents_observe::dataset_export::types::{
    DatasetExportError, DatasetExportOptions, DatasetRow, ExportSource,
};
use gents_observe::dataset_export::{export_dataset, export_dataset_with_scanner};
use gents_protocol::message::Message;
use gents_session::request::lifecycle::RequestTerminalOutcome;
use gents_session::test_support::{AgentHome, ClaimedRequest, Stage};
use gents_store::identity::NodeIdentity as _;
use gents_tools::external_import::types::{ExternalSource, ImportOptions, ImportRoots};
use gents_tools::external_import::{apply_import, ImportTarget};
use serde_json::json;

fn write_file(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, body).unwrap();
}

#[nuclei::test]
async fn export_dataset_covers_native_and_imported_sessions_with_fail_closed_scrubbing() {
    let home = AgentHome::start("dataset-export-e2e").await;
    let node_did = home.store.node_identity.did().to_owned();
    let agent_did = home.agent_did().to_owned();
    let user_did = home.user.did().to_owned();

    // 1. Create a real native Gents session with user, tool_call, tool_result, and assistant turns.
    let mut native_claimed = ClaimedRequest::client_signed(&home, &home.binding)
        .ids("req-native-1", "native-export-001")
        .drive(Stage::Executing)
        .await;
    let writer = native_claimed
        .writer
        .as_ref()
        .expect("Executing stage attaches a stream writer");
    writer
        .publish_authored_message(
            &native_claimed.lifecycle,
            "turn-1-user",
            &Message::user(
                "Inspect /Users/alice/dev/gents and verify Authorization: Bearer tok_native_secret_123456",
            ),
        )
        .await
        .unwrap();
    let reply_doc_id = writer
        .publish_authored_message(
            &native_claimed.lifecycle,
            "turn-1-assistant",
            &Message::assistant(
                "Build in /Users/alice/dev/gents is green; token handling looks safe.",
            ),
        )
        .await
        .unwrap();
    native_claimed
        .lifecycle
        .terminalize_owned(
            RequestTerminalOutcome::Completed,
            gents_protocol::output::TerminalOutput::Message {
                message_doc_id: reply_doc_id,
            },
            None,
        )
        .await
        .unwrap();

    // 2. Import two external Claude sessions (one redactable secret, one unterminated private key -> hold-back).
    let ext_root = tempfile::tempdir().unwrap();
    let claude_dir = ext_root.path().join("claude");
    let project_cwd = std::env::current_dir().unwrap();
    let claude_clean_or_redact = [
        json!({
            "type": "user",
            "uuid": "c1",
            "sessionId": "claude-export-001",
            "cwd": project_cwd.to_string_lossy(),
            "gitBranch": "feat/export",
            "timestamp": "2026-12-02T10:00:00Z",
            "message": {
                "role": "user",
                "content": "How do I rotate sk-ant-api03-99887766554433221100aabbccdd safely?"
            }
        })
        .to_string(),
        json!({
            "type": "assistant",
            "uuid": "c2",
            "sessionId": "claude-export-001",
            "timestamp": "2026-12-02T10:00:10Z",
            "message": {
                "role": "assistant",
                "model": "claude-sonnet-4-6",
                "content": [{"type": "text", "text": "Store keys in your OS keychain and revoke old tokens."}]
            }
        })
        .to_string(),
        json!({
            "type": "user",
            "uuid": "c3",
            "sessionId": "claude-export-001",
            "timestamp": "2026-12-02T10:01:00Z",
            "message": {
                "role": "user",
                "content": "Notify ops@acme-corp.org once rotated."
            }
        })
        .to_string(),
        json!({
            "type": "assistant",
            "uuid": "c4",
            "sessionId": "claude-export-001",
            "timestamp": "2026-12-02T10:01:10Z",
            "message": {
                "role": "assistant",
                "model": "claude-sonnet-4-6",
                "content": [{"type": "text", "text": "Will send a confirmation note after rotation."}]
            }
        })
        .to_string(),
    ]
    .join("\n");
    write_file(
        &claude_dir.join("projects/-Users-dev-gents/claude-export-001.jsonl"),
        &claude_clean_or_redact,
    );

    let claude_unterminated_key = [
        json!({
            "type": "user",
            "uuid": "h1",
            "sessionId": "claude-holdback-001",
            "cwd": project_cwd.to_string_lossy(),
            "timestamp": "2026-12-02T11:00:00Z",
            "message": {
                "role": "user",
                "content": "Debug this key:\n-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSj"
            }
        })
        .to_string(),
        json!({
            "type": "assistant",
            "uuid": "h2",
            "sessionId": "claude-holdback-001",
            "timestamp": "2026-12-02T11:00:10Z",
            "message": {
                "role": "assistant",
                "model": "claude-sonnet-4-6",
                "content": [{"type": "text", "text": "Never paste raw private keys into transcripts."}]
            }
        })
        .to_string(),
    ]
    .join("\n");
    write_file(
        &claude_dir.join("projects/-Users-dev-gents/claude-holdback-001.jsonl"),
        &claude_unterminated_key,
    );

    let import_roots = ImportRoots {
        claude_dir: Some(claude_dir),
        claude_json: None,
        codex_dir: None,
        agy_dir: None,
        gemini_config_dir: None,
        ..Default::default()
    };
    let import_opts = ImportOptions {
        sources: vec![ExternalSource::Claude],
        include_env: false,
        include_history: true,
        archive_imported: true,
        ..ImportOptions::default()
    };
    let import_target = ImportTarget {
        node_did: &node_did,
        agent_did: &agent_did,
        requester_did: Some(&user_did),
    };
    let import_report = apply_import(
        &home.user_access,
        &import_target,
        &import_roots,
        &import_opts,
        None,
    )
    .await
    .unwrap();
    assert_eq!(import_report.sessions_imported, 2);

    // 3. Export ALL sources (native + imported) to JSONL + dataset card.
    let out_dir = tempfile::tempdir().unwrap();
    let out_jsonl = out_dir.path().join("train.jsonl");
    let out_card = out_dir.path().join("README.md");

    let exported = export_dataset(
        &home.user_access,
        &node_did,
        &DatasetExportOptions::default(),
        Some(&out_jsonl),
        Some(&out_card),
    )
    .await
    .unwrap();

    assert_eq!(
        exported.report.rows_emitted, 2,
        "native + 1 redactable claude session"
    );
    assert_eq!(
        exported.report.rows_held_back, 1,
        "unterminated PEM key held back"
    );
    assert_eq!(exported.report.rows_redacted, 2);
    assert_eq!(exported.report.by_source.get("native"), Some(&1));
    assert_eq!(exported.report.by_source.get("claude"), Some(&1));
    assert_eq!(exported.report.held_back.len(), 1);
    assert_eq!(
        exported.report.held_back[0].session_id,
        "ext:claude:claude-holdback-001"
    );

    // Verify JSONL file has zero leaked secrets and valid TRL messages structure.
    let raw_jsonl = fs::read_to_string(&out_jsonl).unwrap();
    assert!(!raw_jsonl.contains("tok_native_secret_123456"));
    assert!(!raw_jsonl.contains("sk-ant-api03-99887766554433221100aabbccdd"));
    assert!(!raw_jsonl.contains("ops@acme-corp.org"));
    assert!(!raw_jsonl.contains("/Users/alice/"));
    assert!(!raw_jsonl.contains("MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSj"));
    assert!(raw_jsonl.contains("[REDACTED:api_key]"));
    assert!(raw_jsonl.contains("[REDACTED:auth_header]"));
    assert!(raw_jsonl.contains("[REDACTED:home_path]"));
    assert!(raw_jsonl.contains("[REDACTED:email]"));

    let parsed_rows: Vec<DatasetRow> = raw_jsonl
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(parsed_rows.len(), 2);

    let native_row = parsed_rows
        .iter()
        .find(|row| row.metadata.source == "native")
        .expect("native row must be present");
    assert_eq!(native_row.metadata.turns, 1);
    assert_eq!(native_row.messages.len(), 2);
    assert_eq!(native_row.messages[0].role, "user");
    assert_eq!(native_row.messages[1].role, "assistant");

    let claude_row = parsed_rows
        .iter()
        .find(|row| row.metadata.source == "claude")
        .expect("claude row must be present");
    assert_eq!(claude_row.metadata.turns, 2);
    assert_eq!(claude_row.metadata.models, vec!["claude-sonnet-4-6"]);

    let card = fs::read_to_string(&out_card).unwrap();
    assert!(card.contains("path: train.jsonl"));
    assert!(card.contains("| `native` | 1 |"));
    assert!(card.contains("| `claude` | 1 |"));
    assert!(card.contains("**Rows held back (fail-closed)**: 1"));

    // 4. Filter: --source native returns ONLY native.
    let native_only = export_dataset(
        &home.user_access,
        &node_did,
        &DatasetExportOptions {
            sources: vec![ExportSource::Native],
            dry_run: true,
            ..DatasetExportOptions::default()
        },
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(native_only.report.rows_emitted, 1);
    assert_eq!(native_only.rows[0].metadata.source, "native");

    // 5. Filter: --exclude-archived skips archived imported sessions while keeping active native.
    let active_only = export_dataset(
        &home.user_access,
        &node_did,
        &DatasetExportOptions {
            include_archived: false,
            dry_run: true,
            ..DatasetExportOptions::default()
        },
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(active_only.report.rows_emitted, 1);
    assert_eq!(active_only.rows[0].metadata.source, "native");
    assert_eq!(active_only.report.skipped.archived, 2);

    // 6. Filter: --min-turns 2 keeps only the 2-turn Claude session.
    let min_turns = export_dataset(
        &home.user_access,
        &node_did,
        &DatasetExportOptions {
            min_turns: 2,
            dry_run: true,
            ..DatasetExportOptions::default()
        },
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(min_turns.report.rows_emitted, 1);
    assert_eq!(min_turns.rows[0].metadata.source, "claude");

    // 7. Fail-closed refusal when scanner is unavailable.
    let refused_path = out_dir.path().join("must-not-exist.jsonl");
    let err = export_dataset_with_scanner(
        &home.user_access,
        &node_did,
        &DatasetExportOptions::default(),
        Some(&refused_path),
        None,
        false,
    )
    .await
    .err()
    .expect("scanner unavailability must fail closed");
    assert!(matches!(err, DatasetExportError::ScannerUnavailable));
    assert!(!refused_path.exists());
}
