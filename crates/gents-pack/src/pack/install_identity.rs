use std::path::Path;
use std::sync::Arc;

use gents_store::identity::{
    plan_verified_pack_identity_binding, NodeIdentity, PackIdentityBinding, PackIdentityError,
};
use gents_store::local::home::{load_home_node_identity, HomeNodeIdentityError};

use super::archive::PackArchive;
use super::home_install::read_home_install_record;
use super::PackManifest;

/// Why an install could not decide the identity it would record: the
/// decision itself ([`PackIdentityError`]), or the prior record it must read
/// first.
#[derive(Debug, thiserror::Error)]
pub enum InstallIdentityError {
    #[error(transparent)]
    Identity(#[from] PackIdentityError),
    #[error("reading the prior install record of {coordinate:?}")]
    PriorRecord {
        coordinate: String,
        #[source]
        source: anyhow::Error,
    },
}

/// What a pack manifest declares that only DefraDB can hold: config documents
/// and the graph schemas whose collections an install publishes. A collection
/// the node already had is still declared here, so a schema-only pack binds
/// whether or not its install created the collections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackResources {
    pub has_documents: bool,
    pub has_collections: bool,
}

impl PackResources {
    pub fn of(archive: &PackArchive) -> Self {
        Self::of_manifest(archive.manifest())
    }

    fn of_manifest(manifest: &PackManifest) -> Self {
        Self {
            has_documents: manifest.has_documents(),
            has_collections: !crate::pack::sdl_paths(manifest).is_empty(),
        }
    }

    pub fn acts_on_defradb(self) -> bool {
        self.has_documents || self.has_collections
    }
}

/// The node custody a home offers a pack identity derivation: the node key it
/// records, or none at all. Loading it once serves every record of a listing.
pub enum HomeCustody {
    Node(Arc<dyn NodeIdentity>),
    NoNode,
}

/// The pack's own identity as its installation record stores it. A record
/// written before pack identities existed reads as `NotApplicable`, which owns
/// as little as an assets-only pack's record does.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum InstallationIdentity {
    Bound {
        coordinate: String,
        install_nonce: String,
        pack_did: String,
    },
    NotApplicable,
}

impl Default for InstallationIdentity {
    fn default() -> Self {
        Self::NotApplicable
    }
}

impl InstallationIdentity {
    pub fn binding(&self) -> Option<PackIdentityBinding> {
        match self {
            Self::Bound {
                coordinate,
                install_nonce,
                pack_did,
            } => Some(PackIdentityBinding {
                coordinate: coordinate.clone(),
                install_nonce: install_nonce.clone(),
                pack_did: pack_did.clone(),
            }),
            Self::NotApplicable => None,
        }
    }

    pub fn of_binding(binding: PackIdentityBinding) -> Self {
        Self::Bound {
            coordinate: binding.coordinate,
            install_nonce: binding.install_nonce,
            pack_did: binding.pack_did,
        }
    }
}

/// [`load_home_node_identity`], with a home that holds no node as a value
/// rather than a failure: an assets-only pack installs into such a home.
pub fn load_home_custody(home: &Path) -> Result<HomeCustody, PackIdentityError> {
    match load_home_node_identity(home) {
        Ok(node) => Ok(HomeCustody::Node(node)),
        Err(HomeNodeIdentityError::NoHomeNode { .. }) => Ok(HomeCustody::NoNode),
        Err(source) => Err(PackIdentityError::HomeCustody {
            home: home.to_path_buf(),
            source,
        }),
    }
}

/// Re-derives a persisted binding against `custody`, refusing a record whose
/// DID another key derives. A home that holds no node wrote no binding to
/// verify, so a record there keeps what it says.
pub fn verify_binding(
    custody: &HomeCustody,
    binding: &PackIdentityBinding,
) -> Result<PackIdentityBinding, PackIdentityError> {
    match custody {
        HomeCustody::Node(node) => {
            plan_verified_pack_identity_binding(node.as_ref(), &binding.coordinate, Some(binding))
        }
        HomeCustody::NoNode => Ok(binding.clone()),
    }
}

