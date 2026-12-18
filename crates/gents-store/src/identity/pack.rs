use std::sync::Arc;

use identity::{FullIdentity as _, Identity as _, RawIdentity};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{AgentDerivationRoot, IdentityError, ManagedAgentSigner, NodeIdentity, ServiceAccount};

pub const PACK_IDENTITY_HKDF_SALT: &[u8] = b"gents/pack-identity/v1";

#[derive(Debug, thiserror::Error)]
pub enum PackIdentityError {
    #[error("pack coordinate {coordinate:?} must be <namespace>/<name> with snake_case segments")]
    InvalidCoordinate { coordinate: String },
    #[error(
        "pack install_nonce must contain 32 bytes encoded as 64 lowercase hexadecimal characters"
    )]
    InvalidInstallNonce,
    #[error("pack identity cannot be derived from non-exportable node key {node_did}; configure an exportable file or Keychain node key")]
    DerivationUnavailable { node_did: String },
    #[error("pack {coordinate} identity {pack_did} does not match its runtime and install nonce (derived {derived_did})")]
    IdentityMismatch {
        coordinate: String,
        pack_did: String,
        derived_did: String,
    },
    #[error("pack key derivation requested an invalid output length")]
    DerivationLength,
    #[cfg(feature = "embedded-node")]
    #[error("constructing validated pack block signer")]
    BlockSigner(#[source] Box<defra_node::Error>),
    #[error("pack identity binding for {coordinate:?} is malformed or mismatched")]
    InvalidBinding { coordinate: String },
    #[error(
        "fresh pack installation for {coordinate:?} requires a provisioned pack identity binding"
    )]
    MissingBindingProvisioning { coordinate: String },
    #[error("home {} holds no node identity, so pack {coordinate:?}'s own identity cannot be derived", .home.display())]
    HomeHoldsNoNode {
        coordinate: String,
        home: std::path::PathBuf,
    },
    #[error("loading the node custody of {}", .home.display())]
    HomeCustody {
        home: std::path::PathBuf,
        #[source]
        source: Box<crate::local::home::HomeNodeIdentityError>,
    },
    #[error(transparent)]
    Identity(#[from] Box<IdentityError>),
}

type PackResult<T> = std::result::Result<T, PackIdentityError>;

impl From<IdentityError> for PackIdentityError {
    fn from(error: IdentityError) -> Self {
        Self::Identity(Box::new(error))
    }
}

/// Public pack identity binding persisted with an installed pack record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct PackIdentityBinding {
    pub coordinate: String,
    pub install_nonce: String,
    pub pack_did: String,
}

/// Validated pack signing capability; keeps the derived Ed25519 key out of the
/// process-global signing registry so a public pack DID cannot mint bearers or
/// bypass DAC denial.
#[derive(Clone)]
pub struct ManagedPackSigner {
    #[cfg(feature = "embedded-node")]
    did: identity::Did,
    did_str: String,
    node_did: String,
    coordinate: String,
    #[cfg(feature = "embedded-node")]
    signer: defra_node::EmbeddedSigner,
    raw: Arc<RawIdentity>,
}

impl ManagedPackSigner {
    pub fn did(&self) -> &str {
        &self.did_str
    }

    pub fn node_did(&self) -> &str {
        &self.node_did
    }

    pub fn coordinate(&self) -> &str {
        &self.coordinate
    }

    /// Replaces any incoming request context with a fresh host-owned context
    /// bound to this pack's DID, forces block signing, and denies DAC bypass.
    #[cfg(feature = "embedded-node")]
    pub fn attach(&self, request: query::QueryRequest) -> query::QueryRequest {
        let context = defra_core::RequestContext::default()
            .with_identity(Some(self.did_str.clone()))
            .with_dac_bypass_denied()
            .with_signing_override(Some(true));
        let bound = request
            .with_identity(Some(self.did.clone()))
            .with_context(context);
        ManagedAgentSigner::deny_dac_bypass(self.signer.attach(bound))
    }
}

