use gents_store::config_client::NodePermission;
use gents_store::identity::GrantSet;
use gents_store::local::document_acp::DocumentAcp;
use serde_json::json;

use crate::test_support::vera_test_home::{client_key, Household, PROVIDERS};

async fn check_schema_patch_projection(provider: DocumentAcp) -> anyhow::Result<()> {
    let household = Household::open(provider).await?;
    let (engineer, engineer_doc) = household.engineer().await?;
    let household_admin_key = client_key(household.directory.path(), "household-admin.key").await?;
    let household_admin_did = identity::Did::new(household_admin_key.did())?;
    let delegate_key = client_key(household.directory.path(), "delegate.key").await?;
    let delegate_did = identity::Did::new(delegate_key.did())?;

    let node_did = household.node_did.to_string();
    let user = household.as_user()?;
    GrantSet::HouseholdOwner
        .grant(&user, &household_admin_did)
        .await?;
    user.add_actor_relationship(
        "Node",
        &household.node_doc,
        "administrator",
        &household_admin_did,
    )
    .await?;
    GrantSet::ParticipantUser
        .grant(&user, &delegate_did)
        .await?;
    GrantSet::PolicyDelegate.grant(&user, &delegate_did).await?;
    user.write_with_variables(
        "test.schema_projection.create_tools",
        "mutation($input: ToolsMutationInputArg!) { create_Tools(input: $input) { _docID } }",
        &json!({
            "input": {
                "node_did": node_did,
                "tools_id": "schema-tools",
                "built_ins": { "enable_schema_tool": true },
            }
        }),
    )
    .await?;
    user.write_with_variables(
        "test.schema_projection.create_context",
        "mutation($input: AgentContextMutationInputArg!) { create_AgentContext(input: $input) { _docID } }",
        &json!({
            "input": {
                "node_did": node_did,
                "context_id": "schema-ctx",
                "tools_id": "schema-tools",
            }
        }),
    )
    .await?;
    user.write_with_variables(
        "test.schema_projection.bind_engineer",
        "mutation($docID: [ID!], $input: AgentMutationInputArg!) { update_Agent(docIDs: $docID, input: $input) { _docID } }",
        &json!({
            "docID": [engineer_doc],
            "input": { "context_id": "schema-ctx" }
        }),
    )
    .await?;
    household
        .settled(&household.user_did, "household admin and tools setup")
        .await?;

    let admin_agent = household.derive_agent()?;
    let household_admin_access = household.as_client(&household_admin_key)?;
    household_admin_access
        .write_with_variables(
            "test.schema_projection.create_admin_agent",
            "mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) { _docID } }",
            &json!({
                "input": {
                    "node_did": node_did,
                    "agent_did": admin_agent.agent_did,
                    "creation_nonce": admin_agent.creation_nonce,
                    "display_name": "Admin Agent",
                    "enabled": true,
                    "context_id": "schema-ctx",
                }
            }),
        )
        .await?;
    household
        .settled(&household_admin_did, "admin-created agent")
        .await?;

    let delegate_agent = household.derive_agent()?;
    let delegate_access = household.as_client(&delegate_key)?;
    delegate_access
        .write_with_variables(
            "test.schema_projection.create_delegate_agent",
            "mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) { _docID } }",
            &json!({
                "input": {
                    "node_did": node_did,
                    "agent_did": delegate_agent.agent_did,
                    "creation_nonce": delegate_agent.creation_nonce,
                    "display_name": "Delegate Agent",
                    "enabled": true,
                    "context_id": "schema-ctx",
                }
            }),
        )
        .await?;
    household
        .settled(&delegate_did, "delegate-created agent")
        .await?;
    household
        .node
        .database()
        .reconcile_document_projector()
        .await?;

    let engineer_did = identity::Did::new(&engineer.agent_did)?;
    let admin_agent_did = identity::Did::new(&admin_agent.agent_did)?;
    let delegate_agent_did = identity::Did::new(&delegate_agent.agent_did)?;
    let nac = household.node.nac_manager();
    assert!(
        nac.check_permission(&engineer_did, NodePermission::CollectionPatch)
            .await?,
        "{provider}: owner-created node Agent with enable_schema_tool must hold patch-collection after actorless reconcile"
    );
    assert!(
        nac.check_permission(&admin_agent_did, NodePermission::CollectionPatch)
            .await?,
        "{provider}: HouseholdOwner-created node Agent with enable_schema_tool must hold patch-collection after actorless reconcile"
    );
    assert!(
        !nac.check_permission(&delegate_agent_did, NodePermission::CollectionPatch)
            .await?,
        "{provider}: PolicyDelegate-only non-admin Agent must not hold patch-collection"
    );

    let tenant_agent = household.derive_agent()?;
    user.write_with_variables(
        "test.schema_projection.create_tenant_tools",
        "mutation($input: ToolsMutationInputArg!) { create_Tools(input: $input) { _docID } }",
        &json!({
            "input": {
                "node_did": node_did,
                "tenant_id": "tenant-1",
                "tools_id": "tenant-schema-tools",
                "built_ins": { "enable_schema_tool": true },
            }
        }),
    )
    .await?;
    user.write_with_variables(
        "test.schema_projection.create_tenant_context",
        "mutation($input: AgentContextMutationInputArg!) { create_AgentContext(input: $input) { _docID } }",
        &json!({
            "input": {
                "node_did": node_did,
                "tenant_id": "tenant-1",
                "context_id": "tenant-schema-ctx",
                "tools_id": "tenant-schema-tools",
            }
        }),
    )
    .await?;
    user.write_with_variables(
        "test.schema_projection.create_tenant_agent",
        "mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) { _docID } }",
        &json!({
            "input": {
                "node_did": node_did,
                "tenant_id": "tenant-1",
                "agent_did": tenant_agent.agent_did,
                "creation_nonce": tenant_agent.creation_nonce,
                "display_name": "Tenant Agent",
                "enabled": true,
                "context_id": "tenant-schema-ctx",
            }
        }),
    )
    .await?;
    household
        .settled(&household.user_did, "tenant agent setup")
        .await?;
    household
        .node
        .database()
        .reconcile_document_projector()
        .await?;

    let tenant_agent_did = identity::Did::new(&tenant_agent.agent_did)?;
    assert!(
        nac.check_permission(&engineer_did, NodePermission::CollectionPatch)
            .await?,
        "{provider}: owner-created node Agent must keep patch-collection alongside a tenant Agent"
    );
    assert!(
        nac.check_permission(&admin_agent_did, NodePermission::CollectionPatch)
            .await?,
        "{provider}: HouseholdOwner-created node Agent must keep patch-collection alongside a tenant Agent"
    );
    assert!(
        !nac.check_permission(&delegate_agent_did, NodePermission::CollectionPatch)
            .await?,
        "{provider}: PolicyDelegate-only non-admin Agent must stay without patch-collection"
    );
    assert!(
        !nac.check_permission(&tenant_agent_did, NodePermission::CollectionPatch)
            .await?,
        "{provider}: tenant-scoped Agent must never hold patch-collection"
    );
    household.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn schema_tool_projects_collection_patch_on_local_and_vera_homes() -> anyhow::Result<()> {
    for provider in PROVIDERS {
        check_schema_patch_projection(provider).await?;
    }
    Ok(())
}
