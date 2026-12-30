use std::fs;
use std::sync::Arc;

use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};

use super::{
    grant_node_runtime_nac, open_encrypted_node, stamp_legacy_lineage_with_household_id,
    FreshTestHome, TestResult,
};
use crate::identity::{KeyIdentity, NodeIdentity};
use crate::local::backend_protection::configure_temporary_node;
use crate::local::document_acp::{self, DocumentAcp, VeraConnection};
use crate::local::home;
use crate::local::storage_backend::StoreMemory;
use crate::local::store_key::{persistent_builder, StoreKey};
use crate::node_scope::ContextCalls as _;

const LEGACY_PRE_GOVERNED_SDL: &str = r#"
type Node @policy(id: "$household", resource: "nodes") {
    node_did: String
    display_name: String
    enabled: Boolean
}
type Tenant @policy(id: "$household", resource: "tenants") {
    tenant_id: String
    node_did: String
    display_name: String
    default_tenant: Boolean
    created_at: String
}
type PackSecret @policy(id: "$household", resource: "tenant_secret_configuration") {
    secret_id: String
    node_did: String
    tenant_id: String
    pack_coordinate: String
    secret: JSON
}
type SourceWorkspace @policy(id: "$household", resource: "source_workspaces") {
    workspace_id: String
    node_did: String
    tenant_id: String
    kind: String
    display_name: String
    created_at: String
}
type SourceFile @policy(id: "$household", resource: "source_files") {
    workspace_id: String
    path: String
    created_at: String
    text: String
}
type Agent @policy(id: "$household", resource: "agents") {
    agent_did: String
    creation_nonce: String
    node_did: String
    display_name: String
    enabled: Boolean
}
type IsolatedWorkspace @policy(id: "$household", resource: "workspaces") {
    workspace_id: String
    work_unit_id: String
    repository_id: String
    owner_node_did: String
    writer_principal: String
    lifecycle_state: String
}
type AgentSession @policy(id: "$household", resource: "sessions") {
    session_id: String
    node_did: String
    requester_did: String
    agent_did: String
    created_at: String
}
type ExternalImportCursor @policy(id: "$household", resource: "sessions") {
    _filed_underID: String
    cursor_key: String
    node_did: String
    agent_did: String
    source: String
    status: String
}
type SessionAccessGrant @policy(id: "$household", resource: "enrollment_records") {
    session_doc_id: String
    node_did: String
    session_id: String
    agent_did: String
    subject_did: String
    role: String
    granted_by_did: String
    granted_at: DateTime
    revoked_at: DateTime
    revoked_by_did: String
}
type AgentRequest @policy(id: "$household", resource: "delivered_requests") {
    request_id: String
    purpose: String
    node_did: String
    requester_did: String
    agent_did: String
    session_id: String
    session_doc_id: String
    agent_doc_id: String
    retry_key: String
    content: String
    input: JSON
    lifecycle_state: String
    superseded_by_request_doc_id: String
    caused_by_parent_request_doc_id: String
    caused_by_parent_tool_call_doc_id: String
    terminal_output: JSON
    execution_generation: String
    execution_lease_secs: Int
    execution_lease_expires_at: String
    created_at: String
}
type AgentRequestRetryBudget @policy(id: "$household", resource: "request_retry_budgets") {
    request_doc_id: String
    node_did: String
    max_retries: Int
    signature: String
}
type AgentToolCall @policy(id: "$household", resource: "children") {
    tool_call_key: String
    request_id: String
    request_doc_id: String
    session_id: String
    session_doc_id: String
    agent_did: String
    creator_did: String
    node_did: String
    requester_did: String
    tool_name: String
    tool_call_id: String
    status: String
    lifecycle_state: String
}
type AgentOutputSegment @policy(id: "$household", resource: "children") {
    node_did: String
    requester_did: String
    session_id: String
    request_doc_id: String
    source_key: String
    source: JSON
    writer: JSON
    ordinal: Int
    runs: JSON
    stream_bytes_after: JSON
    payload: String
    close: JSON
    created_at: String
}
type AgentMessage @policy(id: "$household", resource: "children") {
    message_key: String
    session_id: String
    session_doc_id: String
    agent_did: String
    creator_did: String
    node_did: String
    requester_did: String
    request_doc_id: String
    publication: JSON
    outcome: String
    sequence: Int
    role: String
    blocks: JSON
    created_at: String
}
type InferenceCall @policy(id: "$household", resource: "children") {
    call_key: String
    call_id: String
    request_id: String
    session_id: String
    node_did: String
    agent_did: String
    backend_id: String
    call_kind: String
    call_seq: Int
    attempt: Int
    call_state: String
    request_doc_id: String
    model: String
    queued_at: String
    created_at: DateTime
}
type SourceReceipt @policy(id: "$household", resource: "source_receipts") {
    _nodeID: String
    _workspaceID: String
    receipt_id: String
    attempt_id: String
    sequence: Int
    phase: String
    kind: String
    source_digest: String
    outcome: String
    requester_did: String
    caused_by_request_doc_id: String
    caused_by_tool_call_doc_id: String
    created_at: DateTime
}
type AgentMemory @policy(id: "$household", resource: "agent_memory_facts") {
    memory_key: String
    node_did: String
    agent_did: String
    session_id: String
    session_doc_id: String
    request_doc_id: String
    creator_did: String
    source: String
    kind: String
    text: String
    content_hash: String
    created_at: DateTime
}
type CompactionEntry @policy(id: "$household", resource: "children") {
    compaction_key: String
    session_id: String
    node_did: String
    requester_did: String
    request_id: String
    request_doc_id: String
    sequence: Int
    summary: String
    source_message_versions: JSON
    created_at: DateTime
}
type RenderedRequestBlock @policy(id: "$household", resource: "children") {
    session_doc_id: String
    agent_did: String
    content_key: String
    payload: String
    byte_len: Int
    created_at: String
}
type RenderedRequest @policy(id: "$household", resource: "children") {
    capture_key: String
    request_doc_id: String
    request_commit_cid: String
    request_id: String
    session_id: String
    session_doc_id: String
    node_did: String
    requester_did: String
    agent_did: String
    capture_scope: String
    turn_index: Int
    attempt: Int
    capture_version: Int
    model_name: String
    source: String
    request_json: String
    provenance_json: String
    created_at: DateTime
}
type ToolFileContent @policy(id: "$tool_file_change", resource: "file_images") {
    node_did: String
    session_id: String
    tool_call_doc_id: String
    requester_did: String
    root: String
    path: String
    text: String @crdt(type: text)
    blob: Blob
}
type ToolFileChange @policy(id: "$tool_file_change", resource: "file_images") {
    tool_call_doc_id: String
    request_doc_id: String
    node_did: String
    session_id: String
    requester_did: String
    file_changes: JSON
}
type OwedDelivery @policy(id: "$household", resource: "owed_deliveries") {
    delivery_key: String
    node_did: String
    point: String
    plugin: String
    subject_kind: String
    subject_id: String
    subject_doc_id: String
    subject_node_did: String
    actor_did: String
    runner_did: String
    terminal_state: String
    occurred_at: String
    settlement: String
    created_at: String
}
type Trigger @policy(id: "$household", resource: "configuration") {
    trigger_id: String
    node_did: String
    tenant_id: String
    display_name: String
    enabled: Boolean
}
type TriggerFire @policy(id: "$household", resource: "children") {
    fire_key: String
    owner_did: String
    trigger_id: String
    source_collection: String
    source_doc_id: String
    request_id: String
    session_id: String
    actor_did: String
    fire_sequence: Int
    created_at: DateTime
}
type FireOutcome @policy(id: "$household", resource: "children") {
    handoff_id: String
    fire_key: String
    owner_did: String
    trigger_id: String
    source_collection: String
    source_doc_id: String
    request_id: String
    session_id: String
    terminal_state: String
    created_at: DateTime
}
type EventGroupState @policy(id: "$household", resource: "agent_children") {
    group_key: String
    node_did: String
    consumer: JSON
    correlation: String
    consumer_config_key: String
    first_seen_at: DateTime
}
type EventSourceCursor @policy(id: "$household", resource: "configuration") {
    cursor_key: String
    owner_did: String
    consumer: JSON
    source_collection: String
    after: String
}
type MailboxItem @policy(id: "$household", resource: "configuration") {
    item_id: String
    body: String
}
type CustomPackNote @policy(id: "$household", resource: "configuration") {
    note_key: String
    title: String
    body: String
}
"#;

