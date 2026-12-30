use std::fs;

use gents_protocol::operations::install_repair::IncompatibleStoreKind;
use gents_protocol::schemas::HomePolicyIds;

use super::super::*;
use super::{assert_refused_byte_identical, create_fresh_1_0_home, TestResult};
use crate::local::backend_protection::{
    refuse_other_lineage, write_provenance_marker_for_lineage, BackendProtectionError,
    ProtectedBackendStore, LINEAGE_VERSION, PROVENANCE_MARKER,
};
use crate::local::document_acp::DocumentAcp;
use crate::local::home;
use crate::local::store_compat::{self, check_home_store, StoreCompatibility};

#[nuclei::test]
async fn a_version_3_home_is_refused_byte_identical() -> TestResult {
    let fixture = create_fresh_1_0_home(12).await?;
    let mut manifest = read_manifest(&fixture.data)?.expect("1.0 store manifest written");
    manifest.lineage = 3;
    write_manifest(&fixture.data, &manifest)?;
    fs::remove_file(fixture.data.join(PROVENANCE_MARKER))?;
    write_provenance_marker_for_lineage(
        &fixture.data,
        &fixture.key,
        3,
        storage::backends::DurabilityMode::Immediate,
    )
    .await?;
    assert!(fixture.data.join(".gents-private-backend-v3").is_file());
    assert_refused_byte_identical(
        &fixture.home,
        &fixture.data,
        IncompatibleStoreKind::OtherVersionSchema,
        true,
    )
    .await
}

