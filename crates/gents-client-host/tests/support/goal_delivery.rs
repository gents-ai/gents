use super::*;
use gents_protocol::goal_control::{SessionGoalControl, SessionGoalControlReceipt};

pub(super) fn receipt_for(
    data: &Value,
    control: &Value,
    command: &SessionGoalControl,
) -> Result<SessionGoalControlReceipt> {
    let command_doc_id = control["_docID"]
        .as_str()
        .context("Goal command document")?;
    let receipts = data["data"]["AgentSessionGoalReceipt"]
        .as_array()
        .context("Goal receipts")?;
    let matching = receipts
        .iter()
        .filter(|row| row["command_doc_id"] == command_doc_id)
        .collect::<Vec<_>>();
    ensure!(
        matching.len() == 1,
        "Goal command must have exactly one receipt"
    );
    ensure!(
        matching[0]["command_id"] == command.command_id,
        "Goal receipt command identity differs"
    );
    let receipt: SessionGoalControlReceipt = serde_json::from_str(
        matching[0]["receipt_json"]
            .as_str()
            .context("signed Goal receipt")?,
    )?;
    receipt.validate_for(command)?;
    Ok(receipt)
}

pub(super) const IMAGE_DATA: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=";

pub(super) const CAPTURED_CONTENT: &str = "saved before the lost Goal reply\n";

pub(super) async fn exercise(
    mut client: Attachment,
    id: &mut u32,
    node: &str,
    client_did: &str,
    agent: &str,
    identity: &dyn NodeIdentity,
    recovery: &mut EditRecoveryHost<'_>,
) -> Result<(Attachment, Value)> {
    let command = uuid::Uuid::new_v4().to_string();
    let session = uuid::Uuid::new_v4().to_string();
    let request = json!({
        "clientDid":client_did,"commandId":command,"nodeDid":node,"sessionId":session,
        "sessionDocId":null,"expected":null,"agentDid":agent,"cwd":null,
        "action":{"kind":"create","objective":"Return the fixture response.","tokenBudget":"1000"},
        "attachments":[{"name":"goal.png","mediaType":"image/png","data":IMAGE_DATA}],
        "capturedContext":[{"kind":"file","source":"editor","capturedAt":chrono::Utc::now().to_rfc3339(),
            "uri":"file:///fixture/retained.rs","workspaceUri":"file:///fixture","terminalName":null,
            "version":7,"unsaved":true,"range":null,"content":CAPTURED_CONTENT}],
    });
    discard_successful_reply(
        &mut client,
        *id,
        "desktop_goal_control",
        json!({"request":request}),
    )
    .await?;
    *id += 1;
    let query = format!(
        r#"{{
        AgentSessionGoalControl(filter:{{command_id:{{_eq:"{}"}}}}){{_docID intent_json}}
        AgentSessionGoalReceipt(filter:{{command_id:{{_eq:"{}"}}}}){{command_doc_id command_id receipt_json}}
        AgentRequest(filter:{{node_did:{{_eq:"{}"}},session_id:{{_eq:"{}"}},purpose:{{_eq:"normal"}}}})
            {{_docID request_id session_id content input admission_signature created_at valid_until}}
    }}"#,
        gents_store::graphql::escape_graphql_string(&command),
        gents_store::graphql::escape_graphql_string(&command),
        gents_store::graphql::escape_graphql_string(node),
        gents_store::graphql::escape_graphql_string(&session)
    );
    let admitted = recovery.access.execute(&query).await?;
    let controls = admitted["data"]["AgentSessionGoalControl"]
        .as_array()
        .context("Goal commands")?;
    ensure!(controls.len() == 1, "the opening command was not unique");
    let signed: SessionGoalControl = serde_json::from_str(
        controls[0]["intent_json"]
            .as_str()
            .context("signed command")?,
    )?;
    let receipt = receipt_for(&admitted, &controls[0], &signed)?;
    ensure!(
        signed.agent_did == agent,
        "Goal command selected another agent"
    );
    ensure!(
        identity
            .verify(
                &signed.requester_did,
                &signed.signing_payload()?,
                &signed.signature
            )
            .await?
    );
    ensure!(
        identity
            .verify(
                &signed.agent_did,
                &receipt.signing_payload()?,
                &receipt.signature
            )
            .await?
    );
    let first = signed
        .initial_request
        .as_ref()
        .context("retained first request")?;
    let image = gents_protocol::request_input::RequestAttachment {
        name: "goal.png".into(),
        media_type: "image/png".into(),
        data: IMAGE_DATA.into(),
    };
    ensure!(first.input.attachments == [image.freeze()?.reference().clone()]);
    ensure!(first.input.captured_context[0].unsaved);
    ensure!(first.input.captured_context[0].content == CAPTURED_CONTENT);
    let requests = admitted["data"]["AgentRequest"]
        .as_array()
        .context("admitted requests")?;
    ensure!(requests.len() == 1 && requests[0]["request_id"] == first.request_id);
    client.close().await;
    recovery.restart().await?;
    client = Attachment::start_with_binary(recovery.paths, recovery.binary).await;
    wait_chat_deployment(&mut client, id, node, recovery.access).await?;
    let lookup = json!({"query":{"clientDid":client_did,"nodeDid":node,"commandId":command}});
    let recovered = client
        .call(*id, "desktop_goal_submission_recover", lookup.clone())
        .await;
    *id += 1;
    ensure!(
        recovered["kind"] == "prepared" && recovered["acknowledged"] == false,
        "{recovered}"
    );
    let result = recovered["outcome"]["result"].clone();
    ensure!(
        recovered["outcome"]["kind"] == "applied"
            && result["sessionId"] == session
            && result["requestId"] == first.request_id,
        "{recovered}"
    );
    ensure!(
        recovery.access.execute(&query).await? == admitted,
        "checking delivery changed admitted work"
    );
    let resumed = client
        .call(
            *id,
            "desktop_goal_submission_resume",
            json!({"request":request,"receipt":recovered["receipt"]}),
        )
        .await;
    *id += 1;
    ensure!(
        resumed == result,
        "resuming changed the confirmed opening result"
    );
    ensure!(
        recovery.access.execute(&query).await? == admitted,
        "resuming changed signed work"
    );
    discard_successful_reply(
        &mut client,
        *id,
        "desktop_goal_submission_acknowledge",
        json!({"receipt":recovered["receipt"]}),
    )
    .await?;
    *id += 1;
    client.close().await;
    recovery.restart().await?;
    client = Attachment::start_with_binary(recovery.paths, recovery.binary).await;
    wait_chat_deployment(&mut client, id, node, recovery.access).await?;
    let acknowledged = client
        .call(*id, "desktop_goal_submission_recover", lookup)
        .await;
    *id += 1;
    ensure!(
        acknowledged["acknowledged"] == true && acknowledged["outcome"] == recovered["outcome"],
        "lost acknowledgement changed the outcome: {acknowledged}"
    );
    let replayed = client
        .call(
            *id,
            "desktop_goal_submission_resume",
            json!({"request":request,"receipt":acknowledged["receipt"]}),
        )
        .await;
    *id += 1;
    ensure!(
        replayed == result,
        "retired publication bytes caused another opening"
    );
    ensure!(
        recovery.access.execute(&query).await? == admitted,
        "acknowledgement or replay changed admitted work"
    );
    Ok((client, result))
}
