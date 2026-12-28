use gents_store::config_client::{ConfigAccess, ConfigClientError};
use gents_store::identity::{GrantSet, KeyIdentity, NodeIdentity as _};
use serde_json::{json, Value};

use crate::backend_credential::{
    backend_credential_in_txn, put_backend_credential_in_txn, BackendCredential,
    BackendCredentialSecret,
};
use crate::test_support::{bootstrap_signed_test_node, AdmitAllProfiles, SignedHome};

async fn key(name: &'static str) -> KeyIdentity {
    nuclei::task::spawn_blocking(move || gents_store::test_support::test_identity(name)).await
}

/// A client whose key may create documents; what it may file is left to the
/// policy.
async fn client(home: &SignedHome, key: &KeyIdentity) -> ConfigAccess {
    GrantSet::AgentBaseline
        .grant(&home.node_access(), &key.did().parse().unwrap())
        .await
        .unwrap();
    home.client_access(key)
}

async fn node_doc(access: &ConfigAccess, node_did: &str) -> String {
    access
        .transact_readonly("test.create_gate.node", |txn| {
            Box::pin(async move { crate::registered_node_doc_in_txn(txn, node_did).await })
        })
        .await
        .unwrap()
}

async fn create(
    access: &ConfigAccess,
    collection: &str,
    input: Value,
) -> Result<String, ConfigClientError> {
    let sdl = gents_protocol::schemas::ALL_COLLECTION_NAMES
        .iter()
        .zip(gents_protocol::schemas::ALL)
        .chain(
            gents_protocol::schemas::RUNTIME_COLLECTION_NAMES
                .iter()
                .zip(gents_protocol::schemas::RUNTIME_ALL),
        )
        .find_map(|(name, sdl)| (*name == collection).then_some(*sdl))
        .unwrap();
    let mutation = format!(
        "mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"
    );
    let variables = json!({ "input": input });
    let created = access
        .transact_write("test.create_gate", |txn| {
            let (mutation, variables) = (&mutation, &variables);
            Box::pin(async move {
                txn.execute_client_signed_create(mutation, variables, sdl)
                    .await
            })
        })
        .await?;
    Ok(gents_store::graphql::created_doc_id(&created, collection).unwrap())
}

/// Whether the policy admitted the create; any other failure is the test's.
fn admitted(created: Result<String, ConfigClientError>) -> bool {
    match created {
        Ok(_) => true,
        Err(error) if error.is_create_refused() => false,
        Err(error) => panic!("the create failed for another reason: {error}"),
    }
}

/// A row of `collection` that names `node_did` and is told apart by `id`.
fn row(collection: &str, node_did: &str, id: &str) -> Value {
    let mut row = json!({ "node_did": node_did });
    let fields = match collection {
        "Tenant" => json!({ "tenant_id": id }),
        "TenantRegistration" => {
            json!({ "tenant_id": id, "tenant_doc_id": "elsewhere", "status": "active" })
        }
        "InferenceBackendMetadata" => json!({
            "backend_id": id, "name": id, "provider_kind": "OpenAiCompatible",
            "endpoint": "http://127.0.0.1:9/v1", "auth_kind": "unauthenticated",
        }),
        "InferenceBackend" => json!({
            "backend_id": id, "name": id, "provider_kind": "OpenAiCompatible",
            "endpoint": "http://127.0.0.1:9/v1", "auth": { "kind": "unauthenticated" },
        }),
        "OAuthCredential" => json!({ "credential_id": id, "provider": "xai-oauth" }),
        "BackendCredential" => json!({ "credential_id": id, "version": "foreign" }),
        "PackSecret" => json!({ "secret_id": id, "tenant_id": "tenant" }),
        collection => panic!("no create gate is modeled for {collection}"),
    };
    row.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    row
}

