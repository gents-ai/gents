use super::plan::{
    document_identity, ensure_expectations_hold, validate_default_selection_replacement,
    DesiredStateApplyCounts, DesiredStateApplyPlan,
};
use super::read::read_identity_records;
use super::schema_fields::{
    prefetch_declared_fields, validate_event_source_live_fields,
    validate_output_obligation_count_fields, IntrospectedFields,
};
use super::semantics::DesiredStateSemantics;
use super::validate::{
    changed_configuration_keys, validate_advertised_profiles, validate_outcome_source_fields,
    validate_trigger_document_fields,
};
use super::{
    agent_target_access, declared_readers, read, selection, self_config_inference, task_selection,
    workspace_selection,
};
use anyhow::{Context, Result};
use gents_protocol::graphql::extract_mutation_doc_id;
use gents_store::collection::Collection;
use gents_store::config_client::{
    configuration_replacement_patch, publish_node_managers_in_txn, ConfigApplyTxn,
    ConfigClientError, ConfigRelationshipGrant,
};
use gents_store::graphql::escape_graphql_string;
use std::collections::BTreeSet;

#[cfg(test)]
pub(super) fn confirm_removal(
    response: &serde_json::Value,
    collection: &str,
    doc_id: &str,
) -> Result<()> {
    let field = format!("delete_{collection}");
    let rows = response
        .get("data")
        .and_then(|data| data.get(field.as_str()))
        .and_then(serde_json::Value::as_array);
    if !matches!(rows.map(Vec::as_slice), Some([row]) if row.get("_docID").and_then(serde_json::Value::as_str) == Some(doc_id))
    {
        return Err(ConfigClientError::DesiredStateRemovalUnconfirmed.into());
    }
    Ok(())
}

