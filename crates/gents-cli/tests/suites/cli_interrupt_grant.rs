use anyhow::{Context, Result};
use gents_protocol::request_admission::{AgentRequestAdmissionRecord, RequestPurpose};
use gents_session::request::lifecycle::{
    build_signed_client_request, is_claim_admission_error, submit_client_request, ClaimOutcome,
    ExecutionOrigin, RequestIdentity, RequestSigner, RequestSpec,
};
use gents_session::request::watcher::{DefraWatcher, Watcher};
use gents_shared_home::test_support::shared_home::{account_access, node_identity, DeviceHome};
use gents_store::config_client::{owed::interrupt_parent_owed, ConfigAccess};
use gents_store::identity::{GrantSet, KeyIdentity, NodeIdentity};
use gents_store::test_support::{STALL_CEILING, UNREACHED_DEADLINE};

#[nuclei::test(threads = 2)]
async fn a_pending_vera_parent_grant_defers_delivery_and_claim_until_its_access_wake() -> Result<()>
{
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let user = KeyIdentity::generate()?;
    let account = user.client_signing_capability()?;
    let runtime = node_identity(root, "node.key").await?;
    let home = DeviceHome::new(root, "active", 37, runtime.clone()).await?;
    home.create_active(&account).await?;
    let (node, url) = home
        .serve_with_extensions(None, gents_observe::lifecycle_hooks::composition())
        .await?;
    let owner = account_access(&url, &account, &node)?;
    let binding = gents_store::identity::provision_agent_identity(runtime.as_ref())?;
    let agent = gents_store::identity::resolve_agent_identity(runtime.as_ref(), &binding)?;
    let admin = ConfigAccess::local_as(node.clone(), runtime.did().parse()?);
    GrantSet::AgentBaseline
        .grant(&admin, &agent.did().parse()?)
        .await?;
    gents_inference::test_support::install_test_agent_binding_with_access(
        runtime.did(),
        "grant observer",
        &binding,
        &owner,
    )
    .await;

    let spec = RequestSpec::new(
        RequestPurpose::Normal,
        RequestIdentity {
            request_id: "grant-request".into(),
            session_id: "grant-session".into(),
            node_did: runtime.did().into(),
            agent_did: agent.did().into(),
            requester_did: Some(user.did().into()),
            content: "hello".into(),
            execution_origin: ExecutionOrigin::Interactive,
            created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        },
        AgentRequestAdmissionRecord::client(user.did()),
    );
    let request = build_signed_client_request(&owner, spec, RequestSigner::Identity(&user)).await?;
    submit_client_request(&owner, &request).await?;
    let session = request
        .session_doc_id
        .as_deref()
        .context("session document")?;
    let mut watcher = DefraWatcher::for_agents(node.clone(), runtime.did(), vec![agent.clone()])?
        .with_fallback(UNREACHED_DEADLINE);
    let pending = gents_store::test_support::found_on_node(
        node.as_ref(),
        "published request visible to its Agent",
        async || {
            let requests = watcher.pending_requests().await.expect("watcher scan");
            requests
                .into_iter()
                .find(|row| row.request_id == request.request_id)
        },
    )
    .await;
    let mut lifecycle = gents_session::test_support::admitted_client_lifecycle(
        node.clone(),
        runtime.clone(),
        &pending,
        agent.as_ref(),
    )
    .await?;
    let marker = owner
        .transact_readonly("test.interrupt.marker", |txn| {
            Box::pin(async move {
                gents_session::session::interrupt_marker::read_in_txn(txn, session)
                    .await?
                    .context("session marker")
            })
        })
        .await?;
    let marker_doc = marker.doc_id.as_str();
    let signed = ConfigAccess::local_as(node.clone(), user.did().parse()?)
        .with_client_signed_writes_through(
            owner
                .runtime_write_endpoint()
                .context("client endpoint")?
                .clone(),
        )?;
    let removed = signed
        .transact_signed_conflict_rebuild("test.interrupt.withdraw_parent", |txn| {
            Box::pin(async move {
                txn.delete_resource_relationship(
                    "AgentSessionInterrupt",
                    marker_doc,
                    "parent",
                    "sessions",
                    session,
                )
                .await?;
                txn.owed_access_ticket()
            })
        })
        .await?;
    removed.require_settled().await?;
    assert!(!interrupt_parent_owed(&node, user.did(), session).await?);
    let refusal = lifecycle
        .claim_with_identity()
        .await
        .expect_err("missing marker refuses a claim");
    assert!(is_claim_admission_error(&refusal), "{refusal:#}");

    let host = node.embedded_vera().context("Vera host")?;
    host.fail_submissions(true);
    let grant = signed
        .transact_signed_conflict_rebuild("test.interrupt.restore_parent", |txn| {
            Box::pin(async move {
                txn.add_resource_relationship(
                    "AgentSessionInterrupt",
                    marker_doc,
                    "parent",
                    "sessions",
                    session,
                )
                .await?;
                txn.owed_access_ticket()
            })
        })
        .await?;
    assert!(interrupt_parent_owed(&node, user.did(), session).await?);
    assert!(!interrupt_parent_owed(&node, user.did(), "another-session").await?);
    assert!(watcher.pending_requests().await?.is_empty());
    assert_eq!(lifecycle.claim_with_identity().await?, ClaimOutcome::Queued);

    let mut scans = watcher.scans();
    let mut next = std::pin::pin!(watcher.next_request());
    let delivery = nuclei::time::timeout(STALL_CEILING, async {
        nuclei::select! {
            result = next.as_mut() => anyhow::bail!("delivered before the grant settled: {result:?}"),
            changed = scans.changed() => changed?,
        }
        host.fail_submissions(false);
        grant.require_settled().await?;
        next.as_mut().await.context("watcher closed")?
    }).await.context("waiting for the access wake after the marker grant settled")??;
    assert_eq!(delivery.doc_id, pending.doc_id);
    assert!(!interrupt_parent_owed(&node, user.did(), session).await?);
    assert_eq!(
        lifecycle.claim_with_identity().await?,
        ClaimOutcome::Claimed
    );
    assert_eq!(
        lifecycle.request().interrupt_generation,
        Some(marker.generation)
    );
    drop(lifecycle);
    node.shutdown().await?;
    Ok(())
}
