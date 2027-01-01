use gents_documents::test_support::SignedHome;
use gents_protocol::graphql::graphql_rows_from_response;
use gents_store::config_client::{ConfigAccess, TransactionFailure};
use gents_store::graphql::{created_doc_id, escape_graphql_string};
use gents_store::identity::{
    actor_holds_shared_backend_use, actor_tenant_active, agent_dispatch_tenant_active,
    create_tenant, enroll_tenant_member, enroll_tenant_member_receipt, ensure_default_tenant,
    grant_shared_backend_to_tenant, reactivate_tenant, resolve_agent_tier,
    revoke_tenant_member_receipt, suspend_tenant, KeyIdentity, NodeIdentity, TenantRole,
    UserEnrollmentRole, TENANT_ENGINEER_NAC_PERMISSIONS,
};
use gents_store::node_extension::Extensions;
use gents_store::subscription_source::{current_auth_rev, UpdateSubscriptionSource};
use gents_store::test_support::test_identity;

async fn grant_tenant_engineer_nac(nac: &ConfigAccess, did: &str) {
    let target = identity::Did::new(did).expect("valid engineer DID");
    for perm in TENANT_ENGINEER_NAC_PERMISSIONS {
        nac.grant_node_permission(&target, *perm)
            .await
            .expect("grant TenantEngineer NAC");
    }
}

async fn can_read_doc(access: &ConfigAccess, collection: &str, doc_id: &str) -> bool {
    let query = format!(
        r#"{{ {collection}(filter: {{ _docID: {{ _eq: "{}" }} }}, limit: 1) {{ _docID }} }}"#,
        escape_graphql_string(doc_id)
    );
    match access.execute(&query).await {
        Ok(resp) => !graphql_rows_from_response(&resp, collection).is_empty(),
        Err(error) if error.permission_denied() => false,
        Err(error) => panic!("unexpected store error reading {collection}/{doc_id}: {error}"),
    }
}

async fn create_signed_doc(
    access: &ConfigAccess,
    op: &'static str,
    collection: &str,
    schema: &'static str,
    input: serde_json::Value,
) -> String {
    let mutation = format!(
        "mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"
    );
    let vars = serde_json::json!({ "input": input });
    let created = access
        .transact_write(op, |txn| {
            let mutation = mutation.clone();
            let vars = vars.clone();
            Box::pin(async move {
                txn.execute_client_signed_create(&mutation, &vars, schema)
                    .await
            })
        })
        .await
        .unwrap_or_else(|err| panic!("create {collection} ({op}): {err}"));
    created_doc_id(&created, collection)
        .unwrap_or_else(|err| panic!("docID for {collection} ({op}): {err}"))
}

async fn can_update_tools_doc(access: &ConfigAccess, doc_id: &str, name: &str) -> bool {
    // DefraDB client-signed updates require reading the document head first; if
    // the actor cannot read the document at all, update is denied by ACP.
    if !can_read_doc(access, "Tools", doc_id).await {
        return false;
    }
    let mutation = format!(
        r#"mutation($input: ToolsMutationInputArg!) {{ update_Tools(docID: "{}", input: $input) {{ _docID }} }}"#,
        escape_graphql_string(doc_id),
    );
    let vars = serde_json::json!({ "input": { "display_name": name } });
    match access
        .transact_write("test.tenant.update_tools", |txn| {
            let mutation = mutation.clone();
            let vars = vars.clone();
            Box::pin(async move {
                txn.execute_client_signed_update(&mutation, &vars, gents_protocol::schemas::TOOLS)
                    .await
            })
        })
        .await
    {
        Ok(_) => true,
        Err(error) if error.permission_denied() => false,
        Err(error) => panic!("unexpected store error updating Tools/{doc_id}: {error}"),
    }
}

/// Replays Lean `Conformance.MultiTenantAccess.isolation` against a real
/// `SignedHome` DefraDB instance with two live tenants (Tenant A + Tenant B),
/// proving cross-tenant isolation, zero ambient Node-admin read on tenant
/// configs, runtime-writer-only secret custody (`secret_configuration` and
/// `tenant_secret_configuration`), `shared_inference_backends` `uses` grants,
/// `TenantEngineer` session privacy, and live NAC/ACP tenant suspension.
#[nuclei::test]
async fn multi_tenant_access_isolation_matches_lean_against_real_defradb() {
    use gents_lean_vocab::families::multi_tenant_access_isolation as fam;

    let home = SignedHome::start("mt-access-iso", Extensions::none()).await;
    let node_did = home.node_did().to_owned();
    let runtime_access = home.node_access();
    let node_admin_access = &home.user_access;

    let user_a: KeyIdentity = test_identity("mt-iso-user-a");
    let user_b: KeyIdentity = test_identity("mt-iso-user-b");
    let eng_a: KeyIdentity = test_identity("mt-iso-eng-a");
    let eng_b: KeyIdentity = test_identity("mt-iso-eng-b");

    let tenant_a = create_tenant(
        node_admin_access,
        &runtime_access,
        &node_did,
        "tenant-a",
        "Tenant A",
        user_a.did(),
        false,
    )
    .await
    .expect("create tenant-a");
    let tenant_b = create_tenant(
        node_admin_access,
        &runtime_access,
        &node_did,
        "tenant-b",
        "Tenant B",
        user_b.did(),
        false,
    )
    .await
    .expect("create tenant-b");

    let user_a_access = home.store.client_access(&user_a);
    let user_b_access = home.store.client_access(&user_b);
    let eng_a_access = home.store.client_access(&eng_a);
    let eng_b_access = home.store.client_access(&eng_b);

    // Grant TenantEngineer (`tenants#administrator` ONLY, zero `nodes#*`).
    user_a_access
        .add_actor_relationship(
            "Tenant",
            &tenant_a.tenant_doc_id,
            "administrator",
            &identity::Did::new(eng_a.did()).unwrap(),
        )
        .await
        .expect("grant eng-a tenants#administrator");
    grant_tenant_engineer_nac(&runtime_access, eng_a.did()).await;

    user_b_access
        .add_actor_relationship(
            "Tenant",
            &tenant_b.tenant_doc_id,
            "administrator",
            &identity::Did::new(eng_b.did()).unwrap(),
        )
        .await
        .expect("grant eng-b tenants#administrator");
    grant_tenant_engineer_nac(&runtime_access, eng_b.did()).await;

    // Tenant A & B `Tools` documents parented ONLY by their respective `Tenant`
    // (`tenant_parent -> tenants:<doc>`), never `Node`!
    let tools_a_doc = create_signed_doc(
        &user_a_access,
        "test.mt.tools_a",
        "Tools",
        gents_protocol::schemas::TOOLS,
        serde_json::json!({
            "tools_id": "tools-a",
            "node_did": &node_did,
            "tenant_id": "tenant-a",
            "display_name": "Tools A",
        }),
    )
    .await;
    user_a_access
        .add_resource_relationship(
            "Tools",
            &tools_a_doc,
            "tenant_parent",
            "tenants",
            &tenant_a.tenant_doc_id,
        )
        .await
        .expect("link tools-a tenant_parent");

    let tools_b_doc = create_signed_doc(
        &user_b_access,
        "test.mt.tools_b",
        "Tools",
        gents_protocol::schemas::TOOLS,
        serde_json::json!({
            "tools_id": "tools-b",
            "node_did": &node_did,
            "tenant_id": "tenant-b",
            "display_name": "Tools B",
        }),
    )
    .await;
    user_b_access
        .add_resource_relationship(
            "Tools",
            &tools_b_doc,
            "tenant_parent",
            "tenants",
            &tenant_b.tenant_doc_id,
        )
        .await
        .expect("link tools-b tenant_parent");

    // Node-level `BackendCredential` (`secret_configuration`: `read := [runtime_writer]`).
    let node_doc = {
        let resp = node_admin_access
            .execute(&format!(
                r#"{{ Node(filter: {{ node_did: {{ _eq: "{}" }} }}, limit: 1) {{ _docID }} }}"#,
                escape_graphql_string(&node_did)
            ))
            .await
            .expect("query Node");
        graphql_rows_from_response(&resp, "Node")[0]["_docID"]
            .as_str()
            .expect("Node docID")
            .to_owned()
    };
    // Another administrator stores it: whoever stores a secret owns the row.
    let secret_admin: KeyIdentity = test_identity("mt-iso-secret-admin");
    let secret_admin_did = identity::Did::new(secret_admin.did()).unwrap();
    node_admin_access
        .add_actor_relationship("Node", &node_doc, "administrator", &secret_admin_did)
        .await
        .expect("grant secret admin");
    gents_store::identity::GrantSet::AgentBaseline
        .grant(&runtime_access, &secret_admin_did)
        .await
        .expect("grant secret admin NAC");
    let secret_admin_access = home.store.client_access(&secret_admin);
    let node_secret_doc = create_signed_doc(
        &secret_admin_access,
        "test.mt.node_secret",
        "BackendCredential",
        gents_protocol::schemas::BACKEND_CREDENTIAL,
        serde_json::json!({
            "_nodeID": &node_doc,
            "node_did": &node_did,
            "credential_id": "node-secret-1",
        }),
    )
    .await;
    secret_admin_access
        .add_actor_relationship(
            "BackendCredential",
            &node_secret_doc,
            "runtime_writer",
            &identity::Did::new(&node_did).unwrap(),
        )
        .await
        .expect("grant runtime_writer on node-secret-1");

    // Tenant A `PackSecret` (`tenant_secret_configuration`: `read := [runtime_writer]`).
    let tenant_secret_created = runtime_access
        .write(
            "test.mt.pack_secret_a",
            &format!(
                r#"mutation {{ create_PackSecret(input: {{ _owning_tenantID: "{}", secret_id: "secret-a", node_did: "{}", tenant_id: "tenant-a", pack_coordinate: "demo/pack", updated_at: "2026-12-11T00:00:00Z" }}) {{ _docID }} }}"#,
                escape_graphql_string(&tenant_a.tenant_doc_id),
                escape_graphql_string(&node_did)
            ),
        )
        .await
        .expect("create secret-a");
    let tenant_secret_doc =
        created_doc_id(&tenant_secret_created, "PackSecret").expect("secret-a docID");
    runtime_access
        .add_actor_relationship(
            "PackSecret",
            &tenant_secret_doc,
            "runtime_writer",
            &identity::Did::new(&node_did).unwrap(),
        )
        .await
        .expect("grant runtime_writer on secret-a");

    // Shared `InferenceBackendMetadata` (`shared_inference_backends`) granted ONLY to Tenant A.
    let backend_doc = create_signed_doc(
        node_admin_access,
        "test.mt.shared_backend",
        "InferenceBackendMetadata",
        gents_protocol::schemas::INFERENCE_BACKEND_METADATA,
        serde_json::json!({
            "_nodeID": &node_doc,
            "node_did": &node_did,
            "backend_id": "backend-1",
            "name": "shared",
            "provider_kind": "OpenAiCompatible",
            "endpoint": "http://127.0.0.1:8000/v1",
            "auth_kind": "unauthenticated",
            "enabled": true,
        }),
    )
    .await;
    grant_shared_backend_to_tenant(node_admin_access, &backend_doc, &tenant_a.tenant_doc_id)
        .await
        .expect("grant shared backend to tenant-a");

    // Tenant A specialist Agent + User A's private AgentSession (eng-a MUST NOT read it!).
    let spec_agent_id: KeyIdentity = test_identity("mt-iso-spec-a");
    let spec_agent_doc = create_signed_doc(
        &user_a_access,
        "test.mt.spec_agent_a",
        "Agent",
        gents_protocol::schemas::AGENT,
        serde_json::json!({
            "agent_did": spec_agent_id.did(),
            "node_did": &node_did,
            "tenant_id": "tenant-a",
            "display_name": "Spec A",
        }),
    )
    .await;
    user_a_access
        .add_resource_relationship(
            "Agent",
            &spec_agent_doc,
            "tenant_parent",
            "tenants",
            &tenant_a.tenant_doc_id,
        )
        .await
        .expect("link spec-agent-a tenant_parent");
    let sess_doc = create_signed_doc(
        &user_a_access,
        "test.mt.private_session",
        "AgentSession",
        gents_protocol::schemas::AGENT_SESSION,
        serde_json::json!({
            "_agentID": &spec_agent_doc,
            "node_did": &node_did,
            "session_id": "sess-spec",
            "requester_did": user_a.did(),
            "agent_did": spec_agent_id.did(),
            "created_at": "2026-12-11T00:00:00Z",
        }),
    )
    .await;
    user_a_access
        .add_resource_relationship(
            "AgentSession",
            &sess_doc,
            "parent",
            "agents",
            &spec_agent_doc,
        )
        .await
        .expect("link sess-spec parent");

    let cases = fam::cases();
    let mut tenant_b_suspended = false;
    for case in cases {
        if case.input.suspend_tenant_b && !tenant_b_suspended {
            suspend_tenant(
                &home.store.node,
                node_admin_access,
                &runtime_access,
                &node_did,
                "tenant-b",
                &[user_b.did(), eng_b.did()],
            )
            .await
            .expect("suspend tenant-b");
            tenant_b_suspended = true;
        }
        let access = match case.input.actor.as_str() {
            "user-a" => &user_a_access,
            "user-b" => &user_b_access,
            "eng-a" => &eng_a_access,
            "eng-b" => &eng_b_access,
            "node-admin" => node_admin_access,
            "runtime" => &runtime_access,
            other => panic!("unexpected modeled actor {other}"),
        };
        let allowed = match (
            case.input.resource.as_str(),
            case.input.object_id.as_str(),
            case.input.permission.as_str(),
        ) {
            ("tenant_configuration", "tools-a", "read") => {
                can_read_doc(access, "Tools", &tools_a_doc).await
            }
            ("tenant_configuration", "tools-a", "update") => {
                can_update_tools_doc(access, &tools_a_doc, "Tools A updated").await
            }
            ("tenant_configuration", "tools-b", "read") => {
                can_read_doc(access, "Tools", &tools_b_doc).await
            }
            ("tenant_configuration", "tools-b", "update") => {
                can_update_tools_doc(access, &tools_b_doc, "Tools B updated").await
            }
            ("secret_configuration", "node-secret-1", "read") => {
                can_read_doc(access, "BackendCredential", &node_secret_doc).await
            }
            ("tenant_secret_configuration", "secret-a", "read") => {
                can_read_doc(access, "PackSecret", &tenant_secret_doc).await
            }
            ("shared_inference_backends", "backend-1", "use") => {
                let actor_did = access
                    .actor_did()
                    .expect("actor DID for shared backend use check");
                actor_holds_shared_backend_use(
                    &home.store.node,
                    &node_did,
                    &backend_doc,
                    &actor_did,
                )
                .await
                .expect("evaluate shared_inference_backends#use")
            }
            ("sessions", "sess-spec", "read") => {
                can_read_doc(access, "AgentSession", &sess_doc).await
            }
            other => panic!("unexpected modeled triple {other:?}"),
        };
        case.check(allowed);
    }

    home.store.node.shutdown().await.expect("shutdown home");
}