/// Explicitly grant an Agent authority to configure its selected documents.
/// The transaction's authenticated actor must be allowed to manage each grant.
pub async fn grant_selected_self_configuration(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    agent_did: &str,
) -> Result<()> {
    let target = identity::Did::new(agent_did)?;
    let (agent_doc, agent) = read::read_record(txn, Collection::Agent, node_did, agent_did)
        .await?
        .context("selected Agent is unavailable")?;
    let agent_tenant = agent
        .get("tenant_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(gents_store::identity::DEFAULT_TENANT_ID);
    txn.add_actor_relationship("Agent", &agent_doc, "config_writer", &target)
        .await?;
    if let Some(context_id) = agent["context_id"].as_str() {
        let context = self_config_inference::grant(
            txn,
            node_did,
            agent_tenant,
            &agent_doc,
            Collection::AgentContext,
            context_id,
        )
        .await?;
        if let Some(tools_id) = context["tools_id"].as_str() {
            self_config_inference::grant(
                txn,
                node_did,
                agent_tenant,
                &agent_doc,
                Collection::Tools,
                tools_id,
            )
            .await?;
        }
    }
    self_config_inference::grant_selected_inference(
        txn,
        node_did,
        agent_tenant,
        &agent_doc,
        &agent,
    )
    .await?;
    Ok(())
}

/// Tier-1 `AdminEngineer` (`sudo`) provisioning: grants selected self-config,
/// `nodes#administrator`, and default-tenant `tenants#administrator` if present.
pub async fn provision_admin_engineer(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    agent_did: &str,
) -> Result<()> {
    grant_selected_self_configuration(txn, node_did, agent_did).await?;
    grant_node_administration(txn, node_did, agent_did).await?;
    if let Some(default_tenant_doc) =
        find_node_tenant_doc_id_in_txn(txn, node_did, "default").await?
    {
        let target = identity::Did::new(agent_did)?;
        txn.add_actor_relationship("Tenant", &default_tenant_doc, "administrator", &target)
            .await?;
    }
    Ok(())
}

/// Provisions a Node's default AdminEngineer with both its DAC authority
/// (`provision_admin_engineer`) and its NAC policy delegation
/// (`GrantSet::for_recipient(Recipient::DefaultAgent)`).
pub async fn provision_default_admin_engineer(
    dac_access: &gents_store::config_client::ConfigAccess,
    nac_access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    agent_did: &str,
) -> Result<()> {
    let _enrollment_gate =
        gents_store::identity::lock_client_access_gate_for_access(dac_access).await;
    dac_access
        .transact_signed_conflict_rebuild("documents.provision_default_engineer", |txn| {
            Box::pin(async move { provision_admin_engineer(txn, node_did, agent_did).await })
        })
        .await?;
    let target = identity::Did::new(agent_did)?;
    gents_store::identity::GrantSet::for_recipient(gents_store::identity::Recipient::DefaultAgent)
        .grant_direct(nac_access, &target)
        .await?;
    Ok(())
}

/// Pure-DB `TenantEngineer` provisioning (`Identity.TenantEnrollment` &
/// `SelfConfig.TenantToolsCeiling`): grants selected self-configuration AND
/// `tenants#administrator` ONLY on `tenant_id` — ZERO `nodes#*`, ZERO
/// `bypass-dac`.
pub async fn provision_tenant_engineer(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    tenant_id: &str,
    agent_did: &str,
) -> Result<()> {
    anyhow::ensure!(
        !tenant_id.trim().is_empty(),
        "provision_tenant_engineer requires a non-empty tenant_id"
    );
    let tenant_doc = find_node_tenant_doc_id_in_txn(txn, node_did, tenant_id)
        .await?
        .with_context(|| {
            format!("Tenant {tenant_id:?} on node {node_did:?} is unavailable to provision_tenant_engineer")
        })?;
    grant_selected_self_configuration(txn, node_did, agent_did).await?;
    let target = identity::Did::new(agent_did)?;
    txn.add_actor_relationship("Tenant", &tenant_doc, "administrator", &target)
        .await?;
    Ok(())
}

async fn find_filed_tenant_doc_id_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_doc: &str,
    node_did: &str,
    tenant_id: &str,
) -> Result<Option<String>> {
    let query = format!(
        r#"{{ Tenant(filter: {{ _nodeID: {{ _eq: "{}" }}, node_did: {{ _eq: "{}" }}, tenant_id: {{ _eq: "{}" }} }}, limit: 2) {{ _docID }} }}"#,
        escape_graphql_string(node_doc),
        escape_graphql_string(node_did),
        escape_graphql_string(tenant_id),
    );
    let response = txn.execute(&query).await?;
    let rows = gents_protocol::graphql::graphql_rows_from_response(&response, "Tenant");
    Ok(match rows.as_slice() {
        [row] => row
            .get("_docID")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned),
        _ => None,
    })
}

async fn find_node_tenant_doc_id_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    tenant_id: &str,
) -> Result<Option<String>> {
    let node_doc = node_doc_id(txn, node_did).await?;
    find_filed_tenant_doc_id_in_txn(txn, &node_doc, node_did, tenant_id).await
}

async fn find_tenant_doc_id_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    tenant_id: &str,
    binding: Option<&ConfigurationNodeBinding>,
) -> Result<Option<String>> {
    let node_doc = if let Some(binding) = binding {
        Some(configuration_node_doc(txn, node_did, Some(binding)).await?)
    } else if let Some(node_doc) = find_node_doc_id(txn, node_did).await? {
        Some(node_doc)
    } else {
        txn.registered_runtime_node_doc_id(node_did).await?
    };
    if let Some(node_doc) = node_doc {
        return find_filed_tenant_doc_id_in_txn(txn, &node_doc, node_did, tenant_id).await;
    }
    let query = format!(
        r#"{{ Tenant(filter: {{ node_did: {{ _eq: "{}" }}, tenant_id: {{ _eq: "{}" }} }}, limit: 2) {{ _docID }} }}"#,
        escape_graphql_string(node_did),
        escape_graphql_string(tenant_id),
    );
    let response = txn.execute(&query).await?;
    let rows = gents_protocol::graphql::graphql_rows_from_response(&response, "Tenant");
    anyhow::ensure!(
        rows.len() <= 1,
        "ambiguous Tenant {tenant_id:?} on node {node_did:?}"
    );
    Ok(rows
        .first()
        .and_then(|row| row.get("_docID"))
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned))
}