impl std::fmt::Debug for ManagedPackSigner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ManagedPackSigner")
            .field("coordinate", &self.coordinate)
            .field("did", &self.did())
            .finish()
    }
}

#[async_trait::async_trait]
impl NodeIdentity for ManagedPackSigner {
    fn did(&self) -> &str {
        &self.did_str
    }

    async fn sign(&self, payload: &[u8]) -> super::Result<Vec<u8>> {
        self.raw
            .sign(payload)
            .map_err(|source| IdentityError::SignPayload {
                did: self.did_str.clone(),
                source,
            })
    }

    async fn verify(&self, did: &str, payload: &[u8], signature: &[u8]) -> super::Result<bool> {
        super::verify_did_signature(did, payload, signature)
    }

    fn service_account(&self) -> Option<&ServiceAccount> {
        None
    }
}

pub fn is_valid_install_nonce(nonce: &str) -> bool {
    nonce.len() == 64
        && nonce
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_valid_pack_segment(segment: &str) -> bool {
    let mut bytes = segment.bytes();
    bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

pub fn is_valid_pack_coordinate(coordinate: &str) -> bool {
    let Some((namespace, name)) = coordinate.split_once('/') else {
        return false;
    };
    !name.contains('/') && is_valid_pack_segment(namespace) && is_valid_pack_segment(name)
}

pub fn is_valid_pack_did(did: &str) -> bool {
    did.starts_with("did:key:z") && did.len() > 9
}

fn is_valid_binding_for(expected_coordinate: &str, binding: &PackIdentityBinding) -> bool {
    is_valid_pack_coordinate(expected_coordinate)
        && binding.coordinate == expected_coordinate
        && is_valid_install_nonce(&binding.install_nonce)
        && is_valid_pack_did(&binding.pack_did)
}

pub fn plan_pack_identity_binding(
    coordinate: &str,
    recorded: Option<&PackIdentityBinding>,
    provisioned: Option<&PackIdentityBinding>,
) -> PackResult<PackIdentityBinding> {
    if !is_valid_pack_coordinate(coordinate) {
        return Err(PackIdentityError::InvalidCoordinate {
            coordinate: coordinate.to_owned(),
        });
    }
    if let Some(prior) = recorded {
        if is_valid_binding_for(coordinate, prior) {
            return Ok(prior.clone());
        }
        return Err(PackIdentityError::InvalidBinding {
            coordinate: coordinate.to_owned(),
        });
    }
    let Some(fresh) = provisioned else {
        return Err(PackIdentityError::MissingBindingProvisioning {
            coordinate: coordinate.to_owned(),
        });
    };
    if is_valid_binding_for(coordinate, fresh) {
        return Ok(fresh.clone());
    }
    Err(PackIdentityError::InvalidBinding {
        coordinate: coordinate.to_owned(),
    })
}

/// Cryptographically verifies a persisted upgrade binding against `node`, or
/// allocates a fresh nonce for a new install / post-uninstall reinstall so a
/// caller cannot forge a DID or replay an uninstalled nonce.
pub fn plan_verified_pack_identity_binding(
    node: &dyn NodeIdentity,
    coordinate: &str,
    recorded: Option<&PackIdentityBinding>,
) -> PackResult<PackIdentityBinding> {
    if let Some(prior) = recorded {
        let planned = plan_pack_identity_binding(coordinate, Some(prior), None)?;
        let derived_did = derive_pack_did(node, &planned.coordinate, &planned.install_nonce)?;
        if derived_did != planned.pack_did {
            return Err(PackIdentityError::IdentityMismatch {
                coordinate: planned.coordinate,
                pack_did: planned.pack_did,
                derived_did,
            });
        }
        Ok(planned)
    } else {
        let fresh = provision_pack_identity(node, coordinate)?;
        plan_pack_identity_binding(coordinate, None, Some(&fresh))
    }
}

/// Allocates a fresh random install nonce and derives the pack's public
/// `did:key` without registering private key material globally.
pub fn provision_pack_identity(
    node: &dyn NodeIdentity,
    pack_coordinate: &str,
) -> PackResult<PackIdentityBinding> {
    if !is_valid_pack_coordinate(pack_coordinate) {
        return Err(PackIdentityError::InvalidCoordinate {
            coordinate: pack_coordinate.to_owned(),
        });
    }
    let nonce = rand::random::<[u8; 32]>();
    let install_nonce = super::lowercase_hex(&nonce);
    let pack_did = derive_pack_did(node, pack_coordinate, &install_nonce)?;
    Ok(PackIdentityBinding {
        coordinate: pack_coordinate.to_owned(),
        install_nonce,
        pack_did,
    })
}

/// Derives only the public `did:key` for `(node, pack_coordinate,
/// install_nonce)` without exposing or registering key material.
pub fn derive_pack_did(
    node: &dyn NodeIdentity,
    pack_coordinate: &str,
    install_nonce: &str,
) -> PackResult<String> {
    let raw = derive_raw_pack_identity(node, pack_coordinate, install_nonce)?;
    Ok(raw.did().map_err(IdentityError::from)?.to_string())
}

/// Re-derives the pack's signing key from the runtime root, verifies it matches
/// `binding.pack_did` before constructing the signer, and keeps the private key
/// confined to `ManagedPackSigner` without global registry registration.
pub fn resolve_pack_identity(
    node: &dyn NodeIdentity,
    binding: &PackIdentityBinding,
) -> PackResult<ManagedPackSigner> {
    let raw = derive_raw_pack_identity(node, &binding.coordinate, &binding.install_nonce)?;
    let derived_did = raw.did().map_err(IdentityError::from)?.to_string();
    if derived_did != binding.pack_did {
        return Err(PackIdentityError::IdentityMismatch {
            coordinate: binding.coordinate.clone(),
            pack_did: binding.pack_did.clone(),
            derived_did,
        });
    }
    #[cfg(feature = "embedded-node")]
    let (did, signer) = {
        let public = raw.public_key_bytes();
        let private = Zeroizing::new(raw.private_key_bytes());
        let config = defra_core::signing::SigningConfig {
            key_type: defra_core::signing::SigningKeyType::Ed25519,
            private_key_bytes: defra_core::signing::SigningConfig::private_key_bytes_from_vec(
                private.to_vec(),
            ),
            public_key_hex: super::lowercase_hex(&public),
            public_key_bytes: public,
            remote_signer: None,
            signing_authorization: None,
        };
        let signer = defra_node::EmbeddedSigner::from_config(config)
            .map_err(|error| PackIdentityError::BlockSigner(Box::new(error)))?;
        if signer.did() != derived_did {
            return Err(PackIdentityError::IdentityMismatch {
                coordinate: binding.coordinate.clone(),
                pack_did: binding.pack_did.clone(),
                derived_did: signer.did().to_owned(),
            });
        }
        let did = identity::Did::new(&derived_did).map_err(IdentityError::from)?;
        (did, signer)
    };
    Ok(ManagedPackSigner {
        #[cfg(feature = "embedded-node")]
        did,
        did_str: derived_did,
        node_did: node.did().to_owned(),
        coordinate: binding.coordinate.clone(),
        #[cfg(feature = "embedded-node")]
        signer,
        raw: Arc::new(raw),
    })
}

fn derive_raw_pack_identity(
    node: &dyn NodeIdentity,
    pack_coordinate: &str,
    install_nonce: &str,
) -> PackResult<RawIdentity> {
    if !is_valid_pack_coordinate(pack_coordinate) {
        return Err(PackIdentityError::InvalidCoordinate {
            coordinate: pack_coordinate.to_owned(),
        });
    }
    if !is_valid_install_nonce(install_nonce) {
        return Err(PackIdentityError::InvalidInstallNonce);
    }
    let held =
        node.agent_derivation_root()
            .ok_or_else(|| PackIdentityError::DerivationUnavailable {
                node_did: node.did().to_owned(),
            })?;
    derive_raw_from_root(&held, node.did(), pack_coordinate, install_nonce)
}

fn derive_raw_from_root(
    held: &AgentDerivationRoot,
    node_did: &str,
    pack_coordinate: &str,
    install_nonce: &str,
) -> PackResult<RawIdentity> {
    let root = &held.identity;
    let derived_did = root.did().map_err(IdentityError::from)?.to_string();
    if derived_did != node_did {
        return Err(IdentityError::RegisteredDidMismatch {
            did: node_did.to_owned(),
            derived_did,
        }
        .into());
    }
    let root_bytes = Zeroizing::new(root.private_key_bytes());
    let mut context =
        Vec::with_capacity(24 + node_did.len() + pack_coordinate.len() + install_nonce.len());
    for component in [node_did, pack_coordinate, install_nonce] {
        context.extend_from_slice(&(component.len() as u64).to_be_bytes());
        context.extend_from_slice(component.as_bytes());
    }
    let hkdf =
        hkdf::Hkdf::<sha2::Sha256>::new(Some(PACK_IDENTITY_HKDF_SALT), root_bytes.as_slice());
    let mut seed = Zeroizing::new([0_u8; 32]);
    hkdf.expand(&context, seed.as_mut())
        .map_err(|_| PackIdentityError::DerivationLength)?;
    let keypair =
        Zeroizing::new(crypto::ed25519_key_from_seed(seed.as_ref()).map_err(IdentityError::from)?);
    RawIdentity::from_bytes(crypto::KeyType::Ed25519, keypair.as_slice())
        .map_err(|error| IdentityError::from(error).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::KeyIdentity;

    #[nuclei::test]
    async fn provisioned_pack_identity_rederives_deterministically_and_stays_unregistered() {
        let directory = tempfile::tempdir().unwrap();
        let key = directory.path().join("node.key");
        let root = KeyIdentity::load_or_create(&key, None).unwrap();

        let first_binding = provision_pack_identity(&root, "gents/notes").unwrap();
        assert!(!super::super::can_mint_defradb_bearer(
            &first_binding.pack_did
        ));

        let reinstall_binding = provision_pack_identity(&root, "gents/notes").unwrap();
        let other_pack_binding = provision_pack_identity(&root, "gents/calendar").unwrap();

        let first = resolve_pack_identity(&root, &first_binding).unwrap();
        assert!(!super::super::can_mint_defradb_bearer(first.did()));
        let reinstall = resolve_pack_identity(&root, &reinstall_binding).unwrap();
        let other_pack = resolve_pack_identity(&root, &other_pack_binding).unwrap();

        let reloaded = KeyIdentity::load_existing(&key, None).unwrap();
        let reopened = resolve_pack_identity(&reloaded, &first_binding).unwrap();

        let agent_same_nonce =
            super::super::derive_agent_identity(&root, &first_binding.install_nonce).unwrap();
        let other_root =
            KeyIdentity::load_or_create(directory.path().join("other.key"), None).unwrap();
        let other_node_pack =
            derive_pack_did(&other_root, "gents/notes", &first_binding.install_nonce).unwrap();

        assert_eq!(first.did(), reopened.did());
        assert_eq!(first.node_did(), root.did());
        assert_eq!(first.coordinate(), "gents/notes");
        assert_ne!(first.did(), root.did());
        assert_ne!(first.did(), reinstall.did());
        assert_ne!(first.did(), other_pack.did());
        assert_ne!(first.did(), agent_same_nonce.did());
        assert_ne!(first.did(), other_node_pack);

        let signature = first.sign(b"pack-owned-collection").await.unwrap();
        assert!(reopened
            .verify(first.did(), b"pack-owned-collection", &signature)
            .await
            .unwrap());
        assert!(reinstall
            .verify(reinstall.did(), b"pack-owned-collection", &signature)
            .await
            .is_err());

        assert!(matches!(
            resolve_pack_identity(&other_root, &first_binding),
            Err(PackIdentityError::IdentityMismatch { .. })
        ));
        assert!(first.agent_derivation_root().is_none());
        assert!(first.managed_agent_signer().is_none());
        assert!(matches!(
            first.client_signing_capability(),
            Err(crate::config_client::ConfigClientError::ClientAgentSignerRequired)
        ));

        let forged_context = defra_core::RequestContext::default()
            .with_identity(Some(root.did().to_owned()))
            .with_dac_bypass(true)
            .with_signing_override(Some(false));
        let forged_did = identity::Did::new(root.did()).unwrap();
        let attached = first.attach(
            query::QueryRequest::new("query { Notes { _docID } }")
                .with_identity(Some(forged_did))
                .with_context(forged_context),
        );
        assert_eq!(
            attached.identity.as_ref().map(identity::Did::as_str),
            Some(first.did())
        );
        assert_eq!(attached.context.identity(), Some(first.did()));
        assert!(!attached.context.dac_bypass());
        assert!(attached.context.dac_bypass_denied());
        assert_eq!(attached.context.signing_override(), Some(true));
        assert!(attached.context.signing().is_some());
    }

    #[test]
    fn verified_binding_planner_keeps_verified_upgrade_and_refuses_foreign_did() {
        let directory = tempfile::tempdir().unwrap();
        let root = KeyIdentity::load_or_create(directory.path().join("node.key"), None).unwrap();
        let other = KeyIdentity::load_or_create(directory.path().join("other.key"), None).unwrap();

        let fresh = plan_verified_pack_identity_binding(&root, "gents/notes", None).unwrap();
        let upgraded =
            plan_verified_pack_identity_binding(&root, "gents/notes", Some(&fresh)).unwrap();
        assert_eq!(upgraded, fresh);

        let reinstalled = plan_verified_pack_identity_binding(&root, "gents/notes", None).unwrap();
        assert_ne!(reinstalled.install_nonce, fresh.install_nonce);
        assert_ne!(reinstalled.pack_did, fresh.pack_did);

        let forged = PackIdentityBinding {
            coordinate: "gents/notes".to_owned(),
            install_nonce: fresh.install_nonce.clone(),
            pack_did: other.did().to_owned(),
        };
        assert!(matches!(
            plan_verified_pack_identity_binding(&root, "gents/notes", Some(&forged)),
            Err(PackIdentityError::IdentityMismatch { .. })
        ));
    }

    #[test]
    fn known_answer_vector_pins_hkdf_salt_and_framing() {
        let root_keypair = crypto::ed25519_key_from_seed(&[0x42_u8; 32]).unwrap();
        let root_raw = RawIdentity::from_bytes(crypto::KeyType::Ed25519, &root_keypair).unwrap();
        let root_did = root_raw.did().unwrap().to_string();
        let root = KeyIdentity::from_raw_identity(root_raw, None).unwrap();
        let coordinate = "gents/notes";
        let nonce = "a".repeat(64);

        let derived = derive_pack_did(&root, coordinate, &nonce).unwrap();

        let mut expected_info = Vec::new();
        for part in [root_did.as_str(), coordinate, nonce.as_str()] {
            expected_info.extend_from_slice(&(part.len() as u64).to_be_bytes());
            expected_info.extend_from_slice(part.as_bytes());
        }
        let hkdf = hkdf::Hkdf::<sha2::Sha256>::new(Some(b"gents/pack-identity/v1"), &root_keypair);
        let mut expected_seed = [0_u8; 32];
        hkdf.expand(&expected_info, &mut expected_seed).unwrap();
        let expected_keypair = crypto::ed25519_key_from_seed(&expected_seed).unwrap();
        let expected_did = RawIdentity::from_bytes(crypto::KeyType::Ed25519, &expected_keypair)
            .unwrap()
            .did()
            .unwrap()
            .to_string();

        assert_eq!(derived, expected_did);
        assert_ne!(derived, root_did);
    }

    #[test]
    fn nonexportable_root_fails_without_node_fallback() {
        let directory = tempfile::tempdir().unwrap();
        let root = KeyIdentity::load_or_create(directory.path().join("node.key"), None).unwrap();
        let binding = provision_pack_identity(&root, "gents/notes").unwrap();
        let registered =
            super::super::RegisteredIdentity::from_registered_did(root.did(), None).unwrap();
        assert!(matches!(
            resolve_pack_identity(&registered, &binding),
            Err(PackIdentityError::DerivationUnavailable { .. })
        ));
        assert!(matches!(
            provision_pack_identity(&registered, "gents/notes"),
            Err(PackIdentityError::DerivationUnavailable { .. })
        ));
    }

    #[test]
    fn pack_identity_derivation_matches_lean_cases() {
        use gents_lean_vocab::families::pack_identity_derivation as derivation;
        use rapidhash::{HashMapExt, RapidHashMap};

        let directory = tempfile::tempdir().unwrap();
        let mut roots = RapidHashMap::new();
        for case in derivation::cases() {
            let mut derive = |input: &derivation::DerivationInput| {
                let next = roots.len();
                let root = roots.entry(input.node_key.clone()).or_insert_with(|| {
                    KeyIdentity::load_or_create(
                        directory.path().join(format!("node-{next}.key")),
                        None,
                    )
                    .unwrap()
                });
                derive_pack_did(root, &input.pack_coordinate, &input.install_nonce).unwrap()
            };
            let left = derive(&case.input.left);
            let right = derive(&case.input.right);
            case.check(derivation::DerivationOutput {
                same_did: left == right,
            });
        }
    }

    #[test]
    fn pack_identity_input_validation_matches_lean_cases() {
        use gents_lean_vocab::families::pack_identity_input_validation as validation;

        let directory = tempfile::tempdir().unwrap();
        let root = KeyIdentity::load_or_create(directory.path().join("node.key"), None).unwrap();
        validation::replay(|input| validation::ValidationOutput {
            valid: derive_pack_did(&root, &input.coordinate, &input.install_nonce).is_ok(),
        });
    }

    #[test]
    fn pack_identity_binding_plan_matches_lean_cases() {
        use gents_lean_vocab::families::pack_identity_binding_plan as plan;

        let to_binding = |wire: &plan::PackBinding| PackIdentityBinding {
            coordinate: wire.coordinate.clone(),
            install_nonce: wire.install_nonce.clone(),
            pack_did: wire.pack_did.clone(),
        };
        let to_wire = |binding: PackIdentityBinding| plan::PackBinding {
            coordinate: binding.coordinate,
            install_nonce: binding.install_nonce,
            pack_did: binding.pack_did,
        };

        plan::replay(|input| {
            let recorded = input.recorded.as_ref().map(to_binding);
            let provisioned = input.provisioned.as_ref().map(to_binding);
            match plan_pack_identity_binding(
                &input.coordinate,
                recorded.as_ref(),
                provisioned.as_ref(),
            ) {
                Ok(selected) => plan::BindingPlanOutput {
                    accepted: true,
                    selected: Some(to_wire(selected)),
                },
                Err(_) => plan::BindingPlanOutput {
                    accepted: false,
                    selected: None,
                },
            }
        });
    }

    #[test]
    fn pack_identity_domain_separation_matches_lean_cases() {
        use gents_lean_vocab::families::pack_identity_domain_separation as domain;
        use rapidhash::{HashMapExt, RapidHashMap};

        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum PrincipalKind {
            NodeRoot,
            Agent,
            Pack,
        }

        let directory = tempfile::tempdir().unwrap();
        let mut roots = RapidHashMap::new();
        for case in domain::cases::<PrincipalKind>() {
            let mut resolve_did = |principal: &domain::DomainPrincipal<PrincipalKind>| -> String {
                let next = roots.len();
                let root = roots.entry(principal.node_key.clone()).or_insert_with(|| {
                    KeyIdentity::load_or_create(
                        directory.path().join(format!("domain-node-{next}.key")),
                        None,
                    )
                    .unwrap()
                });
                match principal.kind {
                    PrincipalKind::NodeRoot => root.did().to_owned(),
                    PrincipalKind::Agent => super::super::derive_agent_identity(
                        root,
                        principal.nonce.as_deref().unwrap(),
                    )
                    .unwrap()
                    .did()
                    .to_owned(),
                    PrincipalKind::Pack => derive_pack_did(
                        root,
                        principal.pack_coordinate.as_deref().unwrap(),
                        principal.nonce.as_deref().unwrap(),
                    )
                    .unwrap(),
                }
            };
            let left = resolve_did(&case.input.left);
            let right = resolve_did(&case.input.right);
            case.check(domain::DerivationOutput {
                same_did: left == right,
            });
        }
    }

    #[test]
    fn pack_identity_verified_binding_plan_matches_lean_cases() {
        use gents_lean_vocab::families::pack_identity_verified_binding_plan as verified;

        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum VerifiedBindingOutcome {
            KeptRecorded,
            ProvisionedFresh,
            RefusedInvalidCoordinate,
            RefusedInvalidBinding,
            RefusedDerivationUnavailable,
            RefusedIdentityMismatch,
        }

        let directory = tempfile::tempdir().unwrap();
        let local_root =
            KeyIdentity::load_or_create(directory.path().join("local.key"), None).unwrap();
        let foreign_root =
            KeyIdentity::load_or_create(directory.path().join("foreign.key"), None).unwrap();
        let nonexportable =
            super::super::RegisteredIdentity::from_registered_did(local_root.did(), None).unwrap();

        verified::replay::<RecordedBindingKind, VerifiedBindingOutcome>(|input| {
            let recorded = match input.recorded_kind {
                RecordedBindingKind::Absent => None,
                RecordedBindingKind::MatchingDerived => {
                    Some(provision_pack_identity(&local_root, &input.coordinate).unwrap())
                }
                RecordedBindingKind::ForeignNodeDerived => {
                    Some(provision_pack_identity(&foreign_root, &input.coordinate).unwrap())
                }
                RecordedBindingKind::OtherPackDerived => {
                    let other = provision_pack_identity(&local_root, "gents/other").unwrap();
                    Some(PackIdentityBinding {
                        coordinate: input.coordinate.clone(),
                        install_nonce: other.install_nonce,
                        pack_did: other.pack_did,
                    })
                }
                RecordedBindingKind::WrongCoordinate => {
                    Some(provision_pack_identity(&local_root, "gents/other").unwrap())
                }
                RecordedBindingKind::InvalidNonce => Some(PackIdentityBinding {
                    coordinate: input.coordinate.clone(),
                    install_nonce: "short".to_owned(),
                    pack_did: local_root.did().to_owned(),
                }),
                RecordedBindingKind::InvalidDid => {
                    let valid = provision_pack_identity(&local_root, &input.coordinate).unwrap();
                    Some(PackIdentityBinding {
                        coordinate: input.coordinate.clone(),
                        install_nonce: valid.install_nonce,
                        pack_did: "not-a-did".to_owned(),
                    })
                }
            };
            let node: &dyn NodeIdentity = if input.has_exportable_root {
                &local_root
            } else {
                &nonexportable
            };
            let outcome = match plan_verified_pack_identity_binding(
                node,
                &input.coordinate,
                recorded.as_ref(),
            ) {
                Ok(binding) => match recorded.as_ref() {
                    Some(prior) => {
                        assert_eq!(&binding, prior);
                        VerifiedBindingOutcome::KeptRecorded
                    }
                    None => {
                        let derived =
                            derive_pack_did(node, &binding.coordinate, &binding.install_nonce)
                                .unwrap();
                        assert_eq!(binding.pack_did, derived);
                        VerifiedBindingOutcome::ProvisionedFresh
                    }
                },
                Err(PackIdentityError::InvalidCoordinate { .. }) => {
                    VerifiedBindingOutcome::RefusedInvalidCoordinate
                }
                Err(PackIdentityError::InvalidBinding { .. }) => {
                    VerifiedBindingOutcome::RefusedInvalidBinding
                }
                Err(PackIdentityError::DerivationUnavailable { .. }) => {
                    VerifiedBindingOutcome::RefusedDerivationUnavailable
                }
                Err(PackIdentityError::IdentityMismatch { .. }) => {
                    VerifiedBindingOutcome::RefusedIdentityMismatch
                }
                Err(other) => panic!("unexpected verified binding error: {other}"),
            };
            verified::VerifiedBindingOutput { outcome }
        });
    }
}
