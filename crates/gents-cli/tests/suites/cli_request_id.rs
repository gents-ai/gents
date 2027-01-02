use crate::support::*;

use anyhow::{Context, Result};
use gents_inference::test_support::scripted_backend::StreamResponse;

#[nuclei::test(threads = 2)]
async fn a_request_id_of_the_caller_is_sent_once() -> Result<()> {
    let runtime = CliServedMockHome::builder("cli-request-id")
        .scripted(|builder| builder.respond(|_| Some(StreamResponse::text("done"))))
        .boot()
        .await?;
    let home = runtime.home_dir().to_path_buf();
    let graphql = runtime.graphql().to_owned();
    let node_did = runtime.node_did().to_owned();
    let submit = |session_id: &str| {
        run_cli_json(
            &home,
            &[
                "utils",
                "debug",
                "request",
                "submit",
                "--graphql",
                graphql.as_str(),
                "--node-did",
                node_did.as_str(),
                "--session-id",
                session_id,
                "--request-id",
                "wake-1",
                "--content",
                "hello",
                "--timeout-secs",
                "60",
                "--poll-secs",
                "1",
            ],
        )
    };

    let first = submit("session-once")?;
    assert_eq!(first["request_id"], "wake-1", "{first}");
    assert_eq!(first["already_sent"], false, "{first}");

    let second = submit("session-once")?;
    assert_eq!(second["request_id"], "wake-1", "{second}");
    assert_eq!(second["already_sent"], true, "{second}");

    let error = submit("session-other").expect_err("the same request ID in another chat");
    let error = format!("{error:#}");
    assert!(error.contains("another chat"), "{error}");

    let stored = graphql_query(
        &graphql,
        r#"{ AgentRequest(filter: { request_id: { _eq: "wake-1" } }) { request_id } }"#,
    )
    .await?;
    let requests = stored["data"]["AgentRequest"]
        .as_array()
        .context("AgentRequest rows")?;
    assert_eq!(requests.len(), 1, "{stored}");
    assert_eq!(requests[0]["request_id"], "wake-1", "{stored}");
    Ok(())
}