#[nuclei::test]
async fn modeled_creators_file_configuration_rows() {
    let home = SignedHome::start(
        "configuration-create-gates",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let node_did = home.node_did().to_owned();
    let node = node_doc(&home.user_access, &node_did).await;
    let (administrator, owner, tenant_administrator, unrelated) = (
        key("create-gate-administrator").await,
        key("create-gate-tenant-owner").await,
        key("create-gate-tenant-administrator").await,
        key("create-gate-unrelated").await,
    );
    home.user_access
        .add_actor_relationship(
            "Node",
            &node,
            "administrator",
            &administrator.did().parse().unwrap(),
        )
        .await
        .unwrap();
    let tenant = gents_store::identity::create_tenant(
        &home.user_access,
        &home.node_access(),
        &node_did,
        "tenant",
        "Tenant",
        owner.did(),
        false,
    )
    .await
    .unwrap()
    .tenant_doc_id;
    let owner = client(&home, &owner).await;
    owner
        .add_actor_relationship(
            "Tenant",
            &tenant,
            "administrator",
            &tenant_administrator.did().parse().unwrap(),
        )
        .await
        .unwrap();
    let agent = home.create_agent("Ordinary", &AdmitAllProfiles).await;
    let accesses = [
        ("user", home.user_access.clone()),
        ("administrator", client(&home, &administrator).await),
        ("runtime", home.node_access()),
        ("agent", home.agent_access(&agent)),
        ("tenant-owner", owner),
        (
            "tenant-administrator",
            client(&home, &tenant_administrator).await,
        ),
        ("unrelated", client(&home, &unrelated).await),
    ];
    for case in gents_lean_vocab::families::identity_configuration_create_gates_creation::cases() {
        let (_, access) = accesses
            .iter()
            .find(|(actor, _)| *actor == case.input.actor)
            .expect("modeled actor");
        let collection = case.input.collection.as_str();
        let id = format!("{collection}-{}", case.input.actor).to_lowercase();
        let mut input = row(collection, &node_did, &id);
        if collection == "PackSecret" {
            input["_owning_tenantID"] = json!(tenant);
        } else {
            input["_nodeID"] = json!(node);
        }
        case.check(admitted(create(access, collection, input).await));
    }
}

/// The Node's configuration is the rows filed under it by its own authors. An
/// unrelated User files rows only under its own Node, and they stay that Node's.
#[nuclei::test]
async fn an_unrelated_users_rows_neither_enter_the_node_nor_take_the_names_of_its_own() {
    let home = SignedHome::start(
        "foreign-configuration-rows",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let node_did = home.node_did().to_owned();
    let node_access = home.node_access();
    let node = node_doc(&home.user_access, &node_did).await;
    let unrelated = key("foreign-configuration-unrelated").await;
    let foreign = client(&home, &unrelated).await;
    bootstrap_signed_test_node(&foreign, unrelated.did()).await;
    let foreign_node = node_doc(&foreign, unrelated.did()).await;

    for collection in [
        "Tenant",
        "TenantRegistration",
        "InferenceBackendMetadata",
        "OAuthCredential",
        "BackendCredential",
        "PackSecret",
    ] {
        let mut unfiled = row(collection, &node_did, "name");
        assert!(!admitted(
            create(&foreign, collection, unfiled.clone()).await
        ));
        if collection != "PackSecret" {
            unfiled["_nodeID"] = json!(node);
            assert!(!admitted(create(&foreign, collection, unfiled).await));
        }
    }
    let runtime = node_did.parse().unwrap();
    for collection in [
        "Tenant",
        "TenantRegistration",
        "InferenceBackendMetadata",
        "InferenceBackend",
        "OAuthCredential",
        "BackendCredential",
    ] {
        let mut input = row(collection, &node_did, "name");
        input["_nodeID"] = json!(foreign_node);
        let doc = create(&foreign, collection, input)
            .await
            .unwrap_or_else(|error| panic!("foreign create of {collection} failed: {error:?}"));
        if collection == "Tenant" {
            foreign
                .add_actor_relationship("Tenant", &doc, "member", &runtime)
                .await
                .unwrap();
        } else if matches!(
            collection,
            "TenantRegistration" | "InferenceBackendMetadata"
        ) {
            foreign
                .add_actor_relationship("Node", &foreign_node, "runtime_reader", &runtime)
                .await
                .unwrap();
        } else {
            foreign
                .add_actor_relationship(collection, &doc, "runtime_writer", &runtime)
                .await
                .unwrap();
        }
        let visible = node_access
            .execute(&format!("{{ {collection} {{ _docID }} }}"))
            .await
            .unwrap();
        assert_eq!(visible["data"][collection][0]["_docID"], json!(doc));
    }

    // Foreign TriggerFire squatting the victim's `fire_key` under a foreign
    // session does not block the victim's own session from creating a
    // TriggerFire with the same `fire_key`.
    let foreign_agent_did = format!("did:key:z6MkForeignAgent{}", uuid::Uuid::new_v4().simple());
    let foreign_agent = create(
        &foreign,
        "Agent",
        json!({
            "node_did": unrelated.did(),
            "agent_did": foreign_agent_did,
            "display_name": "ForeignAgent",
            "enabled": true,
        }),
    )
    .await
    .unwrap();
    let foreign_session = create(
        &foreign,
        "AgentSession",
        json!({
            "_agentID": foreign_agent,
            "node_did": unrelated.did(),
            "agent_did": foreign_agent_did,
            "session_id": "foreign-sess",
            "created_at": "2026-01-01T00:00:00Z",
        }),
    )
    .await
    .unwrap();
    create(
        &foreign,
        "TriggerFire",
        json!({
            "_filed_underID": foreign_session,
            "fire_key": "squat-key",
            "owner_did": node_did,
            "trigger_id": "trig-1",
            "source_collection": "Schedule",
            "source_doc_id": "src-1",
            "task_id": "task-1",
            "request_id": "req-1",
            "session_id": "victim-sess",
            "emit_outcome": false,
            "queued_serial": false,
            "created_at": "2026-01-01T00:00:00Z",
            "actor_did": unrelated.did(),
            "fire_sequence": 0,
        }),
    )
    .await
    .unwrap();

    let active = || gents_store::identity::is_tenant_active(&home.node, &node_did, "name");
    assert!(!active().await.unwrap());
    assert!(backend_credential_in_txn(&node_access, &node_did, "name")
        .await
        .is_err());
    let owner = key("foreign-configuration-tenant-owner").await;
    gents_store::identity::create_tenant(
        &home.user_access,
        &node_access,
        &node_did,
        "name",
        "Name",
        owner.did(),
        false,
    )
    .await
    .unwrap();
    assert!(active().await.unwrap());
    let stored = BackendCredential {
        credential_id: "name".into(),
        node_did: node_did.clone(),
        provider_kind: "OpenAiCompatible".into(),
        endpoint: "http://127.0.0.1:9/v1".into(),
        version: "own".into(),
        secret: BackendCredentialSecret::ApiKey {
            key: "own-key".into(),
        },
    };
    home.user_access
        .transact_write("test.create_gate.credential", |txn| {
            let stored = &stored;
            Box::pin(async move { put_backend_credential_in_txn(txn, stored).await })
        })
        .await
        .unwrap();
    let read = backend_credential_in_txn(&node_access, &node_did, "name")
        .await
        .unwrap();
    assert_eq!(read.version, "own");
    let mut account = row("OAuthCredential", &node_did, "name");
    account["_nodeID"] = json!(node);
    assert!(admitted(
        create(&home.user_access, "OAuthCredential", account).await
    ));
    let backend: crate::InferenceBackend = serde_json::from_value(json!({
        "node_did": node_did, "backend_id": "name", "name": "Name",
        "provider_kind": "OpenAiCompatible", "endpoint": "http://127.0.0.1:9/v1",
        "auth": { "kind": "unauthenticated" },
    }))
    .unwrap();
    crate::write_inference_backend_document(&home.user_access, &backend, &AdmitAllProfiles)
        .await
        .unwrap();
    let mut legacy_backend = row("InferenceBackend", &node_did, "name");
    legacy_backend["_nodeID"] = json!(node);
    assert!(admitted(
        create(&home.user_access, "InferenceBackend", legacy_backend).await
    ));
    let victim_agent = home
        .create_agent("VictimTriggerAgent", &AdmitAllProfiles)
        .await;
    let victim_agent_doc = home
        .user_access
        .execute(&format!(
            r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            victim_agent.agent_did
        ))
        .await
        .unwrap()["data"]["Agent"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let victim_session = create(
        &home.user_access,
        "AgentSession",
        json!({
            "_agentID": victim_agent_doc,
            "node_did": node_did,
            "agent_did": victim_agent.agent_did,
            "session_id": "victim-sess",
            "created_at": "2026-01-01T00:00:00Z",
        }),
    )
    .await
    .unwrap();
    assert!(admitted(
        create(
            &home.user_access,
            "TriggerFire",
            json!({
                "_filed_underID": victim_session,
                "fire_key": "squat-key",
                "owner_did": node_did,
                "trigger_id": "trig-1",
                "source_collection": "Schedule",
                "source_doc_id": "src-1",
                "task_id": "task-1",
                "request_id": "req-1",
                "session_id": "victim-sess",
                "emit_outcome": false,
                "queued_serial": false,
                "created_at": "2026-01-01T00:00:00Z",
                "actor_did": node_did,
                "fire_sequence": 0,
            }),
        )
        .await
    ));
}

/// A Tenant filed under this Node that names another one is neither the Node's
/// default Tenant nor a Tenant whose manager may provision an Agent.
#[nuclei::test]
async fn a_tenant_naming_another_node_is_not_used_by_this_one() {
    let home = SignedHome::start(
        "tenant-names-another-node",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let (runtime, node_did) = (home.node_access(), home.node_did().to_owned());
    let filed_under = node_doc(&runtime, &node_did).await;
    let owner = key("tenant-names-another-node-owner").await;
    let mut tenants = Vec::new();
    for tenant_id in ["default", "team"] {
        let input = json!({
            "_nodeID": filed_under, "tenant_id": tenant_id, "node_did": "did:key:elsewhere",
        });
        tenants.push(create(&runtime, "Tenant", input).await.unwrap());
    }
    let default = gents_store::identity::ensure_default_tenant(
        &home.user_access,
        &runtime,
        &node_did,
        owner.did(),
    )
    .await;
    assert!(
        default
            .as_ref()
            .map_or(true, |created| created.tenant_doc_id != tenants[0]),
        "a Tenant naming another Node must never be adopted as this Node's default Tenant"
    );

    let manager = key("tenant-names-another-node-manager").await;
    let manager_did = manager.did().parse().unwrap();
    runtime
        .add_actor_relationship("Tenant", &tenants[1], "tenant_owner", &manager_did)
        .await
        .unwrap();
    let registration = json!({
        "_nodeID": filed_under, "tenant_id": "team", "node_did": node_did,
        "tenant_doc_id": tenants[1], "status": "active",
    });
    create(&home.user_access, "TenantRegistration", registration)
        .await
        .unwrap();
    let provisioned = gents_store::identity::provision_agent_identity_authorized(
        &home.store.node,
        home.store.node_identity.as_ref(),
        &manager_did,
    )
    .await;
    assert!(
        matches!(
            provisioned,
            Err(gents_store::identity::AgentProvisionError::Unauthorized)
        ),
        "{:?}",
        provisioned.map(|binding| binding.agent_did)
    );
}