#[nuclei::test]
async fn fresh_1_0_store_writes_typed_manifest_and_refuses_incompatible_homes_byte_identically(
) -> TestResult {
    let fixture = create_fresh_1_0_home(11).await?;
    let expected_ids = HomePolicyIds::node_store();
    let manifest = read_manifest(&fixture.data)?.expect("1.0 store manifest written");
    assert_eq!(manifest.contract_version, STORE_CONTRACT_VERSION);
    assert_eq!(manifest.lineage, LINEAGE_VERSION);
    assert_eq!(manifest.storage_backend, STORAGE_BACKEND_REGOLITH);
    assert_eq!(manifest.document_acp, DocumentAcp::Local);
    assert_eq!(
        manifest.policy_ids,
        ManifestPolicyIds::from_home_policy_ids(expected_ids)
    );
    assert_eq!(
        manifest.schema_fingerprint,
        store_compat::fingerprint(expected_ids)
    );
    assert_eq!(manifest.migrated_from, None);

    refuse_other_lineage(&fixture.data)?;
    assert_eq!(
        check_home_store(&fixture.home).await?,
        StoreCompatibility::Compatible
    );

    let original_manifest_bytes = fs::read(manifest_path(&fixture.data))?;
    let original_marker_bytes = fs::read(fixture.data.join(PROVENANCE_MARKER))?;

    for unknown in [".gents-private-backend-vx", ".gents-private-backend-v03"] {
        fs::remove_file(fixture.data.join(PROVENANCE_MARKER))?;
        fs::write(fixture.data.join(unknown), &original_marker_bytes)?;
        assert_refused_byte_identical(
            &fixture.home,
            &fixture.data,
            IncompatibleStoreKind::ForeignVersion,
            false,
        )
        .await?;
        fs::remove_file(fixture.data.join(unknown))?;
        fs::write(fixture.data.join(PROVENANCE_MARKER), &original_marker_bytes)?;
    }

    let older_marker = format!("{MARKER_PREFIX}{}", LINEAGE_VERSION - 1);
    let mut older_manifest = manifest.clone();
    older_manifest.lineage = LINEAGE_VERSION - 1;
    write_manifest(&fixture.data, &older_manifest)?;
    fs::rename(
        fixture.data.join(PROVENANCE_MARKER),
        fixture.data.join(&older_marker),
    )?;
    assert_refused_byte_identical(
        &fixture.home,
        &fixture.data,
        IncompatibleStoreKind::OtherVersionSchema,
        true,
    )
    .await?;
    let mut legacy_manifest = older_manifest.clone();
    legacy_manifest.contract_version = STORE_CONTRACT_VERSION - 1;
    write_manifest(&fixture.data, &legacy_manifest)?;
    assert_refused_byte_identical(
        &fixture.home,
        &fixture.data,
        IncompatibleStoreKind::OtherVersionSchema,
        true,
    )
    .await?;
    fs::rename(
        fixture.data.join(&older_marker),
        fixture.data.join(PROVENANCE_MARKER),
    )?;

    fs::write(
        manifest_path(&fixture.data),
        serde_json::to_vec(&serde_json::json!({
            "contract_version": 2,
            "lineage": LINEAGE_VERSION,
            "storage_backend": STORAGE_BACKEND_REGOLITH,
            "document_acp": "local",
            "policy_ids": {
                "household": manifest.policy_ids.household,
                "legacy_policy": "legacy-removed-policy",
                "client_journal": manifest.policy_ids.client_journal,
                "tool_file_change": manifest.policy_ids.tool_file_change,
            },
            "schema_fingerprint": manifest.schema_fingerprint,
        }))?,
    )?;
    assert_refused_byte_identical(
        &fixture.home,
        &fixture.data,
        IncompatibleStoreKind::OtherVersionSchema,
        true,
    )
    .await?;
    fs::write(manifest_path(&fixture.data), &original_manifest_bytes)?;

    let newer_marker = format!("{MARKER_PREFIX}{}", LINEAGE_VERSION + 1);
    fs::rename(
        fixture.data.join(PROVENANCE_MARKER),
        fixture.data.join(&newer_marker),
    )?;
    assert_refused_byte_identical(
        &fixture.home,
        &fixture.data,
        IncompatibleStoreKind::ForeignVersion,
        false,
    )
    .await?;
    fs::rename(
        fixture.data.join(&newer_marker),
        fixture.data.join(PROVENANCE_MARKER),
    )?;

    fs::write(
        manifest_path(&fixture.data),
        serde_json::to_vec(&serde_json::json!({
            "contract_version": STORE_CONTRACT_VERSION + 1,
            "lineage": LINEAGE_VERSION,
            "future_field": "kept-intact"
        }))?,
    )?;
    assert_refused_byte_identical(
        &fixture.home,
        &fixture.data,
        IncompatibleStoreKind::ForeignVersion,
        false,
    )
    .await?;

    fs::write(manifest_path(&fixture.data), b"{not valid json")?;
    assert_refused_byte_identical(
        &fixture.home,
        &fixture.data,
        IncompatibleStoreKind::UnsupportedOrCorrupt,
        true,
    )
    .await?;

    let mut foreign_backend = manifest.clone();
    foreign_backend.storage_backend = "other-kv".to_owned();
    write_manifest(&fixture.data, &foreign_backend)?;
    assert_refused_byte_identical(
        &fixture.home,
        &fixture.data,
        IncompatibleStoreKind::UnsupportedOrCorrupt,
        true,
    )
    .await?;

    write_manifest(&fixture.data, &older_manifest)?;
    assert_refused_byte_identical(
        &fixture.home,
        &fixture.data,
        IncompatibleStoreKind::UnsupportedOrCorrupt,
        true,
    )
    .await?;

    fs::remove_file(manifest_path(&fixture.data))?;
    assert_refused_byte_identical(
        &fixture.home,
        &fixture.data,
        IncompatibleStoreKind::UnknownLineage,
        true,
    )
    .await?;
    let lock = home::lock_store(&fixture.home, &fixture.data)?;
    let opened = ProtectedBackendStore::open(&fixture.data, &fixture.key, &lock).await;
    assert!(matches!(
        opened,
        Err(BackendProtectionError::MissingProvenance)
    ));
    drop(lock);
    Ok(())
}