pub(crate) async fn resolve_parent_resource_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    tenant_id: Option<&str>,
    binding: Option<&ConfigurationNodeBinding>,
) -> Result<(&'static str, &'static str, String)> {
    if let Some(tid) = tenant_id.filter(|s| !s.is_empty()) {
        let tenant_doc = find_tenant_doc_id_in_txn(txn, node_did, tid, binding)
            .await?
            .with_context(|| format!("Tenant {tid:?} on node {node_did:?} is unavailable"))?;
        Ok(("tenant_parent", "tenants", tenant_doc))
    } else {
        let node_doc = configuration_node_doc(txn, node_did, binding).await?;
        Ok(("parent", "nodes", node_doc))
    }
}

/// Lean `SelfConfig.engineerInitRelations`: `nodes#administrator` carries the
/// agent catalog and, through `parent`, update of every Agent and configuration
/// document of the Node; it also carries Node delete, every Agent's sessions
/// and the management of Node relations, the accepted cost recorded on the
/// Lean definition. It is the one grant of the agent catalog
/// (`Identity.Household.agent_manager_admits_no_actor`). The transaction's
/// actor must manage `administrator` on the Node (its owner or an
/// `administrator`).
pub async fn grant_node_administration(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    agent_did: &str,
) -> Result<()> {
    let target = identity::Did::new(agent_did)?;
    let node_doc = node_doc_id(txn, node_did).await?;
    gents_store::identity::ensure_participant_agents_stay_unprivileged(
        txn,
        node_did,
        &node_doc,
        &[agent_did],
        &[],
    )
    .await?;
    txn.add_actor_relationship("Node", &node_doc, "administrator", &target)
        .await?;
    Ok(())
}

/// Withdraw the Node administration `grant_node_administration` gave
/// `agent_did`, and with it the agent catalog.
pub async fn revoke_node_administration(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    agent_did: &str,
) -> Result<()> {
    let target = identity::Did::new(agent_did)?;
    let node_doc = node_doc_id(txn, node_did).await?;
    txn.delete_actor_relationship("Node", &node_doc, "administrator", &target)
        .await?;
    Ok(())
}

async fn node_doc_id(txn: &ConfigApplyTxn<'_>, node_did: &str) -> Result<String> {
    find_node_doc_id(txn, node_did)
        .await?
        .with_context(|| format!("Node {node_did:?} is unavailable to the Node relation grant"))
}

/// What a Node's owner grants the Node's own key when it publishes the Node:
/// reading the Node's documents, attesting for it and filing its Tenants (Lean
/// `Identity.ConfigurationCreateGates.nodeKeyRelations`).
pub(crate) const NODE_KEY_RELATIONS: [&str; 3] = ["runtime_reader", "attestor", "tenant_creator"];

pub(crate) async fn find_node_doc_id(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
) -> Result<Option<String>> {
    let rendered = {
        use gents_protocol::document_query::{fields::node as fields, Filter, Query, Selection};
        Query::select(Selection::doc_id())
            .filter(Filter::eq(fields::NODE_DID, node_did))
            .limit(2)
            .render()
    };
    let response = txn.run(&rendered).await?;
    let rows = gents_protocol::graphql::graphql_rows_from_response(&response, "Node");
    Ok(match rows.as_slice() {
        [row] => row
            .get("_docID")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned),
        _ => None,
    })
}