pub(super) fn legacy_rc8_household_policy_yaml() -> String {
    let mut out = String::new();
    let mut skip_create_line = false;
    for line in gents_protocol::schemas::AGENT_OWNERSHIP_POLICY.lines() {
        if skip_create_line {
            skip_create_line = false;
            continue;
        }
        if line == "    collection:" {
            skip_create_line = true;
            continue;
        }
        if line == "        manages: [tenant_owner, administrator, member, agent_manager]" {
            out.push_str(
                "        manages: [tenant_owner, administrator, member, agent_manager, mailbox_recipient]\n",
            );
            continue;
        }
        out.push_str(line);
        out.push('\n');
        if line == "        types: [tenants->tenant_owner, tenants->administrator]" {
            out.push_str("      - name: mailbox_recipient\n");
            out.push_str("        types: [actor]\n");
        }
    }
    out
}

pub(super) fn legacy_rc8_household_policy_id() -> String {
    let yaml = legacy_rc8_household_policy_yaml();
    let parsed = acp::policy_yaml::parse_policy_yaml(&yaml).expect("legacy RC8 policy YAML parses");
    acp::policy_yaml::generate_policy_id(&parsed, 0)
}

pub(super) async fn create_legacy_pre_governed_home(
    key_seed: u8,
    lineage: u64,
) -> TestResult<FreshTestHome> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().to_path_buf();
    let data = home.join("data");
    let (lock_home, lock_data) = (home.clone(), data.clone());
    let lock = nuclei::task::spawn_blocking(move || -> TestResult<home::StoreLock> {
        fs::create_dir_all(&lock_data)?;
        Ok(home::lock_store(&lock_home, &lock_data)?)
    })
    .await?;
    let key = StoreKey::from_host(&[key_seed; 32])?;
    let node_key_path = home.join("node.key");
    let node: Arc<dyn NodeIdentity> =
        nuclei::task::spawn_blocking(move || -> TestResult<Arc<dyn NodeIdentity>> {
            Ok(Arc::new(KeyIdentity::load_or_create(node_key_path, None)?))
        })
        .await?;
    let owner_key_path = home.join("owner.key");
    let owner_identity: Arc<dyn NodeIdentity> =
        nuclei::task::spawn_blocking(move || -> TestResult<Arc<dyn NodeIdentity>> {
            Ok(Arc::new(KeyIdentity::load_or_create(owner_key_path, None)?))
        })
        .await?;
    let owner = identity::Did::new(owner_identity.did())?;
    let ids = HomePolicyIds::node_store();

    let builder = configure_temporary_node(
        persistent_builder(&data, &key, StoreMemory::SERVER)?,
        "defra-mig-legacy-fixture",
    )
    .with_storage_durability(storage::backends::DurabilityMode::Immediate)
    .with_node_identity_did(node.did().to_owned())
    .with_node_acp_owner(owner.as_str());
    let (builder, new_device) = document_acp::configure_fresh_with_bulletin(
        builder,
        &data,
        &key,
        DocumentAcp::Local,
        &node,
        &VeraConnection::default(),
        false,
    )
    .await?;
    let embedded = Arc::new(builder.build().await?);
    let _ = document_acp::created(
        &embedded,
        DocumentAcp::Local,
        &VeraConnection::default(),
        &data,
        &key,
        new_device,
    )
    .await?;
    grant_node_runtime_nac(&embedded, &owner, node.did()).await?;

    let owner_ctx = super::actor_context(owner.as_str());
    let legacy_household_yaml = legacy_rc8_household_policy_yaml();
    let legacy_household_id = embedded
        .add_dac_policy_with_counter_as(&owner_ctx, &legacy_household_yaml, 0)
        .await?;
    assert_eq!(legacy_household_id, legacy_rc8_household_policy_id());
    for policy in BuiltInPolicy::ALL {
        if policy == BuiltInPolicy::Household {
            continue;
        }
        let _ = embedded
            .add_dac_policy_with_counter_as(&owner_ctx, policy.definition(), 0)
            .await?;
    }
    let legacy_sdl = ids
        .render(LEGACY_PRE_GOVERNED_SDL)
        .replace(ids.id(BuiltInPolicy::Household), &legacy_household_id);
    embedded.add_collection_as(&owner_ctx, &legacy_sdl).await?;
    embedded.shutdown().await?;
    drop(embedded);
    home::wait_for_engine_release(&data).await?;

    stamp_legacy_lineage_with_household_id(&data, &key, lineage, 1, true, &legacy_household_id)
        .await?;
    drop(lock);
    Ok(FreshTestHome {
        _dir: dir,
        home,
        data,
        key,
        node,
        owner,
    })
}

pub(super) async fn open_legacy_node(fixture: &FreshTestHome) -> TestResult<Arc<defra_node::Node>> {
    open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await
}
