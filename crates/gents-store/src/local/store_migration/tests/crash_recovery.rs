use std::fs;
use std::sync::Arc;

use gents_protocol::schemas::HomePolicyIds;

use super::super::journal::save_journal;
use super::super::*;
use super::{create_as, create_fresh_1_0_home, open_encrypted_node, store_bytes, TestResult};
use crate::local::backend_protection::{
    write_provenance_marker_for_lineage, ProtectedBackendStore, LINEAGE_VERSION, PROVENANCE_MARKER,
};
use crate::local::document_acp::DocumentAcp;
use crate::local::home;

#[nuclei::test]
async fn staged_migration_preserves_source_on_failure_and_resumes_every_crash_boundary(
) -> TestResult {
    let fixture = create_fresh_1_0_home(61).await?;

    assert!(matches!(
        begin_staged_migration(
            &fixture.data,
            LINEAGE_VERSION,
            LINEAGE_VERSION + 1,
            ChangeKind::IdentityDerivationChange,
        ),
        Err(StoreMigrationError::ChangeNotStaged {
            kind: ChangeKind::IdentityDerivationChange
        })
    ));
    assert!(matches!(
        begin_staged_migration(
            &fixture.data,
            LINEAGE_VERSION,
            LINEAGE_VERSION + 1,
            ChangeKind::NewCollection,
        ),
        Err(StoreMigrationError::ChangeNotStaged {
            kind: ChangeKind::NewCollection
        })
    ));
    assert!(load_journal(&fixture.data)?.is_none());

    let before = store_bytes(&fixture.data)?;
    begin_staged_migration(
        &fixture.data,
        LINEAGE_VERSION,
        LINEAGE_VERSION + 1,
        ChangeKind::AdditiveNullableField,
    )?;
    let failed =
        run_staged_migration::<_, _, StoreMigrationError>(&fixture.data, |_, stage| async move {
            fs::write(stage.join("partial"), b"incomplete")?;
            Err(StoreMigrationError::Io(std::io::Error::other(
                "simulated staging failure",
            )))
        })
        .await;
    assert!(failed.is_err());
    assert!(!staging_path(&fixture.data).exists());
    assert_eq!(store_bytes(&fixture.data)?, before);
    assert!(matches!(
        finish_staged_migration(&fixture.data, true),
        Err(StoreMigrationError::CannotFinish { .. })
    ));

    let ids = HomePolicyIds::node_store();
    for crash_after_renames in 0..=2 {
        let crash_home = create_fresh_1_0_home(70 + crash_after_renames as u8).await?;
        let target_lineage = LINEAGE_VERSION + 1;
        begin_staged_migration(
            &crash_home.data,
            LINEAGE_VERSION,
            target_lineage,
            ChangeKind::AdditiveNullableField,
        )?;
        let stage = staging_path(&crash_home.data);
        fs::create_dir(&stage)?;
        copy_store_tree(&crash_home.data, &stage)?;
        fs::remove_file(stage.join(PROVENANCE_MARKER))?;
        write_manifest(
            &stage,
            &StoreManifest::for_migrated_store(
                LINEAGE_VERSION,
                target_lineage,
                DocumentAcp::Local,
                ManifestPolicyIds::from_home_policy_ids(ids),
                "crash-resume-fingerprint".to_owned(),
            ),
        )?;
        write_provenance_marker_for_lineage(
            &stage,
            &crash_home.key,
            target_lineage,
            storage::backends::DurabilityMode::Immediate,
        )
        .await?;
        save_journal(
            &crash_home.data,
            &StagedMigrationJournal {
                version: MIGRATION_JOURNAL_VERSION,
                from_lineage: LINEAGE_VERSION,
                to_lineage: target_lineage,
                change_kind: ChangeKind::AdditiveNullableField,
                phase: MigrationPhase::Verified,
                source_digest: None,
            },
            false,
        )?;
        if crash_after_renames >= 1 {
            fs::rename(&crash_home.data, retired_path(&crash_home.data))?;
        }
        if crash_after_renames >= 2 {
            fs::rename(&stage, &crash_home.data)?;
        }

        run_staged_migration::<_, _, StoreMigrationError>(&crash_home.data, |_, _| async {
            panic!("resuming after verification must not restage")
        })
        .await?;

        assert!(matches!(
            finish_staged_migration(&crash_home.data, false),
            Err(StoreMigrationError::CannotFinish { .. })
        ));
        assert!(retired_path(&crash_home.data).exists());
        finish_staged_migration(&crash_home.data, true)?;
        assert!(!retired_path(&crash_home.data).exists());
        assert!(load_journal(&crash_home.data)?.is_none());
        let manifest = read_manifest(&crash_home.data)?.expect("manifest after resume");
        assert_eq!(manifest.lineage, target_lineage);
        assert_eq!(manifest.migrated_from, Some(LINEAGE_VERSION));
    }

    Ok(())
}

