use std::sync::Arc;

use identity::{Identity as _, RawIdentity};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{
    AgentDerivationRoot, IdentityError, KeyIdentity, ManagedAgentSigner, NodeIdentity,
    ServiceAccount,
};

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
    #[error("constructing validated pack block signer")]
    BlockSigner(#[source] Box<defra_node::Error>),
    #[error("pack identity binding for {coordinate:?} is malformed or mismatched")]
    InvalidBinding { coordinate: String },
    #[error(
        "fresh pack installation for {coordinate:?} requires a provisioned pack identity binding"
    )]
    MissingBindingProvisioning { coordinate: String },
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
/// Upgrades keep the recorded binding so DefraDB collection ownership remains
/// intact; uninstalling forgets the nonce so a reinstall derives a new DID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct PackIdentityBinding {
    pub coordinate: String,
    pub install_nonce: String,
    pub pack_did: String,
}

/// Signing authority derived and validated for an installed pack binding.
#[derive(Clone)]
pub struct ManagedPackSigner {
    did: identity::Did,
    node_did: String,
    coordinate: String,
    signer: defra_node::EmbeddedSigner,
    identity: Arc<KeyIdentity>,
}

impl ManagedPackSigner {
    pub fn did(&self) -> &str {
        self.signer.did()
    }

    pub fn node_did(&self) -> &str {
        &self.node_did
    }

    pub fn coordinate(&self) -> &str {
        &self.coordinate
    }

    /// Binds `request` unconditionally to this pack's DID, attaches its block
    /// signer, and denies DAC bypass so DefraDB collection-scoped authorization
    /// always decides access and callers cannot override the identity.
    pub fn attach(&self, request: query::QueryRequest) -> query::QueryRequest {
        let context = request
            .context
            .clone()
            .with_identity(Some(self.did.to_string()))
            .with_dac_bypass_denied();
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
        self.identity.did()
    }

    async fn sign(&self, payload: &[u8]) -> super::Result<Vec<u8>> {
        self.identity.sign(payload).await
    }

    async fn verify(&self, did: &str, payload: &[u8], signature: &[u8]) -> super::Result<bool> {
        self.identity.verify(did, payload, signature).await
    }

    fn service_account(&self) -> Option<&ServiceAccount> {
        self.identity.service_account()
    }

