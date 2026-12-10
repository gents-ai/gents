use crate::test_support::doubles::PostStatusTool;
use gents_loop::tool::{ToolDyn, ToolError, UnparseableArgsKind};

fn large_steward_markdown_body() -> String {
    let mut body = String::new();
    body.push_str("# Steward Status — host-check\n\n");
    body.push_str("## Summary\n\nUpdate surface scan complete.\n\n");
    for i in 0..40 {
        body.push_str(&format!("### Finding {i}\n\n"));
        body.push_str("Matched the quarantine regex `\\d+\\.\\d+` against ");
        body.push_str("the path `C:\\Program Files\\vendor\\agent` and the ");
        body.push_str("UNC share `\\\\nas\\share\\drop`.\n\n");
        body.push_str("```sh\ngrep -E '\\bv\\d+\\b' /var/log/host.log\n```\n\n");
        body.push_str("Notes: escaped tab \\t and newline \\n appear literally ");
        body.push_str("in the operator's pasted command line.\n\n");
    }
    assert!(
        body.len() >= 5_000,
        "body should be a realistic large report (~5-8 KB), got {} bytes",
        body.len()
    );
    body
}

fn arguments_with_single_backslash_escape() -> String {
    let valid = serde_json::json!({
        "report_type": "steward",
        "scope": "host:studio-2",
        "body": large_steward_markdown_body(),
        "findings": [
            "regex \\d+ matched on C:\\temp\\foo",
            "path \\\\nas\\share unreachable"
        ]
    })
    .to_string();
    valid.replace("\\\\", "\\")
}

fn arguments_truncated_mid_object(cut_at: usize) -> String {
    let valid = serde_json::json!({
        "report_type": "steward",
        "scope": "host:studio-2",
        "body": large_steward_markdown_body(),
        "findings": ["first finding", "second finding"]
    })
    .to_string();
    let mut end = cut_at.min(valid.len());
    while !valid.is_char_boundary(end) {
        end -= 1;
    }
    valid[..end].to_string()
}

#[nuclei::test]
async fn post_status_json_single_backslash_escape_recovers_and_posts() {
    let args = arguments_with_single_backslash_escape();
    assert!(
        serde_json::from_str::<serde_json::Value>(&args).is_err(),
        "the corrupted single-backslash payload should be invalid JSON pre-repair"
    );
    let tool = PostStatusTool;

    let output = ToolDyn::call(&tool, args, &gents_loop::tool::ToolCallEnvelope::default())
        .await
        .expect("a single-backslash escape in a large post_status body should be repaired client-side and the tool should run");
    assert!(
        output.contains("posted") || output.contains("true"),
        "expected the post_status tool to execute and report success, got: {output}"
    );
}

#[nuclei::test]
async fn post_status_json_truncated_body_is_rejected_not_posted() {
    let args = arguments_truncated_mid_object(5_037);
    let tool = PostStatusTool;

    let error = ToolDyn::call(&tool, args, &gents_loop::tool::ToolCallEnvelope::default())
        .await
        .expect_err("a truncated post_status arguments string must NOT post; it must be rejected");

    match error {
        ToolError::UnparseableArgs { kind, reason } => {
            assert_eq!(
                kind,
                UnparseableArgsKind::Malformed,
                "a parser EOF cannot authenticate a provider token limit"
            );
            assert!(
                reason.contains("EOF while parsing"),
                "diagnostic: expected a serde_json EOF reason (client parser), got: {reason}"
            );
        }
        other => {
            panic!("expected ToolError::UnparseableArgs {{ Malformed }}, got: {other:?}")
        }
    }
}

#[nuclei::test]
async fn post_status_json_incomplete_input_is_rejected_at_every_offset() {
    let tool = PostStatusTool;
    for cut_at in [4_096usize, 5_037, 6_500, 8_000] {
        let args = arguments_truncated_mid_object(cut_at);
        let error = ToolDyn::call(&tool, args, &gents_loop::tool::ToolCallEnvelope::default())
            .await
            .err()
            .unwrap_or_else(|| panic!("cut at {cut_at} should error, not post"));
        match error {
            ToolError::UnparseableArgs { kind, .. } => assert_eq!(
                kind,
                UnparseableArgsKind::Malformed,
                "cut at {cut_at} has no provider token-limit observation"
            ),
            other => panic!("cut at {cut_at}: expected UnparseableArgs, got {other:?}"),
        }
    }
}