#[nuclei::test]
async fn retire_source_crash_with_absent_data_dir_resumes_cleanly_on_next_start() -> TestResult {
    let fixture = create_fresh_1_0_home(88).await?;
    let stage = staging_path(&fixture.data);
    fs::create_dir(&stage)?;
    copy_store_tree(&fixture.data, &stage)?;

    let mut stage_manifest = read_manifest(&stage)?.expect("stage manifest");
    stage_manifest.migrated_from = Some(4);
    write_manifest(&stage, &stage_manifest)?;

    fs::rename(&fixture.data, retired_path(&fixture.data))?;
    save_journal(
        &fixture.data,
        &StagedMigrationJournal {
            version: MIGRATION_JOURNAL_VERSION,
            from_lineage: 4,
            to_lineage: LINEAGE_VERSION,
            change_kind: ChangeKind::PolicyIdOrRuleChange,
            phase: MigrationPhase::Verified,
            source_digest: None,
        },
        true,
    )?;
    assert!(!fixture.data.exists());

    let inspection =
        inspect_startup_admission(&fixture.data, InvocationMode::AutomaticOnStart, true);
    assert_eq!(inspection.status, StoreStatus::Absent);
    assert_eq!(inspection.journal, JournalState::Verified);
    assert_eq!(inspection.decision, StartupDecision::ResumeStagedMigration);
    assert!(home_admits_automatic_migration(&fixture.home));

    let lock =
        home::acquire_store_at(&fixture.home, &fixture.data, std::time::Duration::ZERO).await?;
    let ctx = MigrationExecutionContext {
        store_key: Arc::new(fixture.key.clone_for_test()),
        node_identity: Arc::clone(&fixture.node),
        user_custody_held: true,
        unreachable_owner_policy: UnreachableOwnerPolicy::FailClosed,
    };
    let report =
        execute_staged_migration(&fixture.data, &lock, InvocationMode::AutomaticOnStart, &ctx)
            .await?;
    assert!(report.is_none());
    assert!(fixture.data.is_dir());

    let preflight = ProtectedBackendStore::open(&fixture.data, &fixture.key, &lock)
        .await?
        .check_compatibility(&fixture.key, None)
        .await?
        .preflight(&fixture.key, &fixture.node, DocumentAcp::Local)
        .await?;
    drop(preflight);
    assert!(!retired_path(&fixture.data).exists());
    assert!(load_journal(&fixture.data)?.is_none());
    drop(lock);
    Ok(())
}

