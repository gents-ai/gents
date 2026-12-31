use std::fs;
use std::sync::Arc;

use super::super::*;
use super::{create_fresh_1_0_home, store_bytes, TestResult};
use crate::local::backend_protection::{write_provenance_marker_for_lineage, PROVENANCE_MARKER};
use crate::local::document_acp::{
    self, Deployment, DocumentAcp, HeldKeys, PendingHandover, PendingSwitch, SharedDevice,
    VeraConnection, VeraDeploymentAnchor,
};
use crate::local::home;

fn synthetic_deployment(
    connection: VeraConnection,
    pending: Option<PendingSwitch>,
    handover: bool,
) -> Deployment {
    let keys = (!connection.is_external()).then_some(HeldKeys::Sealed);
    Deployment {
        consensus_key: "00".repeat(32),
        keys,
        connection,
        transport: None,
        listen: None,
        interface: None,
        dialable: None,
        devices: Vec::new(),
        membership: None,
        joined: false,
        pending,
        pending_handover: handover.then(|| PendingHandover {
            holder: "00".repeat(32),
            term: 2,
            certificate: serde_json::json!({}),
        }),
        pending_device_add: None,
        pending_pairing_grants: Vec::new(),
    }
}

#[nuclei::test]
async fn solo_vera_and_shared_vera_deployment_refusals_leave_home_byte_identical() -> TestResult {
    let fixture = create_fresh_1_0_home(19).await?;
    let mut legacy = read_manifest(&fixture.data)?.expect("manifest");
    legacy.contract_version = 2;
    legacy.lineage = 6;
    legacy.document_acp = DocumentAcp::Vera;
    write_manifest(&fixture.data, &legacy)?;
    fs::remove_file(fixture.data.join(PROVENANCE_MARKER))?;
    write_provenance_marker_for_lineage(
        &fixture.data,
        &fixture.key,
        6,
        storage::backends::DurabilityMode::Immediate,
    )
    .await?;

    let solo = synthetic_deployment(
        VeraConnection::Solo {
            sealed_bulletin: false,
        },
        None,
        false,
    );
    document_acp::record(&fixture.data, &solo)?;
    let before = store_bytes(&fixture.home)?;

    let auto = inspect_startup_admission(&fixture.data, InvocationMode::AutomaticOnStart, true);
    assert_eq!(auto.decision, StartupDecision::RefuseSoloVeraUnsupported);
    assert!(!home_admits_automatic_migration(&fixture.home));

    let explicit_ready =
        inspect_startup_admission(&fixture.data, InvocationMode::ExplicitMigrate, true);
    assert_eq!(
        explicit_ready.decision,
        StartupDecision::RefuseSoloVeraUnsupported
    );
    let explicit_no_signer =
        inspect_startup_admission(&fixture.data, InvocationMode::ExplicitMigrate, false);
    assert_eq!(
        explicit_no_signer.decision,
        StartupDecision::RefuseSoloVeraUnsupported
    );

    assert_eq!(store_bytes(&fixture.home)?, before);

    let lock = home::lock_store(&fixture.home, &fixture.data)?;
    let before_data = store_bytes(&fixture.data)?;
    let ctx = MigrationExecutionContext {
        store_key: Arc::new(fixture.key.clone_for_test()),
        node_identity: Arc::clone(&fixture.node),
        user_custody_held: true,
        unreachable_owner_policy: UnreachableOwnerPolicy::FailClosed,
    };
    let expected_solo_verdict = if cfg!(feature = "vera") {
        DeploymentMigrationVerdict::RefuseSoloVeraUnsupported
    } else {
        DeploymentMigrationVerdict::RefuseVeraUnavailable
    };
    for mode in [
        InvocationMode::AutomaticOnStart,
        InvocationMode::ExplicitMigrate,
    ] {
        let solo_err = execute_staged_migration(&fixture.data, &lock, mode, &ctx)
            .await
            .expect_err("Solo Vera must fail closed before disk mutation");
        assert!(matches!(
            solo_err,
            StoreMigrationError::DeploymentRefused(v) if v == expected_solo_verdict
        ));
        assert!(load_journal(&fixture.data)?.is_none());
        assert_eq!(store_bytes(&fixture.data)?, before_data);
    }

    let account = fixture.owner.clone();
    let backup_addr: std::net::SocketAddr = "127.0.0.1:9999".parse()?;
    let anchor = VeraDeploymentAnchor {
        host_node: fixture.node.did().to_owned(),
        group: "grp-1".to_owned(),
        account: account.clone(),
        deployment: 1,
        consensus_key: "00".repeat(32),
        genesis_id: [0u8; 32],
        finality_transition: None,
        rpc_urls: vec!["http://127.0.0.1:9998".to_owned()],
    };
    let shared_cases = [
        synthetic_deployment(
            VeraConnection::Shared {
                account: account.clone(),
                device: SharedDevice::Active,
            },
            None,
            false,
        ),
        synthetic_deployment(
            VeraConnection::Shared {
                account: account.clone(),
                device: SharedDevice::Backup {
                    active: backup_addr,
                },
            },
            None,
            false,
        ),
        synthetic_deployment(
            VeraConnection::Shared {
                account: account.clone(),
                device: SharedDevice::ExternalHost {
                    rpc_urls: vec!["http://127.0.0.1:9998".to_owned()],
                    deployment: 1,
                    consensus_key: "00".repeat(32),
                    finality_transition: None,
                },
            },
            None,
            false,
        ),
        synthetic_deployment(
            VeraConnection::Shared {
                account: account.clone(),
                device: SharedDevice::ExternalFollower {
                    rpc_urls: vec!["http://127.0.0.1:9998".to_owned()],
                    anchor: Box::new(anchor),
                    device_registration: None,
                },
            },
            None,
            false,
        ),
        synthetic_deployment(
            VeraConnection::Shared {
                account: account.clone(),
                device: SharedDevice::Active,
            },
            Some(PendingSwitch::Active),
            false,
        ),
        synthetic_deployment(
            VeraConnection::Shared {
                account,
                device: SharedDevice::Active,
            },
            None,
            true,
        ),
    ];

    for dep in shared_cases {
        let dep_path = fixture.data.join(document_acp::DEPLOYMENT_RECORD);
        if dep_path.exists() {
            fs::remove_file(&dep_path)?;
        }
        document_acp::record(&fixture.data, &dep)?;
        let before_shared = store_bytes(&fixture.data)?;
        for mode in [
            InvocationMode::AutomaticOnStart,
            InvocationMode::ExplicitMigrate,
        ] {
            let insp = inspect_startup_admission(&fixture.data, mode, true);
            assert_eq!(insp.decision, StartupDecision::RefuseSharedVeraUnsupported);
            let err = execute_staged_migration(&fixture.data, &lock, mode, &ctx)
                .await
                .expect_err("Shared Vera must always fail closed");
            assert!(matches!(err, StoreMigrationError::DeploymentRefused(_)));
            assert_eq!(store_bytes(&fixture.data)?, before_shared);
        }
    }
    drop(lock);
    Ok(())
}

#[nuclei::test]
async fn earlier_version_vera_record_surfaces_document_acp_error_byte_identically() -> TestResult {
    let fixture = super::create_fresh_1_0_home(96).await?;
    let record_path = fixture.data.join(document_acp::DEPLOYMENT_RECORD);
    let old_record = br#"{"consensus_key":"recorded","connection":{"role":"solo"}}"#.to_vec();
    fs::write(&record_path, &old_record)?;
    let before = store_bytes(&fixture.data)?;

    let err =
        admit_startup_store(&fixture.data).expect_err("earlier-version Vera record must fail");
    assert!(
        matches!(
            err,
            StoreMigrationError::DocumentAcp(
                document_acp::DocumentAcpError::OldEmbeddedHome { .. }
            )
        ),
        "unexpected error: {err:?}"
    );
    assert!(
        err.to_string().contains("earlier version of Gents"),
        "{err}"
    );
    assert_eq!(store_bytes(&fixture.data)?, before);
    Ok(())
}
