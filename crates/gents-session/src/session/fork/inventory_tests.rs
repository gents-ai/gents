use gents_store::identity::{GrantSet, KeyIdentity, NodeIdentity as _};

use super::*;
use crate::session::NewAgentSession;
use crate::test_support::AgentHome;

async fn file(access: &ConfigAccess, row: Value, readers: &[&str]) {
    access
        .transact_write("test.inventory.file", |txn| {
            let input = json!({ "input": row });
            Box::pin(async move {
                let response = txn
                    .execute_client_signed_create(
                        "mutation($input: ToolFileInventoryMutationInputArg!) { create_ToolFileInventory(input: $input) { _docID } }",
                        &input,
                        gents_protocol::schemas::TOOL_FILE_INVENTORY,
                    )
                    .await?;
                let doc = gents_store::graphql::created_doc_id(&response, "ToolFileInventory")?;
                for reader in readers {
                    txn.add_actor_relationship("ToolFileInventory", &doc, "reader", &reader.parse()?)
                        .await?;
                }
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
}

/// A tool call of the session `source`, recorded by its Agent. Returns its document.
async fn call(home: &AgentHome, id: &str) -> String {
    let (node_did, agent, user) = (home.node_did(), home.agent_did(), home.user.did());
    home.agent_access
        .transact_write("test.inventory.call", |txn| {
            Box::pin(async move {
                let input = gents_store::test_support::filed_input_in_txn(
                    txn,
                    "AgentToolCall",
                    json!({
                        "tool_call_key": format!("source:{id}"), "tool_call_id": id,
                        "tool_name": "edit", "node_did": node_did, "session_id": "source",
                        "requester_did": user, "agent_did": agent,
                        "message_sequence": 1, "lifecycle_state": "completed",
                    }),
                )
                .await;
                let response = txn
                    .execute_with_variables(
                        "mutation($input: AgentToolCallMutationInputArg!) { create_AgentToolCall(input: $input) { _docID } }",
                        &json!({ "input": input }),
                    )
                    .await?;
                Ok::<_, anyhow::Error>(gents_store::graphql::created_doc_id(
                    &response,
                    "AgentToolCall",
                )?)
            })
        })
        .await
        .unwrap()
}

/// A fork, over the wire or in the runtime, copies the projections of its
/// source's own tools its Agent created and those of inherited tools its owner
/// created, and leaves out every other that names the source.
#[nuclei::test]
async fn a_fork_copies_the_projections_its_source_holds() {
    let home = AgentHome::start("fork-inventory").await;
    let (node_did, agent, user) = (home.node_did(), home.agent_did(), home.user.did());
    let client = home.store.client_access(&home.user);
    let keys = tempfile::tempdir().unwrap();
    let other = KeyIdentity::load_or_create(keys.path().join("other.key"), None).unwrap();
    let runtime = ConfigAccess::local_as(home.node.clone(), node_did.parse().unwrap());
    GrantSet::OperatorUser
        .grant(&runtime, &other.did().parse().unwrap())
        .await
        .unwrap();
    let other = home.store.client_access(&other);

    client
        .transact_write("test.inventory.source", |txn| {
            Box::pin(async move {
                ensure_session_in_txn(
                    txn,
                    NewAgentSession {
                        session_id: "source",
                        node_did,
                        agent_did: agent,
                        requester_did: Some(user),
                        title: None,
                        provenance: None,
                        created_at: "2026-01-01T00:00:00Z",
                    },
                )
                .await?;
                crate::test_support::grant_session_worker_in_txn(
                    txn,
                    node_did,
                    "source",
                    &agent.parse()?,
                )
                .await
            })
        })
        .await
        .unwrap();
    let row = |tool: &str, request: &str| {
        json!({
            "tool_call_doc_id": tool, "request_doc_id": request, "node_did": node_did,
            "session_id": "source", "requester_did": user, "verified_unchanged": true,
        })
    };
    let captured = call(&home, "captured").await;
    let claimed = call(&home, "claimed").await;
    file(&home.agent_access, row(&captured, "agent"), &[user]).await;
    file(&client, row(&captured, "owner"), &[agent]).await;
    file(&client, row(&claimed, "owner"), &[agent]).await;
    file(&client, row("copied", "owner"), &[agent]).await;
    for tool in [&captured, "copied", "uncaptured"] {
        file(&other, row(tool, "other"), &[user, agent]).await;
    }

    let tools = [&captured, &claimed, "copied", "uncaptured"]
        .into_iter()
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    let params = ForkParams {
        source_session_id: "source",
        boundary: ForkBoundary::UserTurn(1),
        caller_node_did: node_did,
        caller_requester_did: Some(user),
        target_agent_did: None,
    };
    for (access, child) in [(&client, "client-fork"), (&home.agent_access, "agent-fork")] {
        access
            .transact_write("test.inventory.copy", |txn| {
                let (params, tools) = (&params, &tools);
                Box::pin(async move {
                    let session = load_agent_session_owner_in_txn(txn, node_did, "source")
                        .await?
                        .context("source session")?;
                    let source = ForkInventorySource {
                        params,
                        session_doc_id: &session.doc_id,
                        agent_did: agent,
                        tools,
                    };
                    copy_fork_inventory(txn, source, child, agent).await
                })
            })
            .await
            .unwrap();
        let copies = access
            .execute(&format!(
                "{{ ToolFileInventory(filter: {{ session_id: {{ _eq: \"{child}\" }} }}, order: {{ request_doc_id: ASC }}) {{ tool_call_doc_id request_doc_id }} }}"
            ))
            .await
            .unwrap();
        assert_eq!(
            copies["data"]["ToolFileInventory"],
            json!([
                { "tool_call_doc_id": captured, "request_doc_id": "agent" },
                { "tool_call_doc_id": "copied", "request_doc_id": "owner" },
            ]),
            "{child}"
        );
    }
    home.node.shutdown().await.expect("node shutdown");
}
