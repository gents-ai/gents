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
pub fn decide_install_identity(
    home: &Path,
    held: Option<&dyn NodeIdentity>,
    coordinate: &str,
    resources: PackResources,
) -> Result<InstallationIdentity, InstallIdentityError> {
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
