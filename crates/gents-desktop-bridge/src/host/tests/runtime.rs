use std::sync::Arc;

use nuclei::sync::CancellationToken;
use serde_json::json;

use super::super::{protocol, ClientHost};

#[nuclei::test]
async fn runtime_location_accepts_a_saved_runtime_without_connecting() {
    use crate::client_runtime::ClientRuntime;
    use gents_store::client_journal::paths::DesktopPaths;

    let directory = tempfile::tempdir().unwrap();
    let paths = DesktopPaths::from_root(directory.path());
    let connection = gents_protocol::runtime_connection::RuntimeConnection {
        node_did: "did:paired".into(),
        label: "Remote runtime".into(),
        graphql: "http://127.0.0.1:1/api/v0/graphql".into(),
        local_node_home: None,
        access_request: None,
        access_state: None,
    };
    std::fs::write(
        paths.runtime_directory_path(),
        json!({"connections": [connection]}).to_string(),
    )
    .unwrap();
    let core = Arc::new(
        ClientRuntime::start_with_paths_and_options(
            paths,
            crate::client_test_support::file_journal_options(),
        )
        .await
        .unwrap(),
    );
    let host = ClientHost::new(core.clone());
    assert_eq!(
        host.execute(
            protocol::ClientCommand::RuntimeIsLocal {
                node_did: "did:paired".into()
            },
            &crate::host::approvals::AttachmentApprovals::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap(),
        false
    );
    assert!(host.require_configured_runtime("did:paired").await.is_ok());
    core.shutdown().await.unwrap();
}

#[nuclei::test]
async fn private_snapshot_and_paired_model_settings_use_the_authenticated_client_endpoint() {
    let served = crate::tests::support::served_desktop().await;
    let core = served.core.clone();
    core.stop_observer_for_test().await;
    let requester = core.node_identity().did().to_owned();
    let node = served.node_did().to_owned();

    // Model settings are read as the User over the paired runtime's
    // authenticated GraphQL; the served runtime refuses any other actor.
    let host = ClientHost::new(core.clone());
    let settings = host
        .execute(
            protocol::ClientCommand::InferenceSetupState {
                node_did: node.clone(),
            },
            &crate::host::approvals::AttachmentApprovals::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(settings["nodeDid"], node.as_str());
    assert!(settings["agentConfigs"]
        .as_array()
        .is_some_and(|agents| !agents.is_empty()));
    host.require_configured_runtime(&node).await.unwrap();

    let user = ::identity::Did::new(&requester).unwrap();
    gents_store::identity::GrantSet::OperatorUser
        .grant(&served.runtime.runtime_access(), &user)
        .await
        .unwrap();
    gents_store::identity::GrantSet::HouseholdOwner
        .revoke(&served.runtime.runtime_access(), &user)
        .await
        .unwrap();
    core.refresh_node(&node).await.unwrap();
    let result = host
        .execute(
            protocol::ClientCommand::Snapshot {},
            &crate::host::approvals::AttachmentApprovals::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let deployments = result["client"]["deployments"].as_array().unwrap();
    let [_deployment] = deployments.as_slice() else {
        panic!("one paired runtime: {result}")
    };
    assert!(result["bootstrap"]["desktopHome"]
        .as_str()
        .unwrap()
        .is_empty());
    assert!(!host.policy.snapshot_grants.config_read);
    assert!(!host.policy.snapshot_grants.runtime_admin);
    drop(host);
    drop(core);
    served.shutdown().await;
}