/// The identity an install or upgrade records, decided before it publishes a
/// collection or commits a document (Lean `planInstallationIdentity`): an
/// invalid coordinate is refused, a recorded binding is kept if the runtime
/// still derives its DID, a pack with no DefraDB resource records none in any
/// home, and anything else binds a fresh nonce or is refused for want of an
/// exportable root.
///
/// This is the only site that decides an installation identity: the document
/// install, the install flow and the hosted session all call it, and the
/// hosted session calls it before it publishes the graph's schemas. `home` is
/// the home the install would write its record in, and `None` when it writes
/// none, which records nothing.
pub fn decide_install_identity(
    home: Option<&Path>,
    held: Option<&dyn NodeIdentity>,
    coordinate: &str,
    resources: PackResources,
) -> Result<InstallationIdentity, InstallIdentityError> {
    let Some(home) = home else {
        return Ok(InstallationIdentity::NotApplicable);
    };
    if !gents_store::identity::is_valid_pack_coordinate(coordinate) {
        return Err(PackIdentityError::InvalidCoordinate {
            coordinate: coordinate.to_owned(),
        }
        .into());
    }
    let prior = read_home_install_record(home, coordinate)
        .map_err(|source| InstallIdentityError::PriorRecord {
            coordinate: coordinate.to_owned(),
            source,
        })?
        .as_ref()
        .and_then(|record| record.pack_identity.binding());
    if prior.is_none() && !resources.acts_on_defradb() {
        return Ok(InstallationIdentity::NotApplicable);
    }
    let planned = match held {
        Some(runtime) => plan_verified_pack_identity_binding(runtime, coordinate, prior.as_ref()),
        None => match load_home_custody(home)? {
            HomeCustody::Node(runtime) => {
                plan_verified_pack_identity_binding(runtime.as_ref(), coordinate, prior.as_ref())
            }
            HomeCustody::NoNode => Err(PackIdentityError::HomeHoldsNoNode {
                coordinate: coordinate.to_owned(),
                home: home.to_path_buf(),
            }),
        },
    }?;
    Ok(InstallationIdentity::of_binding(planned))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::home_install::write_home_install;
    use crate::pack::HomePackInstall;
    use gents_store::identity::{
        derive_pack_did, provision_pack_identity, KeyIdentity, RegisteredIdentity,
    };

    /// A home as `gents init` leaves it, whose recorded key this returns, so a
    /// decision that loads custody and one handed the same runtime agree.
    fn home_with_key() -> (tempfile::TempDir, Arc<KeyIdentity>, std::path::PathBuf) {
        let home = crate::test_support::initialized_home("node");
        let key_path = gents_store::local::home::default_key_path(home.path(), "node");
        let key = KeyIdentity::load_existing(&key_path, None).unwrap();
        (home, Arc::new(key), key_path)
    }

    /// Gives `home` the custody `key_path` names, so a decision that loads
    /// custody finds the same node a held runtime is.
    fn record_custody(home: &Path, node_did: &str, key_path: &Path) {
        gents_store::local::home::write_init_config(
            home,
            &gents_store::local::home::StoredInitConfig::<String, String> {
                home: home.display().to_string(),
                node_name: "node".into(),
                node_did: node_did.to_owned(),
                key_path: Some(key_path.display().to_string()),
                identity_backend: Some("file".into()),
                keychain_label: None,
                secure_enclave_label: None,
                tool_package: None,
                tool_ceiling: "readonly".into(),
                tool_root: None,
                store_encryption: None,
                document_acp: Default::default(),
                client_identity: None,
                registry: None,
            },
        )
        .unwrap();
    }

    /// An install record whose identity is `binding`, stored under
    /// `coordinate` whatever coordinate the binding itself names.
    fn recorded(home: &Path, coordinate: &str, binding: PackIdentityBinding) {
        write_home_install(
            home,
            &HomePackInstall {
                coordinate: coordinate.to_owned(),
                version: "1.0.0".into(),
                digest: format!("sha256:{}", "a".repeat(64)),
                has_documents: false,
                assets: String::new(),
                dependency_assets: Vec::new(),
                plugins: Vec::new(),
                installed_at: "2026-01-01T00:00:00Z".into(),
                installed_via: None,
                source: None,
                source_history: Vec::new(),
                created_collections: Vec::new(),
                pack_identity: InstallationIdentity::of_binding(binding),
            },
        )
        .unwrap();
    }

    fn bound(binding: PackIdentityBinding) -> PackIdentityBinding {
        PackIdentityBinding {
            coordinate: binding.coordinate,
            install_nonce: binding.install_nonce,
            pack_did: binding.pack_did,
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum RecordedBindingKind {
        Absent,
        MatchingDerived,
        ForeignNodeDerived,
        OtherPackDerived,
        WrongCoordinate,
        InvalidNonce,
        InvalidDid,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum InstallationIdentityOutcome {
        KeptRecorded,
        BoundFresh,
        NotApplicable,
        RefusedInvalidCoordinate,
        RefusedInvalidBinding,
        RefusedDerivationUnavailable,
        RefusedIdentityMismatch,
    }

    fn outcome(
        home: &Path,
        held: Option<&dyn NodeIdentity>,
        coordinate: &str,
        resources: PackResources,
        prior: Option<&PackIdentityBinding>,
    ) -> InstallationIdentityOutcome {
        match decide_install_identity(Some(home), held, coordinate, resources) {
            Ok(InstallationIdentity::NotApplicable) => InstallationIdentityOutcome::NotApplicable,
            Ok(InstallationIdentity::Bound { .. }) => match prior {
                Some(_) => InstallationIdentityOutcome::KeptRecorded,
                None => InstallationIdentityOutcome::BoundFresh,
            },
            Err(InstallIdentityError::Identity(PackIdentityError::InvalidCoordinate {
                ..
            })) => InstallationIdentityOutcome::RefusedInvalidCoordinate,
            Err(InstallIdentityError::Identity(PackIdentityError::InvalidBinding { .. })) => {
                InstallationIdentityOutcome::RefusedInvalidBinding
            }
            Err(InstallIdentityError::Identity(PackIdentityError::DerivationUnavailable {
                ..
            })) => InstallationIdentityOutcome::RefusedDerivationUnavailable,
            Err(InstallIdentityError::Identity(PackIdentityError::IdentityMismatch { .. })) => {
                InstallationIdentityOutcome::RefusedIdentityMismatch
            }
            Err(InstallIdentityError::Identity(PackIdentityError::HomeHoldsNoNode { .. })) => {
                InstallationIdentityOutcome::RefusedDerivationUnavailable
            }
            Err(other) => panic!("unexpected install identity error: {other}"),
        }
    }

    /// Replays `pack_identity_installation_identity` through the production
    /// decision, both when the caller holds the runtime and when the decision
    /// loads the home's custody, and both with and without a prior record.
    #[test]
    fn installation_identity_matches_lean_cases() {
        use gents_lean_vocab::families::pack_identity_installation_identity as family;

        let (home, local, key_path) = home_with_key();
        let foreign = KeyIdentity::load_or_create(&home.path().join("foreign.key"), None).unwrap();
        let nonexportable = RegisteredIdentity::from_registered_did(local.did(), None).unwrap();

        family::replay::<InstallationIdentityOutcome, RecordedBindingKind>(|input| {
            let prior = match input.recorded_kind {
                RecordedBindingKind::Absent => None,
                RecordedBindingKind::MatchingDerived => {
                    Some(provision_pack_identity(local.as_ref(), &input.coordinate).unwrap())
                }
                RecordedBindingKind::ForeignNodeDerived => {
                    Some(provision_pack_identity(&foreign, &input.coordinate).unwrap())
                }
                RecordedBindingKind::OtherPackDerived => {
                    let other = provision_pack_identity(local.as_ref(), "gents/other").unwrap();
                    Some(PackIdentityBinding {
                        coordinate: input.coordinate.clone(),
                        ..other
                    })
                }
                RecordedBindingKind::WrongCoordinate => {
                    Some(provision_pack_identity(local.as_ref(), "gents/other").unwrap())
                }
                RecordedBindingKind::InvalidNonce => Some(PackIdentityBinding {
                    coordinate: input.coordinate.clone(),
                    install_nonce: "short".to_owned(),
                    pack_did: local.did().to_owned(),
                }),
                RecordedBindingKind::InvalidDid => {
                    let valid = provision_pack_identity(local.as_ref(), &input.coordinate).unwrap();
                    Some(PackIdentityBinding {
                        pack_did: "not-a-did".to_owned(),
                        ..valid
                    })
                }
            };
            let directory = tempfile::tempdir().unwrap();
            record_custody(directory.path(), local.did(), &key_path);
            if let Some(prior) = &prior {
                if gents_store::identity::is_valid_pack_coordinate(&input.coordinate) {
                    recorded(directory.path(), &input.coordinate, bound(prior.clone()));
                }
            }
            let resources = PackResources {
                has_documents: input.has_documents,
                has_collections: input.has_collections,
            };
            let held: Option<&dyn NodeIdentity> = Some(if input.has_exportable_root {
                local.as_ref()
            } else {
                &nonexportable
            });
            let with_held = outcome(
                directory.path(),
                held,
                &input.coordinate,
                resources,
                prior.as_ref(),
            );
            if input.has_exportable_root {
                // The same decision, from the home's own custody.
                let from_home = outcome(
                    directory.path(),
                    None,
                    &input.coordinate,
                    resources,
                    prior.as_ref(),
                );
                assert_eq!(
                    with_held, from_home,
                    "a held runtime and the home's custody decide {} differently",
                    input.name
                );
            }
            family::InstallationIdentityOutput { outcome: with_held }
        });
    }

    /// A pack with no DefraDB resource records none, in a home with a node and
    /// in one without: there is nothing for an identity to own.
    #[test]
    fn a_pack_without_defradb_resources_records_none() {
        let (home, local, _key_path) = home_with_key();
        let bare = tempfile::tempdir().unwrap();
        for (directory, held) in [
            (home.path(), Some(local.as_ref() as &dyn NodeIdentity)),
            (bare.path(), None),
        ] {
            assert_eq!(
                decide_install_identity(
                    Some(directory),
                    held,
                    "fixture/assets_fixture",
                    PackResources {
                        has_documents: false,
                        has_collections: false,
                    },
                )
                .unwrap(),
                InstallationIdentity::NotApplicable
            );
        }
    }

    /// A pack that declares schemas binds even when its install created no
    /// collection, and a second install over the same home keeps that binding.
    #[test]
    fn a_schema_only_pack_binds_and_keeps_its_binding() {
        let (home, local, _key_path) = home_with_key();
        let resources = PackResources {
            has_documents: false,
            has_collections: true,
        };
        let first = decide_install_identity(
            Some(home.path()),
            Some(local.as_ref()),
            "fixture/schema_only",
            resources,
        )
        .unwrap();
        let InstallationIdentity::Bound {
            install_nonce,
            pack_did,
            ..
        } = &first
        else {
            panic!("a schema-only pack must bind: {first:?}");
        };
        assert_eq!(
            *pack_did,
            derive_pack_did(local.as_ref(), "fixture/schema_only", install_nonce).unwrap()
        );
        crate::pack::record_after_install(
            home.path(),
            HomePackInstall {
                pack_identity: first.clone(),
                coordinate: "fixture/schema_only".into(),
                version: "1.0.0".into(),
                digest: format!("sha256:{}", "a".repeat(64)),
                has_documents: false,
                assets: String::new(),
                dependency_assets: Vec::new(),
                plugins: Vec::new(),
                installed_at: "2026-01-01T00:00:00Z".into(),
                installed_via: None,
                source: None,
                source_history: Vec::new(),
                created_collections: Vec::new(),
            },
            crate::pack::InstalledVia::Operator,
            true,
        )
        .unwrap();
        assert_eq!(
            decide_install_identity(
                Some(home.path()),
                Some(local.as_ref()),
                "fixture/schema_only",
                resources,
            )
            .unwrap(),
            first
        );
    }

    #[test]
    fn a_mismatched_recorded_did_is_refused_by_variant() {
        let (home, local, _key_path) = home_with_key();
        let other = KeyIdentity::load_or_create(&home.path().join("other.key"), None).unwrap();
        let valid = provision_pack_identity(&other, "fixture/notes").unwrap();
        recorded(home.path(), "fixture/notes", valid.clone());
        assert!(matches!(
            decide_install_identity(
                Some(home.path()),
                Some(local.as_ref()),
                "fixture/notes",
                PackResources {
                    has_documents: true,
                    has_collections: true,
                },
            ),
            Err(InstallIdentityError::Identity(
                PackIdentityError::IdentityMismatch { .. }
            ))
        ));
    }

    /// A recorded binding re-derives from the home's custody, and every
    /// custody failure is an error rather than an unverified record.
    #[test]
    fn read_home_install_fails_when_the_home_custody_does_not_load() {
        let (home, local, _key_path) = home_with_key();
        let binding = provision_pack_identity(local.as_ref(), "fixture/notes").unwrap();
        recorded(home.path(), "fixture/notes", binding.clone());
        assert_eq!(
            crate::pack::read_home_install(home.path(), "fixture/notes")
                .unwrap()
                .unwrap()
                .pack_identity,
            InstallationIdentity::of_binding(binding.clone())
        );

        let init = gents_store::local::home::init_config_path(home.path());
        std::fs::write(&init, b"{ not json").unwrap();
        let error = crate::pack::read_home_install(home.path(), "fixture/notes").unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<PackIdentityError>(),
                Some(PackIdentityError::HomeCustody { .. })
            ),
            "an unreadable custody must fail the read: {error:#}"
        );
        // The record itself is untouched: the read refused it, it did not
        // rewrite it.
        assert_eq!(
            crate::pack::read_home_install_record(home.path(), "fixture/notes")
                .unwrap()
                .unwrap()
                .pack_identity,
            InstallationIdentity::of_binding(binding)
        );
    }
}