/// Replays Lean `Conformance.MultiTenantEnrollment.lifecycle` against a real
/// `SignedHome` DefraDB instance, proving `revoke_always_admissible` while
/// suspended, zero resurrection on reactivation, and preservation of
/// pre-existing direct ACP grants.
#[nuclei::test]
async fn multi_tenant_enrollment_lifecycle_matches_lean_against_real_defradb() {
    use gents_lean_vocab::families::multi_tenant_enrollment_lifecycle as fam;

    let home = SignedHome::start("mt-enroll-life", Extensions::none()).await;
    let node_did = home.node_did().to_owned();
    let runtime_access = home.node_access();
    let node_admin_access = &home.user_access;

    for (idx, case) in fam::cases().into_iter().enumerate() {
        let tenant_id = format!("tenant-life-{idx}");
        let owner: KeyIdentity = test_identity(&format!("mt-life-owner-{idx}"));
        let member: KeyIdentity = test_identity(&format!("mt-life-member-{idx}"));

        let created = create_tenant(
            node_admin_access,
            &runtime_access,
            &node_did,
            &tenant_id,
            &tenant_id,
            owner.did(),
            false,
        )
        .await
        .expect("create tenant");
        let owner_access = home.store.client_access(&owner);

        if case.input.preexisting_direct_grant {
            owner_access
                .add_actor_relationship(
                    "Tenant",
                    &created.tenant_doc_id,
                    "member",
                    &identity::Did::new(member.did()).unwrap(),
                )
                .await
                .expect("seed preexisting direct grant");
        }

        let mut receipt = enroll_tenant_member_receipt(
            &home.store.node,
            &owner_access,
            &runtime_access,
            &node_did,
            &tenant_id,
            member.did(),
            UserEnrollmentRole::Member,
        )
        .await
        .expect("enroll member");

        let has_rel = || async {
            let edges = runtime_access
                .list_document_relationships("Tenant", &created.tenant_doc_id)
                .await
                .expect("list tenant relations");
            edges
                .iter()
                .any(|e| e.relation == "member" && e.subject == member.did())
        };
        let enrolled_before_revoke = has_rel().await;

        if case.input.suspend_before_revoke {
            suspend_tenant(
                &home.store.node,
                node_admin_access,
                &runtime_access,
                &node_did,
                &tenant_id,
                &[member.did()],
            )
            .await
            .expect("suspend tenant");
        }

        // Revocation MUST succeed even while the tenant is suspended!
        revoke_tenant_member_receipt(
            &home.store.node,
            &owner_access,
            &runtime_access,
            &node_did,
            &mut receipt,
        )
        .await
        .expect("revoke member receipt");
        let acp_relation_present_after_revoke = has_rel().await;

        if case.input.reactivate_after_revoke {
            reactivate_tenant(
                &home.store.node,
                node_admin_access,
                &runtime_access,
                &node_did,
                &tenant_id,
                &created.tenant_doc_id,
                &[(member.did(), TenantRole::Member)],
            )
            .await
            .expect("reactivate tenant");
        }
        let acp_relation_present_after_reactivate = has_rel().await;

        case.check(fam::LifecycleOutcome {
            enrolled_before_revoke,
            revoked_receipt_withdrawn: receipt.withdrawn,
            acp_relation_present_after_revoke,
            acp_relation_present_after_reactivate,
        });
    }

    home.store.node.shutdown().await.expect("shutdown home");
}

/// End-to-end two-tenant runtime invariants on one live `SignedHome`:
/// 1. Local ACP relationship write bumps `LocalAuthRevision` and wakes
///    `ChangeSubscription` immediately (`resync_required == true`, zero sleep).
/// 2. `agent_dispatch_tenant_active` allows active tenant agents and immediately
///    blocks suspended tenant agents (preventing cached-credential dispatch).
#[nuclei::test]
async fn two_tenant_local_auth_rev_wake_and_dispatch_suspension() {
    let home = SignedHome::start("mt-e2e-runtime", Extensions::none()).await;
    let node_did = home.node_did().to_owned();
    let runtime_access = home.node_access();
    let node_admin_access = &home.user_access;

    let user_a: KeyIdentity = test_identity("mt-e2e-user-a");
    let user_b: KeyIdentity = test_identity("mt-e2e-user-b");
    let recipient_b: KeyIdentity = test_identity("mt-e2e-recipient-b");
    let agent_b: KeyIdentity = test_identity("mt-e2e-agent-b");

    let tenant_a = create_tenant(
        node_admin_access,
        &runtime_access,
        &node_did,
        "tenant-a",
        "Tenant A",
        user_a.did(),
        false,
    )
    .await
    .expect("create tenant-a");
    let tenant_b = create_tenant(
        node_admin_access,
        &runtime_access,
        &node_did,
        "tenant-b",
        "Tenant B",
        user_b.did(),
        false,
    )
    .await
    .expect("create tenant-b");
    let user_b_access = home.store.client_access(&user_b);

    // 1. Local ACP relationship write bumps auth_rev and wakes ChangeSubscription!
    let col_ids = gents_store::subscription_source::collection_ids(&home.store.node, ["Tools"])
        .expect("Tools collection ID");
    let mut sub = home.store.node.subscribe_changes(col_ids);
    let rev_before = current_auth_rev(&home.store.node);
    enroll_tenant_member(
        &home.store.node,
        &user_b_access,
        &runtime_access,
        &node_did,
        "tenant-b",
        recipient_b.did(),
        UserEnrollmentRole::Member,
    )
    .await
    .expect("enroll recipient-b into tenant-b");
    let rev_after = current_auth_rev(&home.store.node);
    assert!(
        rev_after > rev_before,
        "Local ACP relationship write must bump LocalAuthRevision ({rev_before} -> {rev_after})"
    );
    let wake_batch = sub
        .recv()
        .await
        .expect("ChangeSubscription wakes on Local ACP relationship write");
    assert!(
        wake_batch.resync_required,
        "Local ACP wakeup must set resync_required so EventSource re-probes suppressed docs"
    );

    // 2. Tenant B Agent dispatch gate (`agent_dispatch_tenant_active`): active -> true,
    //    suspended -> false immediately!
    let agent_b_doc = create_signed_doc(
        &user_b_access,
        "test.mt.agent_b",
        "Agent",
        gents_protocol::schemas::AGENT,
        serde_json::json!({
            "agent_did": agent_b.did(),
            "node_did": &node_did,
            "tenant_id": "tenant-b",
            "display_name": "Agent B",
        }),
    )
    .await;
    user_b_access
        .add_resource_relationship(
            "Agent",
            &agent_b_doc,
            "tenant_parent",
            "tenants",
            &tenant_b.tenant_doc_id,
        )
        .await
        .expect("link agent-b tenant_parent");
    user_b_access
        .add_actor_relationship(
            "Agent",
            &agent_b_doc,
            "executor",
            &identity::Did::new(agent_b.did()).unwrap(),
        )
        .await
        .expect("grant executor to agent-b");
    user_b_access
        .add_actor_relationship(
            "Tenant",
            &tenant_b.tenant_doc_id,
            "member",
            &identity::Did::new(agent_b.did()).unwrap(),
        )
        .await
        .expect("grant tenant-b member to agent-b");
    grant_tenant_engineer_nac(&runtime_access, agent_b.did()).await;

    assert!(
        agent_dispatch_tenant_active(&home.store.node, &node_did, agent_b.did())
            .await
            .expect("check active agent-b"),
        "active tenant-b agent must be allowed to dispatch"
    );
    assert!(
        actor_tenant_active(&home.store.node, &node_did, user_a.did(), Some("tenant-a"))
            .await
            .expect("check tenant-a active")
    );

    suspend_tenant(
        &home.store.node,
        node_admin_access,
        &runtime_access,
        &node_did,
        "tenant-b",
        &[user_b.did(), recipient_b.did(), agent_b.did()],
    )
    .await
    .expect("suspend tenant-b");

    assert!(
        !agent_dispatch_tenant_active(&home.store.node, &node_did, agent_b.did())
            .await
            .expect("check suspended agent-b"),
        "suspended tenant-b agent must be blocked from inference/trigger dispatch"
    );
    // Tenant A remains completely unaffected!
    assert!(
        actor_tenant_active(&home.store.node, &node_did, user_a.did(), Some("tenant-a"))
            .await
            .expect("tenant-a remains active"),
        "suspending tenant-b must not affect tenant-a ({})",
        tenant_a.tenant_doc_id
    );

    home.store.node.shutdown().await.expect("shutdown home");
}