#[nuclei::test]
async fn verification_or_custody_failure_cleans_stage_and_leaves_source_byte_identical(
) -> TestResult {
    let fixture = create_fresh_1_0_home(89).await?;
    let src = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    let _bad_agent = create_as(
        &src,
        &fixture.owner,
        "Agent",
        &format!(
            r#"mutation {{ create_Agent(input: {{ agent_did: "did:key:z6MkForgedAgent", creation_nonce: "not-a-valid-nonce", node_did: "{}", display_name: "Bad", enabled: true }}) {{ _docID }} }}"#,
            fixture.node.did()
        ),
    )
    .await?;
    src.shutdown().await?;
    drop(src);
    home::wait_for_engine_release(&fixture.data).await?;

    let mut legacy = read_manifest(&fixture.data)?.expect("manifest");
    legacy.contract_version = 1;
    legacy.lineage = 4;
    write_manifest(&fixture.data, &legacy)?;
    fs::remove_file(fixture.data.join(PROVENANCE_MARKER))?;
    write_provenance_marker_for_lineage(
        &fixture.data,
        &fixture.key,
        4,
        storage::backends::DurabilityMode::Immediate,
    )
    .await?;

    let before = store_bytes(&fixture.data)?;
    let lock = home::lock_store(&fixture.home, &fixture.data)?;
    let ctx = MigrationExecutionContext {
        store_key: Arc::new(fixture.key.clone_for_test()),
        node_identity: Arc::clone(&fixture.node),
        user_custody_held: true,
        unreachable_owner_policy: UnreachableOwnerPolicy::FailClosed,
    };
    let err =
        execute_staged_migration(&fixture.data, &lock, InvocationMode::AutomaticOnStart, &ctx)
            .await
            .expect_err("invalid agent nonce must fail closed");
    assert!(matches!(
        err,
        StoreMigrationError::OwnerCustodyRefused {
            verdict: CustodyVerdict::RefuseInvalidAgentNonce,
            ..
        }
    ));
    assert!(!staging_path(&fixture.data).exists());
    assert!(!retired_path(&fixture.data).exists());
    assert!(load_journal(&fixture.data)?.is_none());
    assert_eq!(store_bytes(&fixture.data)?, before);
    drop(lock);
    Ok(())
}

#[nuclei::test]
async fn stale_source_digest_invalidates_verified_stage_and_restages_cleanly() -> TestResult {
    let fixture = create_fresh_1_0_home(92).await?;
    let target_lineage = LINEAGE_VERSION + 1;
    let initial_digest = super::super::fs_ops::compute_source_digest(&fixture.data)?;
    begin_staged_migration(
        &fixture.data,
        LINEAGE_VERSION,
        target_lineage,
        ChangeKind::AdditiveNullableField,
    )?;
    let stage = staging_path(&fixture.data);
    fs::create_dir(&stage)?;
    copy_store_tree(&fixture.data, &stage)?;
    fs::write(stage.join("stale-marker"), b"old-stage")?;
    save_journal(
        &fixture.data,
        &StagedMigrationJournal {
            version: MIGRATION_JOURNAL_VERSION,
            from_lineage: LINEAGE_VERSION,
            to_lineage: target_lineage,
            change_kind: ChangeKind::AdditiveNullableField,
            phase: MigrationPhase::Verified,
            source_digest: Some(initial_digest),
        },
        false,
    )?;

    fs::write(
        fixture.data.join("incumbent-write"),
        b"mutated-by-older-binary",
    )?;

    let restaged = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let restaged_flag = Arc::clone(&restaged);
    run_staged_migration::<_, _, StoreMigrationError>(&fixture.data, move |src, dst| {
        let flag = Arc::clone(&restaged_flag);
        async move {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            copy_store_tree(&src, &dst)?;
            Ok(())
        }
    })
    .await?;

    assert!(restaged.load(std::sync::atomic::Ordering::SeqCst));
    assert!(!fixture.data.join("stale-marker").exists());
    assert!(fixture.data.join("incumbent-write").exists());
    finish_staged_migration(&fixture.data, true)?;
    Ok(())
}

#[nuclei::test]
async fn mismatched_store_lock_is_refused_before_migration() -> TestResult {
    let fixture = create_fresh_1_0_home(93).await?;
    let other = create_fresh_1_0_home(94).await?;
    let wrong_lock = home::lock_store(&other.home, &other.data)?;
    let ctx = MigrationExecutionContext {
        store_key: Arc::new(fixture.key.clone_for_test()),
        node_identity: Arc::clone(&fixture.node),
        user_custody_held: true,
        unreachable_owner_policy: UnreachableOwnerPolicy::FailClosed,
    };
    let err = execute_staged_migration(
        &fixture.data,
        &wrong_lock,
        InvocationMode::AutomaticOnStart,
        &ctx,
    )
    .await
    .expect_err("wrong lock must fail closed");
    assert!(matches!(err, StoreMigrationError::LockMismatch { .. }));
    drop(wrong_lock);
    Ok(())
}