/// The runtime obtains this physical Node binding through its own native read
/// grant. It is passed with the agent operation; it never changes the actor.
#[derive(Clone)]
pub struct ConfigurationNodeBinding {
    pub node_did: identity::Did,
    pub doc_id: String,
    pub enabled: bool,
    pub default_agent_did: Option<String>,
}

pub async fn configuration_node_doc(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    binding: Option<&ConfigurationNodeBinding>,
) -> Result<String> {
    if let Some(binding) = binding {
        anyhow::ensure!(
            binding.node_did.as_str() == node_did && !binding.doc_id.is_empty(),
            "Node binding does not match configuration"
        );
        let observed = txn
            .document_owners_as(
                &binding.node_did,
                "Node",
                std::slice::from_ref(&binding.doc_id),
            )
            .await?;
        anyhow::ensure!(
            matches!(observed.as_slice(), [row] if row.visible && row.doc_id == binding.doc_id),
            "bound Node is unavailable to the runtime"
        );
        Ok(binding.doc_id.clone())
    } else {
        read::read_record(txn, Collection::Node, node_did, node_did)
            .await?
            .map(|(doc, _)| doc)
            .context("creating configuration requires its user-owned Node")
    }
}

/// Documents commit in the caller's transaction. Managed Agent creates stage
/// their creator-managed relationships in that transaction; the client HTTP
/// publication route retains its separately observed post-commit grants.
/// Reference checks run after staged writes so cyclic configurations do not
/// depend on write order.
pub(crate) async fn apply_desired_state_plan_with_semantics(
    txn: &ConfigApplyTxn<'_>,
    plan: &DesiredStateApplyPlan,
    binding: Option<&ConfigurationNodeBinding>,
    semantics: &dyn DesiredStateSemantics,
    policy: &dyn crate::inference_backend::AdvertisedProfilePolicy,
) -> Result<DesiredStateApplyCounts> {
    // The apply re-reads every input in its transaction and has no effects
    // outside it; each attempt signs afresh.
    txn.authorize_planned_replay();
    ensure_expectations_hold(txn, plan).await?;
    let event_grants = semantics.capture_event_grants(txn, plan).await?;
    let workspace_selection = workspace_selection::capture(txn, plan).await?;
    let declared_readers = declared_readers::capture(txn, plan).await?;
    let agent_target_access = agent_target_access::capture(txn, plan).await?;
    let mut introspected = IntrospectedFields::new();
    prefetch_declared_fields(txn, plan, &mut introspected).await?;
    let document_identities = plan
        .documents()
        .iter()
        .map(|document| {
            let (owner, id) = document_identity(document.collection, &document.add)?;
            let tenant_id = super::plan::document_tenant_id(document.collection, &document.add);
            Ok((
                document.collection,
                owner.to_owned(),
                tenant_id.to_owned(),
                id.to_owned(),
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut existing_documents = read_identity_records(txn, &document_identities).await?;
    let mut counts = DesiredStateApplyCounts::default();
    let mut created_agents = Vec::new();
    let mut created_configuration = Vec::new();
    let mut created_selections = Vec::new();
    let mut selection_changes = Vec::new();
    let mut created_callback_bindings = Vec::new();
    for document in plan.documents() {
        let (owner, id) = document_identity(document.collection, &document.add)?;
        let tenant_id = super::plan::document_tenant_id(document.collection, &document.add);
        let existing = existing_documents.remove(&(
            document.collection,
            owner.to_owned(),
            tenant_id.to_owned(),
            id.to_owned(),
        ));
        let changed = existing
            .as_ref()
            .is_none_or(|(_, current)| current != &document.update);
        let created = existing.is_none();
        if document.collection == Collection::InferenceBackend {
            semantics
                .write_inference_backend(
                    txn,
                    &document.update,
                    existing.as_ref().map(|(_, value)| value),
                )
                .await?;
            counts.increment(document.collection);
            continue;
        }
        let previous = existing.as_ref().map(|(_, current)| current.clone());
        if created && matches!(document.collection, Collection::Node | Collection::Agent) {
            if txn.actor_did().is_none() {
                return Err(ConfigClientError::RelationshipActorRequired.into());
            }
            identity::Did::new(if document.collection == Collection::Node {
                owner
            } else {
                id
            })?;
        }
        let name = document.collection.graphql_type();
        let (mutation, input) = if let Some((doc_id, current)) = existing {
            if document.collection == Collection::DefaultAgentSelection {
                validate_default_selection_replacement(&current, &document.update)?;
            }
            let update = if txn.client_signed_configuration() {
                configuration_replacement_patch(document.collection, &current, &document.update)?
            } else {
                document.update.clone()
            };
            (
                format!(
                    r#"mutation($input: {name}MutationInputArg!) {{ update_{name}(docID: "{}", input: $input) {{ _docID }} }}"#,
                    escape_graphql_string(&doc_id)
                ),
                update,
            )
        } else {
            (
                format!(
                    "mutation($input: {name}MutationInputArg!) {{ create_{name}(input: $input) {{ _docID }} }}"
                ),
                {
                    let mut add = document.add.clone();
                    if document.collection == Collection::Agent {
                        let requested_admin = add
                            .get("provisioned_as_node_admin")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false);
                        let is_tenant_bound = !tenant_id.is_empty();
                        if requested_admin {
                            anyhow::ensure!(
                                !is_tenant_bound,
                                "tenant-scoped Agent cannot set provisioned_as_node_admin = true"
                            );
                            let can_update = txn.caller_holds_node_update(owner).await?;
                            anyhow::ensure!(
                                can_update,
                                "provisioned_as_node_admin requires ACP nodes#update standing"
                            );
                        }
                        if is_tenant_bound {
                            if let Some(object) = add.as_object_mut() {
                                object.insert(
                                    "provisioned_as_node_admin".to_owned(),
                                    serde_json::Value::Bool(false),
                                );
                            }
                        }
                    }
                    if super::projection::collection_supports_tenant_id(document.collection)
                        && tenant_id.is_empty()
                        && txn.actor_did().is_some()
                    {
                        let allow_node_tier_agent =
                            !matches!(document.collection, Collection::DefaultAgentSelection);
                        let allowed = txn
                            .caller_may_create_node_tier_config(owner, allow_node_tier_agent)
                            .await?;
                        anyhow::ensure!(
                            allowed,
                            "creating node-tier (empty tenant_id) {} requires ACP nodes#update standing",
                            document.collection.graphql_type()
                        );
                    }
                    if let Some(object) = add.as_object_mut() {
                        object.insert("updated_at".to_owned(), txn.pack_timestamp("document").await?.into());
                        if super::projection::collection_supports_tenant_id(document.collection)
                            && !object.contains_key("tenant_id")
                        {
                            object.insert(
                                "tenant_id".to_owned(),
                                serde_json::Value::String(
                                    gents_store::identity::DEFAULT_TENANT_ID.to_owned(),
                                ),
                            );
                        }
                    }
                    add
                },
            )
        };
        let desired = if created { &input } else { &document.update };
        match document.collection {
            Collection::DatastoreToolSurface => {
                validate_output_obligation_count_fields(txn, desired, &mut introspected).await?;
            }
            Collection::EventSource => {
                validate_event_source_live_fields(txn, desired, &mut introspected).await?;
            }
            _ => {}
        }
        if changed {
            let not_applied = || ConfigClientError::ConfigurationMutationNotApplied {
                collection: name,
                node_did: owner.to_owned(),
                id: id.to_owned(),
            };
            let response = txn
                .execute_desired_state_mutation(
                    &mutation,
                    &serde_json::json!({"input": input}),
                    document.collection,
                    created,
                )
                .await
                .map_err(|error| {
                    // An update the actor may not apply surfaces either as an
                    // empty result or as the adapter's missing-or-denied error.
                    if !created && error.is_missing_or_denied_write() {
                        not_applied()
                    } else {
                        error
                    }
                })
                .with_context(|| {
                    format!(
                        "{} {name} desired state",
                        if created { "creating" } else { "updating" }
                    )
                })?;
            if !created
                && response["data"][format!("update_{name}")]
                    .as_array()
                    .is_some_and(Vec::is_empty)
            {
                return Err(not_applied().into());
            }
            let doc_id = extract_mutation_doc_id(&response, name)?;
            if matches!(
                document.collection,
                Collection::Agent
                    | Collection::AgentContext
                    | Collection::Task
                    | Collection::Compaction
                    | Collection::InferenceProfile
                    | Collection::InferenceExecution
                    | Collection::Tools
            ) {
                selection_changes.push(selection::Change {
                    collection: document.collection,
                    node_did: owner.to_owned(),
                    doc_id: doc_id.clone(),
                    before: previous,
                    after: document.update.clone(),
                });
            }
            if created {
                match document.collection {
                    Collection::Node => {
                        for relation in NODE_KEY_RELATIONS {
                            if txn.has_pack_interpreter() {
                                txn.add_actor_relationship(
                                    name,
                                    &doc_id,
                                    relation,
                                    &identity::Did::new(owner)?,
                                )
                                .await?;
                            } else {
                                txn.queue_relationship_grant(ConfigRelationshipGrant::Actor {
                                    collection: name.to_owned(),
                                    doc_id: doc_id.clone(),
                                    relation: relation.to_owned(),
                                    target: owner.to_owned(),
                                })?;
                            }
                        }
                    }
                    Collection::Agent => {
                        let tenant_id = document
                            .update
                            .get("tenant_id")
                            .and_then(serde_json::Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        created_agents.push((owner.to_owned(), id.to_owned(), doc_id, tenant_id))
                    }
                    Collection::DefaultAgentSelection => {
                        let tenant_id = document
                            .update
                            .get("tenant_id")
                            .and_then(serde_json::Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        created_selections.push((owner.to_owned(), doc_id, tenant_id))
                    }
                    _ if matches!(
                        gents_protocol::schemas::identity_policy_resource(name),
                        Some("configuration" | "shared_inference_backends")
                    ) =>
                    {
                        let tenant_id = document
                            .update
                            .get("tenant_id")
                            .and_then(serde_json::Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        if document.collection == Collection::CallbackBinding {
                            let binding: crate::CallbackBinding =
                                super::projection::decode_desired_state_document(&document.update)?;
                            created_callback_bindings.push((
                                owner.to_owned(),
                                tenant_id.clone(),
                                doc_id.clone(),
                                binding,
                            ));
                        }
                        created_configuration.push((owner.to_owned(), name, doc_id, tenant_id));
                    }
                    _ => {}
                }
            }
        }
        counts.increment(document.collection);
    }
    for (node_did, collection, doc_id, tenant_id) in created_configuration {
        let (parent_rel, parent_res, parent_doc) =
            resolve_parent_resource_in_txn(txn, &node_did, tenant_id.as_deref(), binding).await?;
        txn.add_resource_relationship(collection, &doc_id, parent_rel, parent_res, &parent_doc)
            .await?;
        if parent_res == "tenants" {
            for rel in ["tenant_owner", "administrator"] {
                txn.add_entity_set_relationship(
                    collection,
                    &doc_id,
                    "selection_manager",
                    "tenants",
                    &parent_doc,
                    rel,
                )
                .await?;
            }
        } else {
            publish_node_managers_in_txn(
                txn,
                collection,
                &doc_id,
                "selection_manager",
                &parent_doc,
            )
            .await?;
        }
    }
    for (node_did, doc_id, tenant_id) in created_selections {
        let (parent_rel, parent_res, parent_doc) =
            resolve_parent_resource_in_txn(txn, &node_did, tenant_id.as_deref(), binding).await?;
        txn.add_resource_relationship(
            Collection::DefaultAgentSelection.graphql_type(),
            &doc_id,
            parent_rel,
            parent_res,
            &parent_doc,
        )
        .await?;
    }
    for (node_did, tenant_id, binding_doc, binding) in created_callback_bindings {
        let agent = identity::Did::new(&binding.agent_did)?;
        let (callback_doc, _) = read::read_record_scoped(
            txn,
            Collection::Callback,
            &node_did,
            tenant_id
                .as_deref()
                .unwrap_or(gents_store::identity::DEFAULT_TENANT_ID),
            &binding.callback_id,
        )
        .await?
        .context("selected Callback is unavailable")?;
        txn.add_actor_relationship("CallbackBinding", &binding_doc, "reader", &agent)
            .await?;
        txn.change_configuration_reader(
            gents_protocol::owner_staged::SelectedConfiguration::Callback,
            &callback_doc,
            &agent,
            true,
        )
        .await?;
    }
    let mut queued_agents = BTreeSet::new();
    for (node_did, agent_did, agent_doc, tenant_id) in created_agents {
        let (parent_rel, parent_res, parent_doc) =
            resolve_parent_resource_in_txn(txn, &node_did, tenant_id.as_deref(), binding).await?;
        if parent_res == "tenants" {
            // Only `tenants#tenant_owner` administers tenant agents (NOT
            // `tenants#administrator`, preserving private session/memory isolation!).
            txn.add_entity_set_relationship(
                "Agent",
                &agent_doc,
                "administrator",
                "tenants",
                &parent_doc,
                "tenant_owner",
            )
            .await?;
        } else {
            publish_node_managers_in_txn(txn, "Agent", &agent_doc, "administrator", &parent_doc)
                .await?;
        }
        if txn.managed_agent_signer().is_some() || txn.has_pack_interpreter() {
            txn.add_resource_relationship("Agent", &agent_doc, parent_rel, parent_res, &parent_doc)
                .await?;
            txn.add_actor_relationship(
                "Agent",
                &agent_doc,
                "executor",
                &identity::Did::new(&agent_did)?,
            )
            .await?;
            txn.add_actor_relationship(
                "Agent",
                &agent_doc,
                "host",
                &identity::Did::new(&node_did)?,
            )
            .await?;
        } else {
            queued_agents.insert(agent_doc.clone());
            txn.queue_relationship_grant(ConfigRelationshipGrant::Resource {
                collection: "Agent".to_owned(),
                doc_id: agent_doc.clone(),
                relation: parent_rel.to_owned(),
                target_resource: parent_res.to_owned(),
                target_doc_id: parent_doc,
            })?;
            txn.queue_relationship_grant(ConfigRelationshipGrant::Actor {
                collection: "Agent".to_owned(),
                doc_id: agent_doc.clone(),
                relation: "executor".to_owned(),
                target: agent_did.clone(),
            })?;
            txn.queue_relationship_grant(ConfigRelationshipGrant::Actor {
                collection: "Agent".to_owned(),
                doc_id: agent_doc,
                relation: "host".to_owned(),
                target: node_did.clone(),
            })?;
        }
        let bound = |collection: Collection| {
            gents_protocol::schemas::IDENTITY_POLICY_BINDINGS
                .iter()
                .any(|(name, resource)| {
                    *name == collection.graphql_type()
                        && matches!(*resource, "configuration" | "shared_inference_backends")
                })
        };
        let effective_tenant = tenant_id
            .as_deref()
            .unwrap_or(gents_store::identity::DEFAULT_TENANT_ID);
        let (_, agent) = read::read_record_scoped(
            txn,
            Collection::Agent,
            &node_did,
            effective_tenant,
            &agent_did,
        )
        .await?
        .context("only an administrator of the Node adds an Agent to it")?;
        if let Some(context_id) = agent["context_id"].as_str() {
            let (context_doc, context) = read::read_record_scoped(
                txn,
                Collection::AgentContext,
                &node_did,
                effective_tenant,
                context_id,
            )
            .await?
            .context("selected AgentContext is unavailable")?;
            if bound(Collection::AgentContext) && !selection::context_hierarchy_enabled(bound) {
                txn.add_actor_relationship(
                    Collection::AgentContext.graphql_type(),
                    &context_doc,
                    "reader",
                    &identity::Did::new(&agent_did)?,
                )
                .await?;
            }
            if let Some(tools_id) = context["tools_id"].as_str() {
                let (tools_doc, _) = read::read_record_scoped(
                    txn,
                    Collection::Tools,
                    &node_did,
                    effective_tenant,
                    tools_id,
                )
                .await?
                .context("selected Tools is unavailable")?;
                if bound(Collection::Tools) && !selection::context_hierarchy_enabled(bound) {
                    txn.add_actor_relationship(
                        Collection::Tools.graphql_type(),
                        &tools_doc,
                        "reader",
                        &identity::Did::new(&agent_did)?,
                    )
                    .await?;
                }
            }
        }
    }
    selection::apply_selection_changes(
        txn,
        &selection_changes,
        |collection| {
            gents_protocol::schemas::IDENTITY_POLICY_BINDINGS
                .iter()
                .any(|(name, resource)| {
                    *name == collection.graphql_type()
                        && matches!(*resource, "configuration" | "shared_inference_backends")
                })
        },
        plan.repairs_dangling_selections(),
    )
    .await?;
    if gents_protocol::schemas::identity_policy_resource("Task") == Some("configuration") {
        task_selection::apply_task_selections(txn, &selection_changes).await?;
    }
    let removal_identities = plan
        .removals()
        .iter()
        .map(|(collection, owner, id)| {
            (
                *collection,
                owner.clone(),
                gents_store::identity::DEFAULT_TENANT_ID.to_owned(),
                id.clone(),
            )
        })
        .collect::<Vec<_>>();
    let mut existing_removals = read_identity_records(txn, &removal_identities).await?;
    for (collection, owner, id) in plan.removals() {
        let removed = existing_removals
            .remove(&(
                *collection,
                owner.clone(),
                gents_store::identity::DEFAULT_TENANT_ID.to_owned(),
                id.clone(),
            ))
            .or_else(|| {
                let matching_key = existing_removals
                    .keys()
                    .find(|(c, o, _, i)| c == collection && o == owner && i == id)
                    .cloned();
                matching_key.and_then(|key| existing_removals.remove(&key))
            });
        if let Some((doc_id, _)) = removed {
            if *collection == Collection::InferenceBackend {
                semantics
                    .remove_inference_backend(txn, &doc_id, owner, id)
                    .await?;
            } else {
                txn.delete_configuration_document(collection.graphql_type(), &doc_id)
                    .await?;
            }
        }
    }
    event_grants.grant_changes(txn).await?;
    workspace_selection::apply(txn, workspace_selection).await?;
    declared_readers::apply(txn, declared_readers).await?;
    agent_target_access::apply(txn, agent_target_access, &queued_agents).await?;
    semantics.seed_event_consumers(txn, plan, binding).await?;
    let mut owners: BTreeSet<_> = plan
        .documents()
        .iter()
        .map(|document| {
            document_identity(document.collection, &document.add).map(|(owner, _)| owner)
        })
        .collect::<Result<_>>()?;
    owners.extend(plan.removals().iter().map(|(_, owner, _)| owner.as_str()));
    let mut introspected = IntrospectedFields::new();
    for owner in owners {
        let references = crate::ConfigReferences::load_in_txn(txn, owner).await?;
        references.validate_affected(&changed_configuration_keys(plan, owner)?)?;
        validate_outcome_source_fields(txn, plan, owner, &references, &mut introspected).await?;
        validate_advertised_profiles(txn, plan, owner, &references, policy).await?;
        validate_trigger_document_fields(txn, plan, owner, &references, &mut introspected).await?;
    }
    Ok(counts)
}
