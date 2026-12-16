use crate::support::*;

use std::time::Duration;

use anyhow::{Context, Result};
use gents_inference::test_support::scripted_backend::StreamResponse;
use serde_json::Value;

const ASK: &str = r#"{"title":"Probe","question":{"prompt":"Which size?","options":[{"id":"small","label":"Small"},{"id":"large","label":"Large"}]}}"#;
const DECISION: &str = "Decision on Probe: Small (small)";

/// The text of the last user message a completion request carries.
fn last_user_text(request: &Value) -> String {
    request["messages"]
        .as_array()
        .and_then(|messages| {
            messages
                .iter()
                .rev()
                .find(|message| message["role"] == "user")
        })
        .map(|message| match &message["content"] {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .unwrap_or_default()
}

fn asking_model(request: &Value) -> Option<StreamResponse> {
    Some(if last_user_text(request).contains(DECISION) {
        StreamResponse::text("answer received")
    } else if request_has_tool_result_message(request) {
        StreamResponse::text("asked")
    } else {
        StreamResponse::tool_call("call-ask", "ask", ASK)
    })
}

fn question_cli(home: &std::path::Path, graphql: &str, args: &[&str]) -> Result<Value> {
    let mut argv = vec!["automation", "question"];
    argv.extend_from_slice(args);
    argv.extend_from_slice(&["--graphql", graphql]);
    run_cli_json(home, &argv)
}

#[nuclei::test(threads = 2)]
async fn a_question_asked_in_a_session_is_listed_and_answered_from_the_cli() -> Result<()> {
    let runtime = CliServedMockHome::builder("cli-question")
        .scripted(|builder| builder.respond(asking_model))
        .boot()
        .await?;
    let home = runtime.home_dir().to_path_buf();
    let graphql = runtime.graphql().to_owned();
    let node_did = runtime.node_did().to_owned();

    run_cli_json(
        &home,
        &[
            "utils",
            "debug",
            "request",
            "submit",
            "--graphql",
            &graphql,
            "--node-did",
            &node_did,
            "--content",
            "Ask me which size to use.",
            "--timeout-secs",
            "60",
            "--poll-secs",
            "1",
        ],
    )?;

    let open = question_cli(&home, &graphql, &["list"])?;
    let rows = open.as_array().context("question list array")?;
    assert_eq!(rows.len(), 1, "{open}");
    assert_eq!(rows[0]["title"], "Probe");
    assert_eq!(rows[0]["status"], "open");
    let doc_id = rows[0]["_docID"]
        .as_str()
        .context("question doc id")?
        .to_owned();
    let shown = question_cli(&home, &graphql, &["show", &doc_id])?;
    assert_eq!(shown["_docID"], doc_id.as_str());

    let answered = question_cli(&home, &graphql, &["answer", &doc_id, "--option", "small"])?;
    assert_eq!(answered["question_doc_id"], doc_id.as_str());
    assert_eq!(answered["session_id"], rows[0]["session_id"]);
    let request_id = answered["request_id"]
        .as_str()
        .context("reply request id")?;
    wait_for_request_lifecycle_state(
        &graphql,
        request_id,
        &["completed"],
        Duration::from_secs(60),
    )
    .await?;

    let shown = question_cli(&home, &graphql, &["show", &doc_id])?;
    assert_eq!(shown["status"], "answered", "{shown}");
    let answers = graphql_query(
        &graphql,
        &format!(
            r#"{{ QuestionAnswer(filter: {{ question_doc_id: {{ _eq: "{}" }} }}) {{ _docID reply_request_doc_id }} }}"#,
            escape_graphql_string(&doc_id)
        ),
    )
    .await?;
    let answer = first_graphql_row(&answers, "QuestionAnswer")?;
    assert_eq!(answer["reply_request_doc_id"], answered["request_doc_id"]);
    assert!(
        runtime
            .mock()
            .observed_completion_bodies()
            .iter()
            .any(|body| last_user_text(body).contains(DECISION)),
        "the session went on with the answer"
    );
    assert_eq!(
        question_cli(&home, &graphql, &["list"])?
            .as_array()
            .map(Vec::len),
        Some(0)
    );
    assert_eq!(
        question_cli(&home, &graphql, &["list", "--all"])?
            .as_array()
            .map(Vec::len),
        Some(1)
    );

    let again = run_cli_failure_stderr(
        &home,
        &[
            "automation",
            "question",
            "answer",
            &doc_id,
            "--option",
            "large",
            "--graphql",
            &graphql,
        ],
    )?;
    assert!(
        again.contains("the question is already answered or withdrawn"),
        "{again}"
    );
    let unseen = run_cli_failure_stderr(
        &home,
        &[
            "automation",
            "question",
            "answer",
            "bae-00000000-0000-0000-0000-000000000000",
            "--option",
            "small",
            "--graphql",
            &graphql,
        ],
    )?;
    assert!(unseen.contains("Question not found"), "{unseen}");
    Ok(())
}
