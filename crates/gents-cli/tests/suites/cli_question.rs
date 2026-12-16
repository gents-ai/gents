use crate::support::*;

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

/// A turn that asks, run to its end.
fn ask(home: &std::path::Path, graphql: &str, node_did: &str) -> Result<()> {
    run_cli_json(
        home,
        &[
            "utils",
            "debug",
            "request",
            "submit",
            "--graphql",
            graphql,
            "--node-did",
            node_did,
            "--content",
            "Ask me which size to use.",
            "--timeout-secs",
            "60",
            "--poll-secs",
            "1",
        ],
    )?;
    Ok(())
}

#[nuclei::test(threads = 2)]
async fn a_question_asked_in_a_session_is_listed_and_answered_from_the_cli() -> Result<()> {
    let runtime = CliServedMockHome::builder("cli-question")
        .scripted(|builder| builder.respond(asking_model))
        .boot()
        .await?;
    let home = runtime.home_dir().to_path_buf();
    let graphql = runtime.graphql().to_owned();
    ask(&home, &graphql, runtime.node_did())?;

    let open = question_cli(&home, &graphql, &["list"])?;
    let rows = open.as_array().context("question list array")?;
    assert_eq!(rows.len(), 1, "{open}");
    assert_eq!(rows[0]["title"], "Probe");
    assert_eq!(rows[0]["status"], "open");
    assert_eq!(rows[0]["question"]["prompt"], "Which size?");
    assert_eq!(rows[0]["answer"], Value::Null);
    let doc_id = rows[0]["_docID"]
        .as_str()
        .context("question doc id")?
        .to_owned();
    let shown = question_cli(&home, &graphql, &["show", &doc_id])?;
    assert_eq!(shown["_docID"], doc_id.as_str());

    let answered = question_cli(
        &home,
        &graphql,
        &[
            "answer",
            &doc_id,
            "--option",
            "small",
            "--timeout-secs",
            "60",
        ],
    )?;
    assert_eq!(answered["outcome"], "answered", "{answered}");
    assert_eq!(answered["question"]["_docID"], doc_id.as_str());
    assert_eq!(answered["question"]["status"], "answered");
    assert_eq!(answered["request"]["session_id"], rows[0]["session_id"]);
    assert_eq!(
        answered["question"]["answer"]["reply_request_doc_id"],
        answered["request"]["request_doc_id"]
    );

    let shown = question_cli(&home, &graphql, &["show", &doc_id])?;
    assert_eq!(shown["status"], "answered", "{shown}");
    assert_eq!(
        shown["answer"]["reply_request_doc_id"],
        answered["request"]["request_doc_id"]
    );
    assert_eq!(
        shown["answer"]["response"],
        serde_json::json!({"option_ids": ["small"]})
    );
    // The answer is reported once the claim accepts it; the Agent's turn on it
    // follows, seen as the model request that carries the decision.
    runtime
        .mock()
        .wait_for_completion_bodies("the session went on with the answer", |bodies| {
            bodies
                .iter()
                .any(|body| last_user_text(body).contains(DECISION))
                .then_some(())
        })
        .await;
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

/// The claim decides an answer before the Agent's next turn: `answer` reports it while that
/// turn is still running, held here until the end.
#[nuclei::test(threads = 2)]
async fn an_answer_is_reported_once_claimed_while_the_next_turn_runs() -> Result<()> {
    const HELD: &str = "the turn after the answer";
    let runtime = CliServedMockHome::builder("cli-question-held")
        .scripted(|builder| {
            builder.respond(|request| {
                Some(if last_user_text(request).contains(DECISION) {
                    StreamResponse::text("answer received").after(HELD)
                } else if request_has_tool_result_message(request) {
                    StreamResponse::text("asked")
                } else {
                    StreamResponse::tool_call("call-ask", "ask", ASK)
                })
            })
        })
        .boot()
        .await?;
    let home = runtime.home_dir().to_path_buf();
    let graphql = runtime.graphql().to_owned();
    ask(&home, &graphql, runtime.node_did())?;
    let open = question_cli(&home, &graphql, &["list"])?;
    let doc_id = open[0]["_docID"]
        .as_str()
        .context("question doc id")?
        .to_owned();

    let answered = question_cli(
        &home,
        &graphql,
        &[
            "answer",
            &doc_id,
            "--option",
            "small",
            "--timeout-secs",
            "10",
        ],
    );
    runtime.mock().release(HELD);
    let answered = answered?;
    assert_eq!(answered["outcome"], "answered", "{answered}");
    assert_eq!(answered["question"]["status"], "answered");
    Ok(())
}
