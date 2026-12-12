use gents_documents::test_support::SignedHome;
use gents_protocol::graphql::graphql_rows_from_response;
use gents_store::config_client::{ConfigAccess, TransactionFailure};
use gents_store::graphql::{created_doc_id, escape_graphql_string};
use gents_store::identity::{
    actor_holds_shared_backend_use, actor_tenant_active, agent_dispatch_tenant_active,
    create_tenant, enroll_tenant_member, enroll_tenant_member_receipt, ensure_default_tenant,
    grant_shared_backend_to_tenant, observe_tenant_mailbox_candidates, reactivate_tenant,
    resolve_agent_tier, revoke_tenant_member_receipt, suspend_tenant, KeyIdentity, NodeIdentity,
    TenantRole, UserEnrollmentRole, TENANT_ENGINEER_NAC_PERMISSIONS,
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
    let node_secret_created = runtime_access
        .write(
            "test.mt.node_secret",
            &format!(
                r#"mutation {{ create_BackendCredential(input: {{ node_did: "{}", credential_id: "node-secret-1" }}) {{ _docID }} }}"#,
                escape_graphql_string(&node_did)
            ),
        )
        .await
        .expect("create node-secret-1");
    let node_secret_doc =
        created_doc_id(&node_secret_created, "BackendCredential").expect("node-secret-1 docID");
    runtime_access
        .add_resource_relationship(
            "BackendCredential",
            &node_secret_doc,
            "parent",
            "nodes",
            &node_doc,
        )
        .await
        .expect("link node-secret-1 parent");
    runtime_access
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
                r#"mutation {{ create_PackSecret(input: {{ secret_id: "secret-a", node_did: "{}", tenant_id: "tenant-a", pack_coordinate: "demo/pack", updated_at: "2026-12-11T00:00:00Z" }}) {{ _docID }} }}"#,
                escape_graphql_string(&node_did)
            ),
        )
        .await
        .expect("create secret-a");
    let tenant_secret_doc =
        created_doc_id(&tenant_secret_created, "PackSecret").expect("secret-a docID");
    runtime_access
        .add_resource_relationship(
            "PackSecret",
            &tenant_secret_doc,
            "parent",
            "tenants",
            &tenant_a.tenant_doc_id,
        )
        .await
        .expect("link secret-a parent");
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
    node_admin_access
        .add_resource_relationship(
            "InferenceBackendMetadata",
            &backend_doc,
            "parent",
            "nodes",
            &node_doc,
        )
        .await
        .expect("link backend-1 parent");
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
/// 2. `observe_tenant_mailbox_candidates` + `resolve_tenant_mailbox_recipient`
///    routes Tenant B automated triggers ONLY to Tenant B's recipient (never
///    Tenant A or `node_owner`) and fails closed when Tenant B is suspended.
/// 3. `agent_dispatch_tenant_active` allows active tenant agents and immediately
///    blocks suspended tenant agents (preventing cached-credential dispatch).
#[nuclei::test]
async fn two_tenant_local_auth_rev_wake_mailbox_and_dispatch_suspension() {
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

    // 2. Tenant B mailbox recipient resolution routes to Tenant B's designated
    //    `tenants#mailbox_recipient`, never Tenant A or node_owner!
    user_b_access
        .add_actor_relationship(
            "Tenant",
            &tenant_b.tenant_doc_id,
            "mailbox_recipient",
            &identity::Did::new(recipient_b.did()).unwrap(),
        )
        .await
        .expect("designate recipient-b on tenant-b");
    let (active, designated, owners) =
        observe_tenant_mailbox_candidates(&home.store.node, &node_did, "tenant-b", &user_b_access)
            .await
            .expect("observe tenant-b mailbox candidates");
    assert!(active);
    let resolved = gents_session::session::mailbox::resolve_tenant_mailbox_recipient(
        active,
        &designated,
        &owners,
        None,
    );
    assert_eq!(resolved.as_deref(), Some(recipient_b.did()));
    assert_ne!(resolved.as_deref(), Some(user_a.did()));
    assert_ne!(resolved.as_deref(), Some(home.user.did()));

    // 3. Tenant B Agent dispatch gate (`agent_dispatch_tenant_active`): active -> true,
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
    let (active_after, _, _) =
        observe_tenant_mailbox_candidates(&home.store.node, &node_did, "tenant-b", &runtime_access)
            .await
            .expect("observe suspended tenant-b mailbox candidates");
    assert!(!active_after, "suspended tenant-b mailbox must fail closed");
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