    fn client_signing_capability(
        &self,
    ) -> std::result::Result<
        crate::config_client::ClientSigningCapability,
        crate::config_client::ConfigClientError,
    > {
        self.identity.client_signing_capability()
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

fn is_valid_binding_for(expected_coordinate: &str, binding: &PackIdentityBinding) -> bool {
    is_valid_pack_coordinate(expected_coordinate)
        && binding.coordinate == expected_coordinate
        && is_valid_install_nonce(&binding.install_nonce)
        && !binding.pack_did.is_empty()
}

/// Decides the pack identity binding to persist during an install or upgrade
/// (Lean `Identity.PackIdentity.planBinding`).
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

/// Allocates a fresh random install nonce and derives the pack's `did:key`
/// from the runtime root key.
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
    let identity = derive_pack_identity(node, pack_coordinate, &install_nonce)?;
    Ok(PackIdentityBinding {
        coordinate: pack_coordinate.to_owned(),
        install_nonce,
        pack_did: identity.did().to_owned(),
    })
}

/// HKDF's versioned salt (`gents/pack-identity/v1`) and length-framed
/// `(node_did, pack_coordinate, install_nonce)` bind the derived signing seed
/// to this runtime, pack coordinate, and installation without depending on
/// pack version or archive digest.
pub fn derive_pack_identity(
    node: &dyn NodeIdentity,
    pack_coordinate: &str,
    install_nonce: &str,
) -> PackResult<Arc<dyn NodeIdentity>> {
    Ok(Arc::new(derive_pack_key(
        node,
        pack_coordinate,
        install_nonce,
    )?))
}

/// Re-derives the pack's signing key from the runtime root and verifies it
/// matches `binding.pack_did`, returning a validated signer for host-bound
/// DefraDB operations.
pub fn resolve_pack_identity(
    node: &dyn NodeIdentity,
    binding: &PackIdentityBinding,
) -> PackResult<ManagedPackSigner> {
    let identity = derive_pack_key(node, &binding.coordinate, &binding.install_nonce)?;
    if identity.did() != binding.pack_did {
        return Err(PackIdentityError::IdentityMismatch {
            coordinate: binding.coordinate.clone(),
            pack_did: binding.pack_did.clone(),
            derived_did: identity.did().to_owned(),
        });
    }
    let raw = &identity.identity;
    let public = raw.public_key_bytes();
    let config = defra_core::signing::SigningConfig {
        key_type: defra_core::signing::SigningKeyType::Ed25519,
        private_key_bytes: defra_core::signing::SigningConfig::private_key_bytes_from_vec(
            raw.private_key_bytes(),
        ),
        public_key_hex: super::lowercase_hex(&public),
        public_key_bytes: public,
        remote_signer: None,
        signing_authorization: None,
    };
    let signer = defra_node::EmbeddedSigner::from_config(config)
        .map_err(|error| PackIdentityError::BlockSigner(Box::new(error)))?;
    if signer.did() != identity.did() {
        return Err(PackIdentityError::IdentityMismatch {
            coordinate: binding.coordinate.clone(),
            pack_did: binding.pack_did.clone(),
            derived_did: signer.did().to_owned(),
        });
    }
    let did = identity::Did::new(signer.did()).map_err(IdentityError::from)?;
    Ok(ManagedPackSigner {
        did,
        node_did: node.did().to_owned(),
        coordinate: binding.coordinate.clone(),
        signer,
        identity: Arc::new(identity),
    })
}

fn derive_pack_key(
    node: &dyn NodeIdentity,
    pack_coordinate: &str,
    install_nonce: &str,
) -> PackResult<KeyIdentity> {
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
    derive_from_root(&held, node.did(), pack_coordinate, install_nonce)
}

fn derive_from_root(
    held: &AgentDerivationRoot,
    node_did: &str,
    pack_coordinate: &str,
    install_nonce: &str,
) -> PackResult<KeyIdentity> {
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
    let identity = RawIdentity::from_bytes(crypto::KeyType::Ed25519, keypair.as_slice())
        .map_err(IdentityError::from)?;
    KeyIdentity::from_raw_identity(identity, None).map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn provisioned_pack_identity_rederives_deterministically_and_isolates_reinstall() {
        let directory = tempfile::tempdir().unwrap();
        let key = directory.path().join("node.key");
        let root = KeyIdentity::load_or_create(&key, None).unwrap();

        let first_binding = provision_pack_identity(&root, "gents/notes").unwrap();
        let reinstall_binding = provision_pack_identity(&root, "gents/notes").unwrap();
        let other_pack_binding = provision_pack_identity(&root, "gents/calendar").unwrap();

        let first = resolve_pack_identity(&root, &first_binding).unwrap();
        let reinstall = resolve_pack_identity(&root, &reinstall_binding).unwrap();
        let other_pack = resolve_pack_identity(&root, &other_pack_binding).unwrap();

        let reloaded = KeyIdentity::load_existing(&key, None).unwrap();
        let reopened = resolve_pack_identity(&reloaded, &first_binding).unwrap();

        let agent_same_nonce =
            super::super::derive_agent_identity(&root, &first_binding.install_nonce).unwrap();
        let other_root =
            KeyIdentity::load_or_create(directory.path().join("other.key"), None).unwrap();
        let other_node_pack =
            derive_pack_identity(&other_root, "gents/notes", &first_binding.install_nonce).unwrap();

        assert_eq!(first.did(), reopened.did());
        assert_eq!(first.node_did(), root.did());
        assert_eq!(first.coordinate(), "gents/notes");
        assert_ne!(first.did(), root.did());
        assert_ne!(first.did(), reinstall.did());
        assert_ne!(first.did(), other_pack.did());
        assert_ne!(first.did(), agent_same_nonce.did());
        assert_ne!(first.did(), other_node_pack.did());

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

        let forged_context = defra_core::RequestContext::default()
            .with_identity(Some(root.did().to_owned()))
            .with_dac_bypass(true);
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
                derive_pack_identity(root, &input.pack_coordinate, &input.install_nonce).unwrap()
            };
            let left = derive(&case.input.left);
            let right = derive(&case.input.right);
            case.check(derivation::DerivationOutput {
                same_did: left.did() == right.did(),
            });
        }
    }

    #[test]
    fn pack_identity_input_validation_matches_lean_cases() {
        use gents_lean_vocab::families::pack_identity_input_validation as validation;

        let directory = tempfile::tempdir().unwrap();
        let root = KeyIdentity::load_or_create(directory.path().join("node.key"), None).unwrap();
        validation::replay(|input| validation::ValidationOutput {
            valid: derive_pack_identity(&root, &input.coordinate, &input.install_nonce).is_ok(),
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
}