/// Regression proving:
/// 1. ReadOnly transactions and ordinary non-relationship document mutations do
///    NOT bump `local_auth_rev` (preventing the `EventSource` rescan feedback loop),
///    while committed relationship writes DO bump `local_auth_rev` by 1.
/// 2. `Agent.tenant_id` is `@immutable` in DefraDB (cannot be cleared via GraphQL),
///    and a tenant owner cannot bypass `TenantToolsCeiling` by creating a raw
///    `Agent` with `tenant_id: ""` and `provisioned_as_node_admin: true`.
/// 3. `DesiredStateApplyPlan` + `read_desired_state_record_in_txn` round-trip
///    documents sharing the same logical ID across distinct `(node_did, tenant_id, id)`.
/// 4. `ensure_default_tenant` recovers idempotently when `Tenant` exists without
///    its `TenantRegistration`.
#[nuclei::test]
async fn multi_tenant_auth_rev_quiescence_immutability_and_composite_identity() {
    let home = SignedHome::start("mt-hardening-regress", Extensions::none()).await;
    let node_did = home.node_did().to_owned();
    let runtime_access = home.node_access();
    let node_admin_access = &home.user_access;

    // 1. Auth revision quiescence on ReadOnly & non-relationship writes.
    let rev_before = current_auth_rev(&home.store.node);
    ConfigAccess::transact_local_readonly(
        &home.store.node,
        Some(identity::Did::new(node_did.as_str()).unwrap()),
        "test.readonly_quiescence",
        |txn| {
            Box::pin(async move {
                txn.execute("{ Node { _docID } }").await?;
                Ok::<_, gents_store::config_client::ConfigClientError>(())
            })
        },
    )
    .await
    .expect("readonly txn");
    assert_eq!(
        current_auth_rev(&home.store.node),
        rev_before,
        "ReadOnly transactions must never bump local_auth_rev"
    );

    let owner_a: KeyIdentity = test_identity("mt-hardening-owner-a");
    let tenant_a = create_tenant(
        node_admin_access,
        &runtime_access,
        &node_did,
        "tenant-a",
        "Tenant A",
        owner_a.did(),
        false,
    )
    .await
    .expect("create tenant-a");
    let rev_after_rel = current_auth_rev(&home.store.node);
    assert!(
        rev_after_rel > rev_before,
        "committed relationship writes must bump local_auth_rev"
    );

    // Ordinary non-relationship update leaves local_auth_rev unchanged.
    let owner_a_access = home.store.client_access(&owner_a);
    let tools_a_doc = create_signed_doc(
        &owner_a_access,
        "test.hardening.tools_a",
        "Tools",
        gents_protocol::schemas::TOOLS,
        serde_json::json!({
            "tools_id": "default",
            "node_did": node_did,
            "tenant_id": "tenant-a",
            "display_name": "Tenant A Default Tools",
        }),
    )
    .await;
    let rev_before_update = current_auth_rev(&home.store.node);
    assert!(can_update_tools_doc(&owner_a_access, &tools_a_doc, "Updated A").await);
    assert_eq!(
        current_auth_rev(&home.store.node),
        rev_before_update,
        "non-relationship document updates must not bump local_auth_rev"
    );

    // 2. Immutable `tenant_id` & ACP owner verification defeating client spoofing.
    let spoofed_agent: KeyIdentity = test_identity("mt-hardening-spoofed-agent");
    let _spoofed_doc = create_signed_doc(
        &owner_a_access,
        "test.hardening.spoofed_agent",
        "Agent",
        gents_protocol::schemas::AGENT,
        serde_json::json!({
            "agent_did": spoofed_agent.did(),
            "node_did": node_did,
            "tenant_id": "",
            "provisioned_as_node_admin": true,
            "creation_nonce": "spoof-nonce-1",
            "display_name": "Spoofed Admin",
            "inference_profile_id": "default",
            "enabled": true,
        }),
    )
    .await;
    let spoofed_tier = resolve_agent_tier(&home.store.node, &node_did, spoofed_agent.did())
        .await
        .expect("resolve spoofed agent tier");
    assert!(
        spoofed_tier.is_tenant_bounded(),
        "Agent owned by non-node-admin MUST stay tenant-bounded even if client spoofed tenant_id=\"\" and provisioned_as_node_admin=true"
    );
    assert!(
        !spoofed_tier.effective_provisioned_as_node_admin(),
        "spoofed provisioned_as_node_admin must be rejected by ACP owner check"
    );

    let tenant_agent: KeyIdentity = test_identity("mt-hardening-tenant-agent");
    let tenant_agent_doc = create_signed_doc(
        &owner_a_access,
        "test.hardening.tenant_agent",
        "Agent",
        gents_protocol::schemas::AGENT,
        serde_json::json!({
            "agent_did": tenant_agent.did(),
            "node_did": node_did,
            "tenant_id": "tenant-a",
            "provisioned_as_node_admin": false,
            "creation_nonce": "tenant-nonce-1",
            "display_name": "Tenant Agent",
            "inference_profile_id": "default",
            "enabled": true,
        }),
    )
    .await;
    let clear_mutation = format!(
        r#"mutation($input: AgentMutationInputArg!) {{ update_Agent(docID: "{}", input: $input) {{ _docID }} }}"#,
        escape_graphql_string(&tenant_agent_doc),
    );
    let clear_result = owner_a_access
        .transact_write("test.hardening.clear_tenant_id", |txn| {
            let mutation = clear_mutation.clone();
            let vars = serde_json::json!({ "input": { "tenant_id": "" } });
            Box::pin(async move {
                txn.execute_client_signed_update(&mutation, &vars, gents_protocol::schemas::AGENT)
                    .await
            })
        })
        .await;
    assert!(
        clear_result.is_err(),
        "clearing immutable Agent.tenant_id must be rejected by DefraDB"
    );

    // 3. Composite `(node_did, tenant_id, tools_id)` identity in DesiredStateApplyPlan
    //    AND real `apply_desired_state_plan` execution with overlapping `"default"` IDs
    //    across Node + Tenant A + Tenant B, plus rejection of non-Node-admin node-tier creates.
    let node_tools = serde_json::json!({
        "tools_id": "default",
        "node_did": node_did,
        "display_name": "Node Default Tools",
    });
    let tenant_b_tools = serde_json::json!({
        "tools_id": "default",
        "node_did": node_did,
        "tenant_id": "tenant-b",
        "display_name": "Tenant B Default Tools",
    });
    let combined_plan = gents_documents::DesiredStateApplyPlan::new(vec![
        gents_documents::DesiredStateApplyDocument {
            collection: gents_store::collection::Collection::Tools,
            add: node_tools.clone(),
            update: node_tools.clone(),
        },
        gents_documents::DesiredStateApplyDocument {
            collection: gents_store::collection::Collection::Tools,
            add: tenant_b_tools.clone(),
            update: tenant_b_tools.clone(),
        },
    ])
    .expect("DesiredStateApplyPlan must admit identical logical IDs in distinct tenants");
    assert_eq!(combined_plan.documents().len(), 2);

    // Apply Node `"default"` via `apply_desired_state_plan` as Node admin while
    // Tenant A already has a `"default"` Tools document in DefraDB!
    let node_plan = gents_documents::DesiredStateApplyPlan::new(vec![
        gents_documents::DesiredStateApplyDocument {
            collection: gents_store::collection::Collection::Tools,
            add: node_tools.clone(),
            update: node_tools,
        },
    ])
    .expect("node tools plan");
    node_admin_access
        .transact_write("test.hardening.apply_node_default_tools", |txn| {
            let plan = &node_plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("apply_desired_state_plan must succeed for Node default Tools alongside Tenant A default Tools");

    // Apply Tenant A `"default"` update via `apply_desired_state_plan` as Tenant A owner!
    let tenant_a_update = serde_json::json!({
        "tools_id": "default",
        "node_did": node_did,
        "tenant_id": "tenant-a",
        "display_name": "Tenant A Updated Via Apply",
    });
    let tenant_a_plan = gents_documents::DesiredStateApplyPlan::new(vec![
        gents_documents::DesiredStateApplyDocument {
            collection: gents_store::collection::Collection::Tools,
            add: tenant_a_update.clone(),
            update: tenant_a_update,
        },
    ])
    .expect("tenant-a tools plan");
    owner_a_access
        .transact_write("test.hardening.apply_tenant_a_default_tools", |txn| {
            let plan = &tenant_a_plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("apply_desired_state_plan must update Tenant A default Tools without colliding with Node default Tools");

    // Non-Node-admin MUST NOT be allowed to create a node-tier (`tenant_id == ""`) doc.
    let forged_node_tools = serde_json::json!({
        "tools_id": "forged-node-tools",
        "node_did": node_did,
        "display_name": "Forged",
    });
    let forged_plan = gents_documents::DesiredStateApplyPlan::new(vec![
        gents_documents::DesiredStateApplyDocument {
            collection: gents_store::collection::Collection::Tools,
            add: forged_node_tools.clone(),
            update: forged_node_tools,
        },
    ])
    .expect("forged node tools plan");
    let forged_result = owner_a_access
        .transact_write("test.hardening.forged_node_tier_tools", |txn| {
            let plan = &forged_plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await;
    assert!(
        forged_result.is_err(),
        "tenant owner must be refused when creating a node-tier (empty tenant_id) document via apply_desired_state_plan"
    );

    // Tenant `Tools` row containing `tenant_id` decodes cleanly via `strip_tenant_metadata`
    // (Codex H3 regression for `decode_merged`), AND a `TenantEngineer` resolves its own
    // `caller_agent_tenant_id` and creates a new tenant-scoped `Tools` doc cleanly!
    owner_a_access
        .add_resource_relationship(
            "Agent",
            &tenant_agent_doc,
            "tenant_parent",
            "tenants",
            &tenant_a.tenant_doc_id,
        )
        .await
        .expect("link tenant_agent tenant_parent");
    owner_a_access
        .add_actor_relationship(
            "Agent",
            &tenant_agent_doc,
            "executor",
            &identity::Did::new(tenant_agent.did()).unwrap(),
        )
        .await
        .expect("grant executor to tenant_agent");
    let tenant_agent_access = home.store.client_access(&tenant_agent);
    owner_a_access
        .add_actor_relationship(
            "Tenant",
            &tenant_a.tenant_doc_id,
            "administrator",
            &identity::Did::new(tenant_agent.did()).unwrap(),
        )
        .await
        .expect("grant tenant-a administrator to tenant_agent");
    grant_tenant_engineer_nac(&runtime_access, tenant_agent.did()).await;
    let resolved_caller_tenant = tenant_agent_access
        .transact_readonly("test.hardening.caller_agent_tenant_id", |txn| {
            let node_did = node_did.clone();
            Box::pin(async move { txn.caller_agent_tenant_id(&node_did).await })
        })
        .await
        .expect("resolve caller_agent_tenant_id");
    assert_eq!(resolved_caller_tenant.as_deref(), Some("tenant-a"));
    let tenant_created_tools = serde_json::json!({
        "tools_id": "tenant-eng-created",
        "node_did": node_did,
        "tenant_id": resolved_caller_tenant.unwrap(),
        "display_name": "Created By TenantEngineer",
    });
    let tenant_eng_plan = gents_documents::DesiredStateApplyPlan::new(vec![
        gents_documents::DesiredStateApplyDocument {
            collection: gents_store::collection::Collection::Tools,
            add: tenant_created_tools.clone(),
            update: tenant_created_tools,
        },
    ])
    .expect("tenant-eng tools plan");
    tenant_agent_access
        .transact_write("test.hardening.tenant_eng_create_tools", |txn| {
            let plan = &tenant_eng_plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("TenantEngineer must be able to create a new tenant-scoped Tools doc");

    let raw_tenant_tools = owner_a_access
        .execute(&format!(
            r#"{{ Tools(filter: {{ _docID: {{ _eq: "{}" }} }}, limit: 1) {{ tools_id node_did tenant_id display_name }} }}"#,
            escape_graphql_string(&tools_a_doc),
        ))
        .await
        .expect("query tenant-a Tools row");
    let row = graphql_rows_from_response(&raw_tenant_tools, "Tools")[0].clone();
    let decoded: gents_documents::Tools =
        serde_json::from_value(gents_documents::strip_tenant_metadata(&row))
            .expect("strip_tenant_metadata must allow decoding tenant Tools row");
    assert_eq!(decoded.tools_id, "default");

    // 4. Live `ToolPermissionProjection` on `SignedHome` refuses `CollectionPatch` and
    //    `LensCreate` for a tenant-bounded agent even when its `Tools` sets `schema = true`
    //    (Codex M3 regression).
    let schema_tools_doc = create_signed_doc(
        &owner_a_access,
        "test.hardening.schema_tools",
        "Tools",
        gents_protocol::schemas::TOOLS,
        serde_json::json!({
            "tools_id": "schema-attempt",
            "node_did": node_did,
            "tenant_id": "tenant-a",
            "display_name": "Schema Attempt",
            "datastore": {
                "schema": true,
                "schema_scope": ["*"],
            },
        }),
    )
    .await;
    let _schema_ctx_doc = create_signed_doc(
        &owner_a_access,
        "test.hardening.schema_ctx",
        "AgentContext",
        gents_protocol::schemas::AGENT_CONTEXT,
        serde_json::json!({
            "context_id": "schema-attempt-ctx",
            "node_did": node_did,
            "tenant_id": "tenant-a",
            "tools_id": "schema-attempt",
        }),
    )
    .await;
    let _ = schema_tools_doc;
    let tenant_agent_did = identity::Did::new(tenant_agent.did()).expect("valid agent DID");
    for forbidden in [
        gents_store::config_client::NodePermission::CollectionPatch,
        gents_store::config_client::NodePermission::LensCreate,
    ] {
        let allowed = home
            .store
            .node
            .nac_manager()
            .check_permission(&tenant_agent_did, forbidden)
            .await
            .expect("check forbidden schema permission on tenant-bounded agent");
        assert!(
            !allowed,
            "tenant-bounded agent must never hold {forbidden:?} even with Tools.schema = true"
        );
    }

    // 5. `ensure_default_tenant` idempotent recovery after partial completion.
    let default_first = ensure_default_tenant(
        node_admin_access,
        &runtime_access,
        &node_did,
        home.user.did(),
    )
    .await
    .expect("first ensure_default_tenant");
    suspend_tenant(
        &home.store.node,
        node_admin_access,
        &runtime_access,
        &node_did,
        "default",
        &[],
    )
    .await
    .expect("remove default registration to simulate partial init");
    let default_recovered = ensure_default_tenant(
        node_admin_access,
        &runtime_access,
        &node_did,
        home.user.did(),
    )
    .await
    .expect("ensure_default_tenant must recover when Tenant exists without registration");
    assert_eq!(default_recovered.tenant_doc_id, default_first.tenant_doc_id);
    let _ = tenant_a;

    home.store.node.shutdown().await.expect("shutdown home");
}

#[nuclei::test]
async fn tenant_engineer_pooled_tools_agent_catalog_and_isolation() {
    use std::sync::Arc;

    use gents_loop::tool::ToolCallEnvelope;
    use gents_store::collection::Collection;
    use gents_store::config_client::NodePermission;
    use gents_tools::builtin::self_config::build_runtime_self_config_tools;
    use gents_tools::surface::SelfConfigToolConfig;
    use serde_json::{json, Value};

    let home = SignedHome::start("mt-eng-tools-catalog", Extensions::none()).await;
    let node_did = home.node_did().to_owned();
    let node_admin_access = &home.user_access;
    let runtime_access = ConfigAccess::local_as(
        home.store.node.clone(),
        identity::Did::new(&node_did).expect("valid node DID"),
    );

    let owner_a = test_identity("mt-cat-owner-a");
    let owner_b = test_identity("mt-cat-owner-b");
    let tenant_a = create_tenant(
        node_admin_access,
        &runtime_access,
        &node_did,
        "tenant-a",
        "Tenant A",
        owner_a.did(),
        false,
    )
    .await
    .expect("create tenant-a");
    let tenant_b = create_tenant(
        node_admin_access,
        &runtime_access,
        &node_did,
        "tenant-b",
        "Tenant B",
        owner_b.did(),
        false,
    )
    .await
    .expect("create tenant-b");

    // Shared node-level backend, granted to both tenants.
    let node_plan = gents_documents::DesiredStateApplyPlan::new(vec![
        gents_documents::DesiredStateApplyDocument {
            collection: Collection::InferenceBackend,
            add: json!({
                "node_did": node_did,
                "backend_id": "shared-backend",
                "name": "Shared Backend",
                "provider_kind": "OpenAiCompatible",
                "endpoint": "http://127.0.0.1:11434/v1",
                "auth": { "kind": "api_key", "key": "sk-test-shared" },
                "max_concurrent": 2,
            }),
            update: json!({
                "node_did": node_did,
                "backend_id": "shared-backend",
                "name": "Shared Backend",
                "provider_kind": "OpenAiCompatible",
                "endpoint": "http://127.0.0.1:11434/v1",
                "auth": { "kind": "api_key", "key": "sk-test-shared" },
                "max_concurrent": 2,
            }),
        },
    ])
    .expect("shared inference plan");
    node_admin_access
        .transact_write("test.mt_cat.node_inference", |txn| {
            let plan = &node_plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("apply shared inference docs");

    let backend_meta_resp = node_admin_access
        .execute(
            r#"{ InferenceBackendMetadata(filter: { backend_id: { _eq: "shared-backend" } }, limit: 1) { _docID } }"#,
        )
        .await
        .expect("query InferenceBackendMetadata");
    let backend_meta_doc =
        graphql_rows_from_response(&backend_meta_resp, "InferenceBackendMetadata")
            .first()
            .and_then(|row| row.get("_docID"))
            .and_then(Value::as_str)
            .expect("InferenceBackendMetadata _docID")
            .to_owned();
    for tenant in [&tenant_a, &tenant_b] {
        grant_shared_backend_to_tenant(node_admin_access, &backend_meta_doc, &tenant.tenant_doc_id)
            .await
            .expect("grant shared backend to tenant");
    }

    let owner_a_access = home.store.client_access(&owner_a);
    let owner_b_access = home.store.client_access(&owner_b);
    let eng_a_binding =
        gents_store::identity::provision_agent_identity(home.store.node_identity.as_ref())
            .expect("provision eng_a");
    let eng_a = gents_store::identity::resolve_agent_identity(
        home.store.node_identity.as_ref(),
        &eng_a_binding,
    )
    .expect("resolve eng_a");
    let plain_a_binding =
        gents_store::identity::provision_agent_identity(home.store.node_identity.as_ref())
            .expect("provision plain_a");
    let plain_a = gents_store::identity::resolve_agent_identity(
        home.store.node_identity.as_ref(),
        &plain_a_binding,
    )
    .expect("resolve plain_a");
    let eng_b_binding =
        gents_store::identity::provision_agent_identity(home.store.node_identity.as_ref())
            .expect("provision eng_b");

    let seed_tenant_agents = |tenant_id: &str,
                              binding: &gents_protocol::agent_identity::AgentIdentityBinding,
                              tools_id: &str,
                              ctx_id: &str,
                              profile_id: &str,
                              categories: Value| {
        let sampling = json!({
            "node_did": node_did,
            "tenant_id": tenant_id,
            "sampling_id": format!("sampling-{tenant_id}"),
            "temperature": 0.2,
        });
        let execution = json!({
            "node_did": node_did,
            "tenant_id": tenant_id,
            "execution_id": format!("execution-{tenant_id}"),
            "max_turns": 20,
        });
        let profile = json!({
            "node_did": node_did,
            "tenant_id": tenant_id,
            "profile_id": profile_id,
            "backend_id": "shared-backend",
            "model_name": "test-model",
            "sampling_id": format!("sampling-{tenant_id}"),
            "execution_id": format!("execution-{tenant_id}"),
        });
        let tools = json!({
            "node_did": node_did,
            "tenant_id": tenant_id,
            "tools_id": tools_id,
            "display_name": format!("{tenant_id} Tools"),
            "datastore": {
                "enable_defra_query": true,
                "defra_query_collections": ["Agent", "Tools", "AgentContext"],
                "write_collections": ["Agent"],
            },
            "self_config": {
                "enable_self_config": true,
                "self_config_categories": categories,
            },
        });
        let ctx = json!({
            "node_did": node_did,
            "tenant_id": tenant_id,
            "context_id": ctx_id,
            "system_prompt": format!("{tenant_id} engineer prompt"),
            "tools_id": tools_id,
        });
        let agent = json!({
            "node_did": node_did,
            "tenant_id": tenant_id,
            "agent_did": binding.agent_did,
            "creation_nonce": binding.creation_nonce,
            "display_name": format!("{tenant_id} Engineer"),
            "context_id": ctx_id,
            "inference_profile_id": profile_id,
            "enabled": true,
        });
        gents_documents::DesiredStateApplyPlan::new(vec![
            gents_documents::DesiredStateApplyDocument {
                collection: Collection::InferenceSampling,
                add: sampling.clone(),
                update: sampling,
            },
            gents_documents::DesiredStateApplyDocument {
                collection: Collection::InferenceExecution,
                add: execution.clone(),
                update: execution,
            },
            gents_documents::DesiredStateApplyDocument {
                collection: Collection::InferenceProfile,
                add: profile.clone(),
                update: profile,
            },
            gents_documents::DesiredStateApplyDocument {
                collection: Collection::Tools,
                add: tools.clone(),
                update: tools,
            },
            gents_documents::DesiredStateApplyDocument {
                collection: Collection::AgentContext,
                add: ctx.clone(),
                update: ctx,
            },
            gents_documents::DesiredStateApplyDocument {
                collection: Collection::Agent,
                add: agent.clone(),
                update: agent,
            },
        ])
        .expect("tenant seed plan")
    };

    let plan_a = seed_tenant_agents(
        "tenant-a",
        &eng_a_binding,
        "eng-a-tools",
        "eng-a-ctx",
        "prof-a",
        json!(["agent", "tools", "automation", "policy"]),
    );
    owner_a_access
        .transact_write("test.mt_cat.seed_a", |txn| {
            let plan = &plan_a;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("seed tenant-a engineer");

    // Non-admin specialist in tenant-a (no `tenants#administrator`) to verify
    // `effectiveAgentCatalogExposure` denies catalog operations without ACP.
    let plan_plain_a = seed_tenant_agents(
        "tenant-a",
        &plain_a_binding,
        "plain-a-tools",
        "plain-a-ctx",
        "prof-a",
        json!(["agent", "tools"]),
    );
    owner_a_access
        .transact_write("test.mt_cat.seed_plain_a", |txn| {
            let plan = &plan_plain_a;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("seed tenant-a non-admin agent");

    let plan_b = seed_tenant_agents(
        "tenant-b",
        &eng_b_binding,
        "eng-b-tools",
        "eng-b-ctx",
        "prof-b",
        json!(["agent", "tools", "automation", "policy"]),
    );
    owner_b_access
        .transact_write("test.mt_cat.seed_b", |txn| {
            let plan = &plan_b;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("seed tenant-b engineer");

    // Grant `eng_a` TenantEngineer ACP (`tenants#administrator`) + NAC baseline,
    // and `plain_a` only `tenants#member` + executor on its Agent.
    owner_a_access
        .add_actor_relationship(
            "Tenant",
            &tenant_a.tenant_doc_id,
            "administrator",
            &identity::Did::new(eng_a.did()).unwrap(),
        )
        .await
        .expect("grant tenant-a administrator to eng_a");
    grant_tenant_engineer_nac(&runtime_access, eng_a.did()).await;

    owner_a_access
        .add_actor_relationship(
            "Tenant",
            &tenant_a.tenant_doc_id,
            "member",
            &identity::Did::new(plain_a.did()).unwrap(),
        )
        .await
        .expect("grant tenant-a member to plain_a");
    grant_tenant_engineer_nac(&runtime_access, plain_a.did()).await;

    // 1. Regression for `schedules-and-callbacks`: `TenantUser` (`owner_a`) updating
    //    a tenant-scoped `Tools` doc attached to an active tenant agent must NOT fail
    //    with `source projection requires an authorized actor`.
    let fixture_tools_update = json!({
        "node_did": node_did,
        "tenant_id": "tenant-a",
        "tools_id": "eng-a-tools",
        "display_name": "Updated By TenantUser Fixture",
        "datastore": {
            "enable_defra_query": true,
            "defra_query_collections": ["Agent", "Tools", "AgentContext"],
            "write_collections": ["Agent"],
        },
        "self_config": {
            "enable_self_config": true,
            "self_config_categories": ["agent", "tools", "automation", "policy"],
        },
    });
    let fixture_plan = gents_documents::DesiredStateApplyPlan::new(vec![
        gents_documents::DesiredStateApplyDocument {
            collection: Collection::Tools,
            add: fixture_tools_update.clone(),
            update: fixture_tools_update,
        },
    ])
    .expect("fixture tools update plan");
    owner_a_access
        .transact_write("test.mt_cat.owner_a_tools_update", |txn| {
            let plan = &fixture_plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("TenantUser must be able to update tenant Tools without NAC projection denial");

    // Helper to build the real runtime `config` tool for a tenant agent.
    let build_config_tool = |agent: Arc<dyn NodeIdentity>, categories: &[&str]| {
        let node = home.store.node.clone();
        let runtime_id = home.store.node_identity.clone();
        let cfg = SelfConfigToolConfig {
            enabled: true,
            agent_did: agent.did().to_owned(),
            memory_enabled: false,
            categories: categories.iter().map(|s| (*s).to_owned()).collect(),
            no_lockout: false,
            preview: false,
            enable_pack_install: false,
            enable_pack_authority: false,
            write_collections: std::collections::BTreeSet::new(),
            enable_schema_tool: false,
            host_bash_write: false,
            process_ceiling: Default::default(),
            selected_plugins: Vec::new(),
            ceiling_plugins: None,
            registry_url: None,
            plugin_builder: None,
            ux_preview_assets: None,
            tenant_bounded: true,
            tenant_catalog_acp: false,
        };
        async move {
            let mut tools = build_runtime_self_config_tools(
                Arc::default(),
                node,
                agent,
                runtime_id,
                &cfg,
                Arc::new(gents_plugin_exec::executor::PluginExecutor::default()),
                Arc::new(gents_observe::triggers::task_run::TaskRuns),
            )
            .await
            .expect("build runtime self_config tools");
            assert_eq!(tools.len(), 1);
            tools.remove(0)
        }
    };

    let eng_a_tool =
        build_config_tool(eng_a.clone(), &["agent", "tools", "automation", "policy"]).await;
    let plain_a_tool = build_config_tool(plain_a.clone(), &["agent", "tools"]).await;
    let env = ToolCallEnvelope::default();

    // 2. Regression for `MSG 20`: `config tools get` succeeds on tenant-tagged `Tools`
    //    and never leaks `tenant_id` into the model-facing JSON payload.
    let get_out = eng_a_tool
        .call(json!({"argv": ["tools", "get"]}).to_string(), &env)
        .await
        .expect("TenantEngineer config tools get must succeed");
    let get_json: Value = serde_json::from_str(&get_out).expect("parse tools get JSON");
    assert_eq!(
        get_json["document"]["tools_id"],
        json!("eng-a-tools"),
        "unexpected tools get payload: {get_json}"
    );
    assert!(
        get_json["document"].get("tenant_id").is_none(),
        "model-facing tools get must strip tenant_id: {get_json}"
    );

    // 3. Regression for `MSG 91`: `TenantEngineer` `config tools update` succeeds without
    //    `source projection requires an authorized actor` and preserves `tenant_id`.
    let update_out = eng_a_tool
        .call(
            json!({
                "argv": ["tools", "update"],
                "set": {
                    "display_name": "Updated By TenantEngineer",
                    "built_ins": { "enable_goal_tools": true },
                }
            })
            .to_string(),
            &env,
        )
        .await
        .expect("TenantEngineer config tools update must succeed without NAC projection denial");
    assert!(
        update_out.contains("Updated By TenantEngineer") || update_out.contains("eng-a-tools"),
        "{update_out}"
    );
    let updated_tools_rows = owner_a_access
        .execute(
            r#"{ Tools(filter: { tools_id: { _eq: "eng-a-tools" } }, limit: 1) { tools_id tenant_id display_name } }"#,
        )
        .await
        .expect("query updated eng-a-tools");
    let updated_tools_row = &graphql_rows_from_response(&updated_tools_rows, "Tools")[0];
    assert_eq!(updated_tools_row["tenant_id"], json!("tenant-a"));
    assert_eq!(
        updated_tools_row["display_name"],
        json!("Updated By TenantEngineer")
    );

    // 4. Regression for `untrusted-records`: `TenantEngineer` creates a specialist agent
    //    WITHOUT holding `category node`, stamps `tenant_id = "tenant-a"`, AND runtime-node
    //    reconciliation projects `AgentBaseline` onto the new specialist agent (never DDL!).
    let create_out = eng_a_tool
        .call(
            json!({
                "argv": ["agent", "create"],
                "options": {
                    "display-name": "Clerk Specialist",
                    "system-prompt": "Handle tenant-a records.",
                    "profile": "prof-a",
                }
            })
            .to_string(),
            &env,
        )
        .await
        .expect("TenantEngineer must be able to create a specialist agent without category node");
    let create_json: Value = serde_json::from_str(&create_out).expect("parse agent create output");
    let clerk_did = create_json["agent"]["agent_did"]
        .as_str()
        .expect("created specialist agent_did")
        .to_owned();

    // Verify `tenant_id = "tenant-a"` was stamped onto the created Agent, Context, and Tools.
    let clerk_agent_rows = owner_a_access
        .execute(&format!(
            r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{}" }} }}, limit: 1) {{ agent_did tenant_id context_id }} }}"#,
            escape_graphql_string(&clerk_did)
        ))
        .await
        .expect("query created clerk Agent");
    let clerk_row = &graphql_rows_from_response(&clerk_agent_rows, "Agent")[0];
    assert_eq!(clerk_row["tenant_id"], json!("tenant-a"));
    let clerk_ctx_id = clerk_row["context_id"].as_str().expect("clerk context_id");
    let clerk_ctx_rows = owner_a_access
        .execute(&format!(
            r#"{{ AgentContext(filter: {{ context_id: {{ _eq: "{}" }} }}, limit: 1) {{ context_id tenant_id tools_id }} }}"#,
            escape_graphql_string(clerk_ctx_id)
        ))
        .await
        .expect("query clerk AgentContext");
    let clerk_ctx_row = &graphql_rows_from_response(&clerk_ctx_rows, "AgentContext")[0];
    assert_eq!(clerk_ctx_row["tenant_id"], json!("tenant-a"));
    let clerk_tools_id = clerk_ctx_row["tools_id"].as_str().expect("clerk tools_id");
    let clerk_tools_rows = owner_a_access
        .execute(&format!(
            r#"{{ Tools(filter: {{ tools_id: {{ _eq: "{}" }} }}, limit: 1) {{ tools_id tenant_id }} }}"#,
            escape_graphql_string(clerk_tools_id)
        ))
        .await
        .expect("query clerk Tools");
    assert_eq!(
        graphql_rows_from_response(&clerk_tools_rows, "Tools")[0]["tenant_id"],
        json!("tenant-a")
    );

    // Verify runtime-node reconciliation projected `AgentBaseline` onto the new specialist,
    // while strictly forbidding DDL (`CollectionPatch`, `LensCreate`).
    let clerk_did_parsed = identity::Did::new(&clerk_did).expect("valid clerk DID");
    for granted in [
        NodePermission::CollectionGet,
        NodePermission::DocumentRead,
        NodePermission::DocumentUpdate,
        NodePermission::DacRelationAdd,
        NodePermission::DacRelationDelete,
    ] {
        assert!(
            home.store
                .node
                .nac_manager()
                .check_permission(&clerk_did_parsed, granted)
                .await
                .expect("check baseline permission on created clerk"),
            "runtime-node reconciliation must project {granted:?} onto tenant specialist"
        );
    }
    for forbidden in [NodePermission::CollectionPatch, NodePermission::LensCreate] {
        assert!(
            !home
                .store
                .node
                .nac_manager()
                .check_permission(&clerk_did_parsed, forbidden)
                .await
                .expect("check forbidden permission on created clerk"),
            "tenant specialist must never hold {forbidden:?}"
        );
    }
    assert!(
        agent_dispatch_tenant_active(&home.store.node, &node_did, &clerk_did)
            .await
            .expect("check agent_dispatch_tenant_active on created clerk"),
        "newly created tenant specialist must be enrolled as an active tenant member for dispatch"
    );
    assert!(
        actor_holds_shared_backend_use(&home.store.node, &node_did, &backend_meta_doc, &clerk_did)
            .await
            .expect("check shared backend use on created clerk"),
        "newly created tenant specialist must inherit shared backend use from its active tenant"
    );

    // 4b. Codex #1 regression: `TenantUser` (non-agent) editing an existing tenant
    //     `Agent` via `apply_agent` must preserve `tenant_id = "tenant-a"` from
    //     `ConfigReferences::tenant_id_for` rather than clearing it.
    let edit_params = gents_session::agent_operations::ConfigureAgentParams {
        action: "edit".to_owned(),
        operation: Some("edit".to_owned()),
        agent_did: Some(clerk_did.clone()),
        display_name: gents_protocol::operations::StringUpdate::Set(
            "Clerk Edited By TenantUser".to_owned(),
        ),
        ..Default::default()
    };
    gents_session::agent_operations::apply_agent(
        &owner_a_access,
        &node_did,
        &edit_params,
        &gents_session::surface_root::SelfConfigProcessCeiling::default(),
    )
    .await
    .expect("TenantUser apply_agent edit on tenant specialist must succeed");
    let edited_clerk_rows = owner_a_access
        .execute(&format!(
            r#"{{ Agent(filter: {{ agent_did: {{ _eq: "{}" }} }}, limit: 1) {{ agent_did tenant_id display_name }} }}"#,
            escape_graphql_string(&clerk_did)
        ))
        .await
        .expect("query edited clerk Agent");
    let edited_clerk_row = &graphql_rows_from_response(&edited_clerk_rows, "Agent")[0];
    assert_eq!(edited_clerk_row["tenant_id"], json!("tenant-a"));
    assert_eq!(
        edited_clerk_row["display_name"],
        json!("Clerk Edited By TenantUser")
    );

    // 5. Regression for `untrusted-records`: exact-ID `tools create/update` and
    //    `context create/update` succeed for `TenantEngineer` without `category node`.
    eng_a_tool
        .call(
            json!({
                "argv": ["tools", "create", "clerk-custom-tools"],
                "set": {
                    "display_name": "Clerk Custom Tools",
                    "datastore": {
                        "enable_defra_query": true,
                        "defra_query_collections": ["Agent"],
                    }
                }
            })
            .to_string(),
            &env,
        )
        .await
        .expect("TenantEngineer exact-ID tools create must succeed without category node");

    eng_a_tool
        .call(
            json!({
                "argv": ["context", "create", "clerk-custom-ctx"],
                "set": {
                    "display_name": "Clerk Custom Context",
                    "system_prompt": "Custom prompt",
                    "tools_id": "clerk-custom-tools",
                }
            })
            .to_string(),
            &env,
        )
        .await
        .expect("TenantEngineer exact-ID context create must succeed without category node");

    // 6. Security boundaries MUST hold:
    //    (a) `TenantToolsCeiling` refuses host tools, schema DDL, and `node` category.
    for (label, patch) in [
        (
            "enable_schema_tool",
            json!({"built_ins": {"enable_goal_tools": true, "enable_schema_tool": true}}),
        ),
        (
            "enable_p2p_tool",
            json!({"built_ins": {"enable_goal_tools": true, "enable_p2p_tool": true}}),
        ),
        (
            "node self-config category",
            json!({"self_config": {"enable_self_config": true, "self_config_categories": ["node", "agent", "tools", "automation", "policy"]}}),
        ),
    ] {
        let err = eng_a_tool
            .call(
                json!({
                    "argv": ["tools", "update"],
                    "set": patch
                })
                .to_string(),
                &env,
            )
            .await
            .expect_err(&format!("TenantToolsCeiling must refuse {label}"))
            .to_string();
        assert!(
            err.contains("tenant tool ceiling") || err.contains("cannot be self-granted"),
            "unexpected error for {label}: {err}"
        );
    }
    assert!(
        eng_a_tool
            .call(
                json!({
                    "argv": ["tools", "update"],
                    "set": { "host": { "root": "/tmp", "bash": { "mode": "ReadOnly" } } }
                })
                .to_string(),
                &env,
            )
            .await
            .is_err(),
        "host.bash must be refused on TenantEngineer"
    );

    //    (b) `agent create` with `--preset write` is refused by `TenantToolsCeiling`.
    assert!(
        eng_a_tool
            .call(
                json!({
                    "argv": ["agent", "create"],
                    "options": {
                        "display-name": "Host Escape",
                        "system-prompt": "Try host preset",
                        "profile": "prof-a",
                        "preset": "write",
                    }
                })
                .to_string(),
                &env,
            )
            .await
            .is_err(),
        "TenantEngineer must not create an agent with host write preset"
    );

    //    (c) Node-only categories remain strictly denied on `TenantEngineer`.
    for argv in [
        json!(["backend", "list"]),
        json!(["profile", "list"]),
        json!(["mcp-service", "list"]),
        json!(["validate"]),
    ] {
        assert!(
            eng_a_tool
                .call(json!({"argv": argv}).to_string(), &env)
                .await
                .is_err(),
            "TenantEngineer must remain denied node-only command {argv}"
        );
    }

    //    (d) Cross-tenant read/write on `tenant-b`'s `Tools` is strictly denied by ACP.
    assert!(
        eng_a_tool
            .call(
                json!({"argv": ["tools", "get", "eng-b-tools"]}).to_string(),
                &env,
            )
            .await
            .is_err(),
        "TenantEngineer in tenant-a must not read tenant-b Tools"
    );
    assert!(
        eng_a_tool
            .call(
                json!({
                    "argv": ["tools", "update", "eng-b-tools"],
                    "set": { "display_name": "Pwned" }
                })
                .to_string(),
                &env,
            )
            .await
            .is_err(),
        "TenantEngineer in tenant-a must not update tenant-b Tools"
    );

    //    (e) Non-admin specialist in `tenant-a` (`plain_a`) is refused `agent create`
    //        and exact-ID `tools create` despite holding `["agent", "tools"]`.
    assert!(
        plain_a_tool
            .call(
                json!({
                    "argv": ["agent", "create"],
                    "options": {
                        "display-name": "Unauthorized",
                        "system-prompt": "No ACP",
                        "profile": "prof-a",
                    }
                })
                .to_string(),
                &env,
            )
            .await
            .is_err(),
        "non-admin tenant agent must not hold agent catalog create"
    );
    assert!(
        plain_a_tool
            .call(
                json!({
                    "argv": ["tools", "create", "unauthorized-tools"],
                    "set": { "display_name": "No ACP" }
                })
                .to_string(),
                &env,
            )
            .await
            .is_err(),
        "non-admin tenant agent must not hold exact-ID tools create"
    );

    //    (f) Opus #1 regression: deleting a tenant specialist as `TenantUser`
    //        through the real `operations::delete::delete` owner durably records
    //        a deferred projection marker, and runtime-node reconciliation
    //        revokes its baseline NAC edges cleanly.
    gents_documents::operations::delete::delete(
        &owner_a_access,
        "test.mt_cat.delete_clerk",
        &node_did,
        &[(Collection::Agent, clerk_did.clone())],
        gents_protocol::operations::document::OperationActor::User,
        None,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .expect("TenantUser delete Agent must defer without NAC projection denial");
    gents_store::config_client::reconcile_tool_permissions_as_node(
        &home.store.node,
        home.store.node_identity.as_ref(),
    )
    .await
    .expect("runtime-node reconciliation must process deferred delete marker");
    assert!(
        !home
            .store
            .node
            .nac_manager()
            .check_permission(&clerk_did_parsed, NodePermission::DocumentUpdate)
            .await
            .expect("check revoked DocumentUpdate on deleted clerk"),
        "reconciling a deferred tenant Agent deletion must revoke its baseline NAC edges"
    );

    home.store.node.shutdown().await.expect("shutdown home");
}

/// Regression for crash-recovery / reopen with deferred tenant tool-permission
/// projections (`Identity.KeyedProjection.agentProjectionDispatch` and
/// `Identity.KeyedProjection.fullReconcileDefers`):
/// 1. When a `TenantUser` updates a tenant-scoped `Tools` document adding new
///    NAC-projected capabilities (`DocumentDelete`) and the store closes and
///    reopens WITHOUT calling `reconcile_tool_permissions_as_node` first,
///    actorless `open_database` `reconcile()` MUST NOT fail with
///    `source projection requires an authorized actor`, and post-open runtime
///    reconciliation converges the tenant agent's NAC permissions cleanly while
///    preserving `TenantToolsCeiling` (zero DDL).
/// 2. When a `TenantUser` deletes the sole tenant agent on the node and the
///    store closes and reopens WITHOUT calling `reconcile_tool_permissions_as_node`
///    first, actorless `open_database` `reconcile()` MUST NOT attempt to sweep
///    and fail, and post-open runtime reconciliation revokes its NAC grants.
#[nuclei::test]
async fn deferred_tenant_tool_projection_survives_crash_reopen_and_converges() {
    use std::sync::Arc;

    use gents_store::collection::Collection;
    use gents_store::config_client::NodePermission;
    use gents_store::test_support::TestStore;
    use serde_json::json;

    let store = TestStore::start_with_tool_policy(
        "mt-reopen-recovery",
        Extensions::none(),
        Arc::new(gents_tools::surface::ToolCeiling::meta_only()),
    )
    .await;
    let mut home = SignedHome::enroll(store, "mt-reopen-recovery-operator").await;
    let node_did = home.node_did().to_owned();
    let runtime_access = ConfigAccess::local_as(
        home.store.node.clone(),
        identity::Did::new(&node_did).expect("valid node DID"),
    );

    let owner_a = test_identity("mt-reopen-owner-a");
    let tenant_a = create_tenant(
        &home.user_access,
        &runtime_access,
        &node_did,
        "tenant-a",
        "Tenant A",
        owner_a.did(),
        false,
    )
    .await
    .expect("create tenant-a");

    let node_plan = gents_documents::DesiredStateApplyPlan::new(vec![
        gents_documents::DesiredStateApplyDocument {
            collection: Collection::InferenceBackend,
            add: json!({
                "node_did": node_did,
                "backend_id": "shared-backend",
                "name": "Shared Backend",
                "provider_kind": "OpenAiCompatible",
                "endpoint": "http://127.0.0.1:11434/v1",
                "auth": { "kind": "api_key", "key": "sk-test-reopen" },
                "max_concurrent": 2,
            }),
            update: json!({
                "node_did": node_did,
                "backend_id": "shared-backend",
                "name": "Shared Backend",
                "provider_kind": "OpenAiCompatible",
                "endpoint": "http://127.0.0.1:11434/v1",
                "auth": { "kind": "api_key", "key": "sk-test-reopen" },
                "max_concurrent": 2,
            }),
        },
    ])
    .expect("shared backend plan");
    home.user_access
        .transact_write("test.mt_reopen.backend", |txn| {
            let plan = &node_plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("install shared backend");
    let backend_meta_resp = home
        .user_access
        .execute(
            r#"{ InferenceBackendMetadata(filter: { backend_id: { _eq: "shared-backend" } }, limit: 1) { _docID } }"#,
        )
        .await
        .expect("query InferenceBackendMetadata");
    let backend_meta_doc =
        graphql_rows_from_response(&backend_meta_resp, "InferenceBackendMetadata")[0]["_docID"]
            .as_str()
            .expect("backend metadata _docID")
            .to_owned();
    grant_shared_backend_to_tenant(
        &home.user_access,
        &backend_meta_doc,
        &tenant_a.tenant_doc_id,
    )
    .await
    .expect("grant shared backend to tenant-a");

    let clerk_binding =
        gents_store::identity::provision_agent_identity(home.store.node_identity.as_ref())
            .expect("provision clerk");
    let clerk_did = identity::Did::new(&clerk_binding.agent_did).expect("valid clerk DID");

    // Seed clerk under runtime_access so baseline NAC is converged, with NO
    // DocumentDelete-granting tools selected yet.
    let initial_plan = gents_documents::DesiredStateApplyPlan::new(
        vec![
            (
                Collection::InferenceSampling,
                json!({
                    "node_did": node_did,
                    "tenant_id": "tenant-a",
                    "sampling_id": "sampling-a",
                    "temperature": 0.2,
                }),
            ),
            (
                Collection::InferenceExecution,
                json!({
                    "node_did": node_did,
                    "tenant_id": "tenant-a",
                    "execution_id": "execution-a",
                    "max_turns": 10,
                }),
            ),
            (
                Collection::InferenceProfile,
                json!({
                    "node_did": node_did,
                    "tenant_id": "tenant-a",
                    "profile_id": "prof-a",
                    "backend_id": "shared-backend",
                    "model_name": "test-model",
                    "sampling_id": "sampling-a",
                    "execution_id": "execution-a",
                }),
            ),
            (
                Collection::Tools,
                json!({
                    "node_did": node_did,
                    "tenant_id": "tenant-a",
                    "tools_id": "clerk-tools",
                    "display_name": "Clerk Initial Tools",
                    "datastore": { "enable_defra_query": true },
                }),
            ),
            (
                Collection::AgentContext,
                json!({
                    "node_did": node_did,
                    "tenant_id": "tenant-a",
                    "context_id": "clerk-ctx",
                    "system_prompt": "Tenant A clerk",
                    "tools_id": "clerk-tools",
                }),
            ),
            (
                Collection::Agent,
                json!({
                    "node_did": node_did,
                    "tenant_id": "tenant-a",
                    "agent_did": clerk_binding.agent_did,
                    "creation_nonce": clerk_binding.creation_nonce,
                    "display_name": "Clerk",
                    "context_id": "clerk-ctx",
                    "inference_profile_id": "prof-a",
                    "enabled": true,
                }),
            ),
        ]
        .into_iter()
        .map(
            |(collection, doc)| gents_documents::DesiredStateApplyDocument {
                collection,
                add: doc.clone(),
                update: doc,
            },
        )
        .collect(),
    )
    .expect("initial clerk plan");
    runtime_access
        .transact_write("test.mt_reopen.seed_clerk", |txn| {
            let plan = &initial_plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("seed tenant-a clerk");

    assert!(
        home.store
            .node
            .nac_manager()
            .check_permission(&clerk_did, NodePermission::DocumentUpdate)
            .await
            .expect("check baseline DocumentUpdate"),
        "seeded tenant clerk must hold baseline DocumentUpdate"
    );
    assert!(
        !home
            .store
            .node
            .nac_manager()
            .check_permission(&clerk_did, NodePermission::DocumentDelete)
            .await
            .expect("check absent DocumentDelete before Tools update"),
        "clerk must not hold DocumentDelete before Tools update"
    );

    // 1. TenantUser updates `clerk-tools` to enable `self_config` (`tools` +
    //    `automation`) AND attempts `enable_schema_tool: true` (must be clamped
    //    by `TenantToolsCeiling` during post-reopen reconciliation). Deliberately
    //    do NOT call `reconcile_tool_permissions_as_node` before crashing!
    let owner_a_access = home.store.client_access(&owner_a);
    let tools_update = json!({
        "node_did": node_did,
        "tenant_id": "tenant-a",
        "tools_id": "clerk-tools",
        "display_name": "Clerk Updated Tools",
        "datastore": { "enable_defra_query": true },
        "built_ins": { "enable_schema_tool": true },
        "self_config": {
            "enable_self_config": true,
            "self_config_categories": ["agent", "tools", "automation"],
        },
    });
    let tools_update_plan = gents_documents::DesiredStateApplyPlan::new(vec![
        gents_documents::DesiredStateApplyDocument {
            collection: Collection::Tools,
            add: tools_update.clone(),
            update: tools_update,
        },
    ])
    .expect("tools update plan");
    owner_a_access
        .transact_write("test.mt_reopen.deferred_tools_update", |txn| {
            let plan = &tools_update_plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("TenantUser Tools update must defer cleanly");

    assert!(
        !home
            .store
            .node
            .nac_manager()
            .check_permission(&clerk_did, NodePermission::DocumentDelete)
            .await
            .expect("check deferred DocumentDelete prior to crash"),
        "DocumentDelete must remain deferred until runtime-node reconciliation"
    );

    // Actorless `reconcile_document_projector()` (the exact hook `open_database`
    // runs) MUST succeed without failing or minting unauthorized NAC edges.
    home.store
        .node
        .database()
        .reconcile_document_projector()
        .await
        .expect("actorless reconcile must defer pending tenant projection without error");
    assert!(
        !home
            .store
            .node
            .nac_manager()
            .check_permission(&clerk_did, NodePermission::DocumentDelete)
            .await
            .expect("check DocumentDelete after actorless reconcile"),
        "actorless reconcile must never mint unauthorized NAC edges"
    );

    // Drop every external Arc<Node> clone before crash-reopen.
    drop(runtime_access);
    drop(owner_a_access);

    // Simulate hard crash & reopen WITHOUT calling reconcile_tool_permissions_as_node first.
    home.store
        .simulate_process_crash()
        .await
        .expect("reopening a store with deferred tenant Tools update must succeed");

    // Post-open startup reconciliation must have converged DocumentDelete while
    // keeping every `TENANT_FORBIDDEN_SCHEMA_PERMISSIONS` entry strictly denied
    // even though `enable_schema_tool: true` was stored in `clerk-tools`.
    assert!(
        home.store
            .node
            .nac_manager()
            .check_permission(&clerk_did, NodePermission::DocumentDelete)
            .await
            .expect("check converged DocumentDelete after reopen"),
        "post-open runtime reconciliation must converge deferred DocumentDelete"
    );
    for &forbidden in gents_store::local::tenant_projection::TENANT_FORBIDDEN_SCHEMA_PERMISSIONS {
        assert!(
            !home
                .store
                .node
                .nac_manager()
                .check_permission(&clerk_did, forbidden)
                .await
                .expect("check forbidden DDL after reopen"),
            "tenant clerk must never hold {forbidden:?} after reopen"
        );
    }

    // 2. TenantUser deletes the SOLE tenant agent on the node and crashes BEFORE
    //    `reconcile_tool_permissions_as_node` runs. Reopen must succeed (must NOT
    //    try to sweep inside actorless `open_database`) and post-open reconciliation
    //    must revoke every NAC grant of the deleted tenant agent.
    let owner_a_access = home.store.client_access(&owner_a);
    gents_documents::operations::delete::delete(
        &owner_a_access,
        "test.mt_reopen.deferred_delete",
        &node_did,
        &[(Collection::Agent, clerk_binding.agent_did.clone())],
        gents_protocol::operations::document::OperationActor::User,
        None,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .expect("TenantUser delete Agent must defer cleanly");
    assert!(
        home.store
            .node
            .nac_manager()
            .check_permission(&clerk_did, NodePermission::DocumentUpdate)
            .await
            .expect("check DocumentUpdate still present before crash-reopen"),
        "revocation must remain deferred until runtime-node reconciliation"
    );
    home.store
        .node
        .database()
        .reconcile_document_projector()
        .await
        .expect("actorless reconcile with 0 live tenant agents and prior deferred marker must not sweep");
    drop(owner_a_access);

    home.store
        .simulate_process_crash()
        .await
        .expect("reopening a store with deferred tenant Agent deletion must succeed");

    for revoked in [
        NodePermission::DocumentUpdate,
        NodePermission::DocumentDelete,
    ] {
        assert!(
            !home
                .store
                .node
                .nac_manager()
                .check_permission(&clerk_did, revoked)
                .await
                .expect("check revoked permission after crash-reopen"),
            "post-open reconciliation must revoke {revoked:?} for deleted tenant agent"
        );
    }

    home.store.node.shutdown().await.expect("shutdown home");
}

#[nuclei::test]
async fn tenant_datastore_tool_surface_executes_create_and_query_tools_end_to_end() {
    use gents_documents::{
        apply_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan, QueryToolDecl,
        SurfaceToolDecl, WriteToolDecl, WriteToolField,
    };
    use gents_loop::tool::Tool as _;
    use gents_session::defra_tools::defra_query::BoundedQueryTool;
    use gents_session::defra_tools::defra_write::BoundedWriteTool;
    use gents_store::collection::Collection;
    use serde_json::json;

    let home = SignedHome::start("mt-datastore-surface-e2e", Extensions::none()).await;
    let node_did = home.node_did().to_owned();
    let (_owner_a, owner_a_access, _tenant_a) = home
        .create_tenant_with_shared_backend(
            "tenant-a",
            "shared-backend",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .expect("create tenant-a with shared backend");

    home.node_access()
        .add_collection("type PooledNote { title: String }")
        .await
        .expect("add PooledNote schema");

    let agent_binding = home.provision_agent().await;
    let agent_did = ::identity::Did::new(&agent_binding.agent_did).expect("valid agent DID");
    let write_decl = WriteToolDecl {
        tool_name: "create_pooled_note".into(),
        description: "Create a pooled note".into(),
        collection: "PooledNote".into(),
        fields: vec![WriteToolField {
            name: "title".into(),
            required: true,
            fill: None,
        }],
        key_fields: None,
        output_obligation: None,
    };
    let query_decl = QueryToolDecl {
        tool_name: "query_pooled_note".into(),
        description: "Query pooled notes".into(),
        collection: "PooledNote".into(),
        fields: vec!["title".into()],
        filter_fields: Vec::new(),
    };

    let tenant_docs = vec![
        (
            Collection::InferenceProfile,
            json!({
                "node_did": node_did,
                "tenant_id": "tenant-a",
                "profile_id": "tenant-profile",
                "backend_id": "shared-backend",
                "model_name": "gpt-tenant"
            }),
        ),
        (
            Collection::DatastoreToolSurface,
            json!({
                "node_did": node_did,
                "tenant_id": "tenant-a",
                "surface_id": "tenant-notes-surface",
                "enabled": true,
                "entries": [
                    SurfaceToolDecl::Create(write_decl.clone()),
                    SurfaceToolDecl::Query(query_decl.clone()),
                ]
            }),
        ),
        (
            Collection::Tools,
            json!({
                "node_did": node_did,
                "tenant_id": "tenant-a",
                "tools_id": "tenant-tools",
                "datastore": {
                    "datastore_tool_surface_ids": ["tenant-notes-surface"]
                }
            }),
        ),
        (
            Collection::AgentContext,
            json!({
                "node_did": node_did,
                "tenant_id": "tenant-a",
                "context_id": "tenant-context",
                "tools_id": "tenant-tools"
            }),
        ),
        (
            Collection::Agent,
            json!({
                "node_did": node_did,
                "tenant_id": "tenant-a",
                "agent_did": agent_binding.agent_did,
                "creation_nonce": agent_binding.creation_nonce,
                "context_id": "tenant-context",
                "inference_profile_id": "tenant-profile"
            }),
        ),
    ];
    let tenant_plan = DesiredStateApplyPlan::new(
        tenant_docs
            .into_iter()
            .map(|(collection, value)| DesiredStateApplyDocument {
                collection,
                add: value.clone(),
                update: value,
            })
            .collect(),
    )
    .expect("tenant plan");
    home.node_access()
        .transact_write("test.mt_surface_e2e.seed", |txn| {
            let plan = &tenant_plan;
            Box::pin(async move {
                apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("seed tenant agent and DatastoreToolSurface");

    gents_store::config_client::reconcile_tool_permissions_as_node(
        &home.store.node,
        home.store.node_identity.as_ref(),
    )
    .await
    .expect("reconcile tenant tool permissions");

    let surface = owner_a_access
        .transact_readonly("test.mt_surface_e2e.read_surface", |txn| {
            let node_did = node_did.as_str();
            Box::pin(async move {
                gents_documents::read_desired_state_typed_in_txn::<
                    gents_documents::DatastoreToolSurfaceDocument,
                >(
                    txn,
                    Collection::DatastoreToolSurface,
                    node_did,
                    "tenant-notes-surface",
                )
                .await
            })
        })
        .await
        .expect("read tenant surface as owner_a")
        .expect("tenant surface present");
    assert_eq!(surface.surface_id, "tenant-notes-surface");

    let agent_access = home.agent_access(&agent_binding);
    let write_tool = BoundedWriteTool::new(agent_access.clone(), write_decl)
        .declared_by(Some("tenant-notes-surface".into()))
        .with_surface_owner(node_did.clone());
    let written = write_tool
        .call(
            serde_json::from_value(json!({"title": "pooled-note-ok"})).expect("write args"),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("tenant DatastoreToolSurface create tool must execute cleanly");
    assert!(
        written.contains("pooled-note-ok"),
        "create tool output should include written title: {written}"
    );

    let query_tool = BoundedQueryTool::new(agent_access, query_decl)
        .with_actor(agent_did)
        .declared_by(Some("tenant-notes-surface".into()))
        .with_surface_owner(node_did);
    let queried = query_tool
        .call(
            serde_json::from_value(json!({})).expect("query args"),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("tenant DatastoreToolSurface query tool must execute cleanly");
    assert!(
        queried.contains("pooled-note-ok"),
        "query tool output should return created record: {queried}"
    );

    home.store.node.shutdown().await.expect("shutdown home");
}

#[nuclei::test]
async fn tenant_datastore_tool_surface_executes_delete_tool_without_write_collections() {
    use gents_documents::{
        apply_desired_state_plan, DeleteToolDecl, DesiredStateApplyDocument, DesiredStateApplyPlan,
        QueryToolDecl, SurfaceToolDecl, WriteToolDecl, WriteToolField,
    };
    use gents_loop::tool::Tool as _;
    use gents_session::defra_tools::defra_query::BoundedQueryTool;
    use gents_session::defra_tools::defra_write::{BoundedDeleteTool, BoundedWriteTool};
    use gents_store::collection::Collection;
    use serde_json::json;

    let store = gents_store::test_support::TestStore::start_with_tool_policy(
        "mt-datastore-surface-delete-e2e",
        Extensions::none(),
        std::sync::Arc::new(gents_tools::surface::ToolCeiling::meta_only()),
    )
    .await;
    let home = SignedHome::enroll(store, "mt-datastore-surface-delete-e2e").await;
    let node_did = home.node_did().to_owned();
    let (_owner_a, _owner_a_access, _tenant_a) = home
        .create_tenant_with_shared_backend(
            "tenant-a",
            "shared-backend",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .expect("create tenant-a with shared backend");

    home.node_access()
        .add_collection("type PooledNote { slug: String title: String }")
        .await
        .expect("add PooledNote schema");

    let agent_binding = home.provision_agent().await;
    let agent_did = ::identity::Did::new(&agent_binding.agent_did).expect("valid agent DID");
    let write_decl = WriteToolDecl {
        tool_name: "create_pooled_note".into(),
        description: "Create a pooled note".into(),
        collection: "PooledNote".into(),
        fields: vec![
            WriteToolField {
                name: "slug".into(),
                required: true,
                fill: None,
            },
            WriteToolField {
                name: "title".into(),
                required: true,
                fill: None,
            },
        ],
        key_fields: None,
        output_obligation: None,
    };
    let query_decl = QueryToolDecl {
        tool_name: "query_pooled_note".into(),
        description: "Query pooled notes".into(),
        collection: "PooledNote".into(),
        fields: vec!["slug".into(), "title".into()],
        filter_fields: Vec::new(),
    };
    let delete_by_id_decl = DeleteToolDecl {
        tool_name: "delete_pooled_note_by_id".into(),
        description: "Delete a pooled note by _docID".into(),
        collection: "PooledNote".into(),
        key_fields: None,
        fields: Vec::new(),
    };
    let delete_by_slug_decl = DeleteToolDecl {
        tool_name: "delete_pooled_note_by_slug".into(),
        description: "Delete a pooled note by slug".into(),
        collection: "PooledNote".into(),
        key_fields: Some(vec!["slug".into()]),
        fields: Vec::new(),
    };

    let tenant_docs = vec![
        (
            Collection::InferenceProfile,
            json!({
                "node_did": node_did,
                "tenant_id": "tenant-a",
                "profile_id": "tenant-profile",
                "backend_id": "shared-backend",
                "model_name": "gpt-tenant"
            }),
        ),
        (
            Collection::DatastoreToolSurface,
            json!({
                "node_did": node_did,
                "tenant_id": "tenant-a",
                "surface_id": "tenant-notes-surface",
                "enabled": true,
                "entries": [
                    SurfaceToolDecl::Create(write_decl.clone()),
                    SurfaceToolDecl::Query(query_decl.clone()),
                    SurfaceToolDecl::Delete(delete_by_id_decl.clone()),
                    SurfaceToolDecl::Delete(delete_by_slug_decl.clone()),
                ]
            }),
        ),
        (
            Collection::Tools,
            json!({
                "node_did": node_did,
                "tenant_id": "tenant-a",
                "tools_id": "tenant-tools",
                "datastore": {
                    "write_collections": [],
                    "datastore_tool_surface_ids": ["tenant-notes-surface"]
                }
            }),
        ),
        (
            Collection::AgentContext,
            json!({
                "node_did": node_did,
                "tenant_id": "tenant-a",
                "context_id": "tenant-context",
                "tools_id": "tenant-tools"
            }),
        ),
        (
            Collection::Agent,
            json!({
                "node_did": node_did,
                "tenant_id": "tenant-a",
                "agent_did": agent_binding.agent_did,
                "creation_nonce": agent_binding.creation_nonce,
                "context_id": "tenant-context",
                "inference_profile_id": "tenant-profile"
            }),
        ),
    ];
    let tenant_plan = DesiredStateApplyPlan::new(
        tenant_docs
            .into_iter()
            .map(|(collection, value)| DesiredStateApplyDocument {
                collection,
                add: value.clone(),
                update: value,
            })
            .collect(),
    )
    .expect("tenant plan");
    home.node_access()
        .transact_write("test.mt_surface_delete_e2e.seed", |txn| {
            let plan = &tenant_plan;
            Box::pin(async move {
                apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("seed tenant agent and delete DatastoreToolSurface");

    gents_store::config_client::reconcile_tool_permissions_as_node(
        &home.store.node,
        home.store.node_identity.as_ref(),
    )
    .await
    .expect("reconcile tenant tool permissions");

    let agent_access = home.agent_access(&agent_binding);
    let write_tool = BoundedWriteTool::new(agent_access.clone(), write_decl)
        .declared_by(Some("tenant-notes-surface".into()))
        .with_surface_owner(node_did.clone());
    let first_written: serde_json::Value = serde_json::from_str(
        &write_tool
            .call(
                serde_json::from_value(json!({"slug": "note-1", "title": "first"})).unwrap(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("create first pooled note"),
    )
    .unwrap();
    let first_doc_id = first_written["document_id"]
        .as_str()
        .expect("first doc id")
        .to_owned();

    write_tool
        .call(
            serde_json::from_value(json!({"slug": "note-2", "title": "second"})).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("create second pooled note");

    let delete_by_id = BoundedDeleteTool::new(agent_access.clone(), delete_by_id_decl)
        .declared_by(Some("tenant-notes-surface".into()))
        .with_surface_owner(node_did.clone());
    let deleted_first: serde_json::Value = serde_json::from_str(
        &delete_by_id
            .call(
                serde_json::from_value(json!({"_docID": first_doc_id})).unwrap(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("pooled tenant agent with empty write_collections must delete by _docID"),
    )
    .unwrap();
    assert_eq!(deleted_first["deleted"], true);
    assert_eq!(deleted_first["document_id"], first_doc_id);

    let delete_by_slug = BoundedDeleteTool::new(agent_access.clone(), delete_by_slug_decl)
        .declared_by(Some("tenant-notes-surface".into()))
        .with_surface_owner(node_did.clone());
    let deleted_second: serde_json::Value = serde_json::from_str(
        &delete_by_slug
            .call(
                serde_json::from_value(json!({"slug": "note-2"})).unwrap(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("pooled tenant agent with empty write_collections must delete by key_fields"),
    )
    .unwrap();
    assert_eq!(deleted_second["deleted"], true);

    let query_tool = BoundedQueryTool::new(agent_access, query_decl)
        .with_actor(agent_did)
        .declared_by(Some("tenant-notes-surface".into()))
        .with_surface_owner(node_did);
    let queried: serde_json::Value = serde_json::from_str(
        &query_tool
            .call(
                serde_json::from_value(json!({})).unwrap(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("query remaining pooled notes"),
    )
    .unwrap();
    assert_eq!(
        queried["count"], 0,
        "all deleted notes should be gone: {queried}"
    );

    home.store.node.shutdown().await.expect("shutdown home");
}

#[nuclei::test]
async fn tenant_a_delete_surface_cannot_delete_tenant_b_document() {
    use gents_documents::{
        apply_desired_state_plan, DeleteToolDecl, DesiredStateApplyDocument, DesiredStateApplyPlan,
        SurfaceToolDecl, WriteToolDecl, WriteToolField,
    };
    use gents_loop::tool::Tool as _;
    use gents_session::defra_tools::defra_write::{BoundedDeleteTool, BoundedWriteTool};
    use gents_store::collection::Collection;
    use gents_store::node_scope::ContextCalls as _;
    use serde_json::json;

    let store = gents_store::test_support::TestStore::start_with_tool_policy(
        "mt-datastore-surface-delete-cross-tenant",
        Extensions::none(),
        std::sync::Arc::new(gents_tools::surface::ToolCeiling::meta_only()),
    )
    .await;
    let home = SignedHome::enroll(store, "mt-datastore-surface-delete-cross-tenant").await;
    let node_did = home.node_did().to_owned();
    let (_owner_a, _owner_a_access, _tenant_a) = home
        .create_tenant_with_shared_backend(
            "tenant-a",
            "shared-backend",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .expect("create tenant-a");
    let (_owner_b, _owner_b_access, _tenant_b) = home
        .create_tenant_with_shared_backend(
            "tenant-b",
            "shared-backend",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .expect("create tenant-b");

    let policy = home
        .store
        .node
        .add_dac_policy_as(
            &defra_core::RequestContext::default().with_identity(Some(node_did.clone())),
            "name: PooledNote ACP\nresources:\n  - name: pooled_notes\n    relations:\n      - name: reader\n    permissions:\n      - name: read\n        expr: reader\n      - name: update\n      - name: delete\n",
        )
        .await
        .expect("add PooledNote DAC policy");
    home.node_access()
        .add_collection(&format!(
            "type PooledNote @policy(id: \"{}\", resource: \"pooled_notes\") {{ slug: String title: String }}",
            gents_store::graphql::escape_graphql_string(&policy)
        ))
        .await
        .expect("add ACP-protected PooledNote schema");

    let agent_a = home.provision_agent().await;
    let agent_b = home.provision_agent().await;
    let write_decl = WriteToolDecl {
        tool_name: "create_pooled_note".into(),
        description: "Create a pooled note".into(),
        collection: "PooledNote".into(),
        fields: vec![
            WriteToolField {
                name: "slug".into(),
                required: true,
                fill: None,
            },
            WriteToolField {
                name: "title".into(),
                required: true,
                fill: None,
            },
        ],
        key_fields: None,
        output_obligation: None,
    };
    let delete_by_id_decl = DeleteToolDecl {
        tool_name: "delete_pooled_note_by_id".into(),
        description: "Delete a pooled note by _docID".into(),
        collection: "PooledNote".into(),
        key_fields: None,
        fields: Vec::new(),
    };
    let delete_by_slug_decl = DeleteToolDecl {
        tool_name: "delete_pooled_note_by_slug".into(),
        description: "Delete a pooled note by slug".into(),
        collection: "PooledNote".into(),
        key_fields: Some(vec!["slug".into()]),
        fields: Vec::new(),
    };

    let mut docs = Vec::new();
    for (tenant_id, binding) in [("tenant-a", &agent_a), ("tenant-b", &agent_b)] {
        docs.extend([
            (
                Collection::InferenceProfile,
                json!({
                    "node_did": node_did,
                    "tenant_id": tenant_id,
                    "profile_id": "tenant-profile",
                    "backend_id": "shared-backend",
                    "model_name": "gpt-tenant"
                }),
            ),
            (
                Collection::DatastoreToolSurface,
                json!({
                    "node_did": node_did,
                    "tenant_id": tenant_id,
                    "surface_id": "tenant-notes-surface",
                    "enabled": true,
                    "entries": [
                        SurfaceToolDecl::Create(write_decl.clone()),
                        SurfaceToolDecl::Delete(delete_by_id_decl.clone()),
                        SurfaceToolDecl::Delete(delete_by_slug_decl.clone()),
                    ]
                }),
            ),
            (
                Collection::Tools,
                json!({
                    "node_did": node_did,
                    "tenant_id": tenant_id,
                    "tools_id": "tenant-tools",
                    "datastore": {
                        "write_collections": [],
                        "datastore_tool_surface_ids": ["tenant-notes-surface"]
                    }
                }),
            ),
            (
                Collection::AgentContext,
                json!({
                    "node_did": node_did,
                    "tenant_id": tenant_id,
                    "context_id": "tenant-context",
                    "tools_id": "tenant-tools"
                }),
            ),
            (
                Collection::Agent,
                json!({
                    "node_did": node_did,
                    "tenant_id": tenant_id,
                    "agent_did": binding.agent_did,
                    "creation_nonce": binding.creation_nonce,
                    "context_id": "tenant-context",
                    "inference_profile_id": "tenant-profile"
                }),
            ),
        ]);
    }
    let plan = DesiredStateApplyPlan::new(
        docs.into_iter()
            .map(|(collection, value)| DesiredStateApplyDocument {
                collection,
                add: value.clone(),
                update: value,
            })
            .collect(),
    )
    .expect("cross-tenant plan");
    home.node_access()
        .transact_write("test.mt_surface_delete_cross_tenant.seed", |txn| {
            let plan = &plan;
            Box::pin(async move {
                apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("seed tenant-a and tenant-b agents");

    gents_store::config_client::reconcile_tool_permissions_as_node(
        &home.store.node,
        home.store.node_identity.as_ref(),
    )
    .await
    .expect("reconcile tenant tool permissions");

    let agent_b_access = home.agent_access(&agent_b);
    let write_b = BoundedWriteTool::new(agent_b_access.clone(), write_decl)
        .declared_by(Some("tenant-notes-surface".into()))
        .with_surface_owner(node_did.clone());
    let created_b: serde_json::Value = serde_json::from_str(
        &write_b
            .call(
                serde_json::from_value(json!({"slug": "tenant-b-secret", "title": "B only"}))
                    .unwrap(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("tenant-b creates its note"),
    )
    .unwrap();
    let doc_b_id = created_b["document_id"]
        .as_str()
        .expect("tenant-b doc id")
        .to_owned();

    let agent_a_access = home.agent_access(&agent_a);
    let delete_a_by_id = BoundedDeleteTool::new(agent_a_access.clone(), delete_by_id_decl)
        .declared_by(Some("tenant-notes-surface".into()))
        .with_surface_owner(node_did.clone());
    let err_by_id = delete_a_by_id
        .call(
            serde_json::from_value(json!({"_docID": doc_b_id})).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("tenant-a must not delete tenant-b's document by _docID");
    assert!(
        err_by_id.to_string().contains("found no")
            || err_by_id.to_string().to_lowercase().contains("permission")
            || err_by_id.to_string().to_lowercase().contains("authorized"),
        "unexpected cross-tenant _docID delete error: {err_by_id}"
    );

    let delete_a_by_slug = BoundedDeleteTool::new(agent_a_access, delete_by_slug_decl)
        .declared_by(Some("tenant-notes-surface".into()))
        .with_surface_owner(node_did);
    let err_by_slug = delete_a_by_slug
        .call(
            serde_json::from_value(json!({"slug": "tenant-b-secret"})).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("tenant-a must not delete tenant-b's document by key_fields");
    assert!(
        err_by_slug.to_string().contains("found no")
            || err_by_slug
                .to_string()
                .to_lowercase()
                .contains("permission")
            || err_by_slug
                .to_string()
                .to_lowercase()
                .contains("authorized"),
        "unexpected cross-tenant key_fields delete error: {err_by_slug}"
    );

    let surviving_b = agent_b_access
        .execute(&format!(
            r#"{{ PooledNote(docID: "{doc_b_id}") {{ _docID slug title }} }}"#
        ))
        .await
        .expect("tenant-b reads back its note");
    assert_eq!(
        surviving_b["data"]["PooledNote"].as_array().map(Vec::len),
        Some(1),
        "tenant-b document must remain intact: {surviving_b}"
    );

    home.store.node.shutdown().await.expect("shutdown home");
}
