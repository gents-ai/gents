use std::sync::LazyLock;

#[cfg(feature = "embedded-node")]
use defra_core::RequestContext;
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;

mod compatibility;
#[cfg(feature = "embedded-node")]
mod definer;
#[cfg(feature = "embedded-node")]
pub(crate) use definer::OwnerDefines;
mod error;
mod indexes;
#[cfg(feature = "embedded-node")]
mod install;
#[cfg(feature = "embedded-node")]
mod node_policies;
mod shared_transport;
#[cfg(feature = "http-server")]
pub(crate) use shared_transport::ensure_admission_schema;
#[cfg(feature = "embedded-node")]
pub(crate) use shared_transport::verify_installed_transport;
#[cfg(all(test, feature = "embedded-node"))]
pub(crate) use shared_transport::HostAdmissionError;
pub use shared_transport::SharedTransportHome;
#[cfg(all(test, feature = "embedded-node"))]
mod tests;
#[cfg(feature = "vera")]
pub mod vera_seed;

pub use compatibility::check_lineages;
#[cfg(feature = "embedded-node")]
pub use compatibility::validate_existing_schema;
pub use error::SchemaError;
pub use indexes::ORDINARY_INDEXES;
#[cfg(feature = "embedded-node")]
pub use install::{ensure, ensure_runtime, ensure_runtime_owned, RuntimeSchemaError};
#[cfg(feature = "embedded-node")]
pub(crate) use install::{ensure_runtime_with_owner_delegation, verify_owner_holds_built_ins};

#[derive(Debug, Clone, Copy)]
pub struct BaselineCollection<'a> {
    pub name: &'a str,
    pub sdl: &'a str,
    pub expected_version: Option<&'a str>,
    pub expected_collection_id: Option<&'a str>,
}

#[derive(Debug, Clone, Copy)]
pub struct OrdinaryIndex<'a> {
    pub collection: &'a str,
    pub name: &'a str,
    pub fields: &'a [OrdinaryIndexField<'a>],
}

#[derive(Debug, Clone, Copy)]
pub struct OrdinaryIndexField<'a> {
    pub name: &'a str,
    pub descending: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Catalog<'a> {
    pub baseline: &'a [BaselineCollection<'a>],
    pub ordinary_indexes: &'a [OrdinaryIndex<'a>],
}

impl<'a> Catalog<'a> {
    pub fn managed_names(&self) -> impl Iterator<Item = &'a str> + '_ {
        self.baseline.iter().map(|entry| entry.name)
    }

    pub fn manages(&self, name: &str) -> bool {
        self.managed_names().any(|managed| managed == name)
    }
}

static BASELINE_SCHEMAS: LazyLock<Vec<(&'static str, &'static str)>> = LazyLock::new(|| {
    use gents_protocol::schemas::{
        ALL, ALL_COLLECTION_NAMES, RUNTIME_ALL, RUNTIME_COLLECTION_NAMES,
    };

    assert_eq!(RUNTIME_COLLECTION_NAMES.len(), RUNTIME_ALL.len());
    assert_eq!(ALL_COLLECTION_NAMES.len(), ALL.len());
    RUNTIME_COLLECTION_NAMES
        .iter()
        .copied()
        .zip(RUNTIME_ALL.iter().copied())
        .chain(
            ALL_COLLECTION_NAMES
                .iter()
                .copied()
                .zip(ALL.iter().copied()),
        )
        .collect()
});

fn parse_baseline(ids: &gents_protocol::schemas::HomePolicyIds) -> Vec<schema::CollectionVersion> {
    let render = |declarations: Vec<&str>| ids.render(&declarations.join("\n"));
    if ids != gents_protocol::schemas::HomePolicyIds::embedded_vera_transport_v2() {
        let sdl = render(BASELINE_SCHEMAS.iter().map(|(_, sdl)| *sdl).collect());
        return query::parse_sdl(&sdl).expect("bundled baseline SDL must parse");
    }

    let (admission, remaining): (Vec<_>, Vec<_>) = BASELINE_SCHEMAS
        .iter()
        .copied()
        .partition(|(name, _)| shared_transport::ADMISSION_COLLECTIONS.contains(name));
    let (shared, remaining): (Vec<_>, Vec<_>) = remaining
        .into_iter()
        .partition(|(name, _)| shared_transport::resource(ids, name).is_some());
    let mut parsed = query::parse_sdl(&render(admission.into_iter().map(|(_, sdl)| sdl).collect()))
        .expect("bundled admission SDL must parse");
    // Both publisher and follower derive collection IDs in the order the store
    // installs them. A relation to an installed collection commits to its ID.
    for sdl in shared
        .into_iter()
        .map(|(_, sdl)| ids.render(sdl))
        .chain(std::iter::once(render(
            remaining.into_iter().map(|(_, sdl)| sdl).collect(),
        )))
    {
        let known = parsed
            .iter()
            .map(|schema| (schema.name.clone(), schema.collection_id.clone()))
            .collect();
        parsed.extend(
            query::parse_sdl_with_known_collections(&sdl, known)
                .expect("bundled staged SDL must parse"),
        );
    }
    parsed
}

fn build_catalog(
    ids: &gents_protocol::schemas::HomePolicyIds,
) -> (Catalog<'static>, Vec<schema::CollectionVersion>) {
    let parsed = parse_baseline(ids);
    assert_eq!(
        parsed.len(),
        BASELINE_SCHEMAS.len(),
        "bundled baseline collection count"
    );
    let baseline: Vec<BaselineCollection<'static>> = BASELINE_SCHEMAS
        .iter()
        .map(|(name, sdl)| {
            let mut matches = parsed.iter().filter(|schema| schema.name == *name);
            let schema = matches
                .next()
                .expect("bundled baseline collection must exist");
            assert!(
                matches.next().is_none(),
                "duplicate bundled baseline collection"
            );
            let root: &'static str = Box::leak(schema.version_id.clone().into_boxed_str());
            BaselineCollection {
                name,
                sdl,
                expected_version: Some(root),
                expected_collection_id: Some(Box::leak(
                    schema.collection_id.clone().into_boxed_str(),
                )),
            }
        })
        .collect();
    (
        Catalog {
            baseline: Box::leak(baseline.into_boxed_slice()),
            ordinary_indexes: ORDINARY_INDEXES,
        },
        parsed,
    )
}

/// The exact [`schema::CollectionVersion`] the runtime's baseline installs for
/// a bundled SDL rendered under `ids`, preserving Go-compatible headstore
/// prefix ordering across the baseline batch.
pub(crate) fn baseline_collection_for_rendered_sdl(
    ids: &gents_protocol::schemas::HomePolicyIds,
    rendered_sdl: &str,
) -> Option<schema::CollectionVersion> {
    let name = BASELINE_SCHEMAS
        .iter()
        .find_map(|(name, raw)| (ids.render(raw) == rendered_sdl).then_some(*name))?;
    let versions: &[schema::CollectionVersion] =
        if ids == gents_protocol::schemas::HomePolicyIds::embedded_vera_transport_v2() {
            &EMBEDDED_VERA_TRANSPORT_V2_CATALOG.1
        } else if ids == gents_protocol::schemas::HomePolicyIds::embedded_vera() {
            &EMBEDDED_VERA_CATALOG.1
        } else if ids == gents_protocol::schemas::HomePolicyIds::node_store() {
            &NODE_STORE_CATALOG.1
        } else {
            return None;
        };
    versions.iter().find(|cv| cv.name == name).cloned()
}

static NODE_STORE_CATALOG: LazyLock<(Catalog<'static>, Vec<schema::CollectionVersion>)> =
    LazyLock::new(|| build_catalog(gents_protocol::schemas::HomePolicyIds::node_store()));

static EMBEDDED_VERA_CATALOG: LazyLock<(Catalog<'static>, Vec<schema::CollectionVersion>)> =
    LazyLock::new(|| build_catalog(gents_protocol::schemas::HomePolicyIds::embedded_vera()));

static EMBEDDED_VERA_TRANSPORT_V2_CATALOG: LazyLock<(
    Catalog<'static>,
    Vec<schema::CollectionVersion>,
)> = LazyLock::new(|| {
    build_catalog(gents_protocol::schemas::HomePolicyIds::embedded_vera_transport_v2())
});

/// The runtime's catalog for a home whose policies have `ids`, built once per
/// set of IDs.
pub fn runtime_catalog(ids: &gents_protocol::schemas::HomePolicyIds) -> &'static Catalog<'static> {
    if ids == gents_protocol::schemas::HomePolicyIds::embedded_vera_transport_v2() {
        &EMBEDDED_VERA_TRANSPORT_V2_CATALOG.0
    } else if ids == gents_protocol::schemas::HomePolicyIds::embedded_vera() {
        &EMBEDDED_VERA_CATALOG.0
    } else {
        assert_eq!(ids, gents_protocol::schemas::HomePolicyIds::node_store());
        &NODE_STORE_CATALOG.0
    }
}

/// Whether `name` is a collection the runtime manages, whatever its home's
/// policy IDs.
pub fn is_runtime_collection(name: &str) -> bool {
    BASELINE_SCHEMAS.iter().any(|(managed, _)| *managed == name)
}

/// Every collection the runtime manages, whatever its home's policy IDs.
pub fn runtime_collection_names() -> impl Iterator<Item = &'static str> {
    BASELINE_SCHEMAS.iter().map(|(name, _)| *name)
}

/// [`runtime_catalog`]'s collections.
pub fn baseline(
    ids: &gents_protocol::schemas::HomePolicyIds,
) -> &'static [BaselineCollection<'static>] {
    runtime_catalog(ids).baseline
}

const FILE_COLLECTION_POLICIES: &[(&str, bool)] = &[
    (gents_protocol::schemas::TOOL_FILE_CHANGE_NAME, false),
    (gents_protocol::schemas::TOOL_FILE_CONTENT_NAME, false),
    (gents_protocol::schemas::TOOL_FILE_INVENTORY_NAME, false),
    (gents_protocol::schemas::FILE_INVENTORY_REPLY_NAME, false),
    (gents_protocol::schemas::FILE_INVENTORY_PROGRESS_NAME, false),
];

#[cfg(feature = "embedded-node")]
fn manages_identity(catalog: &Catalog<'_>) -> bool {
    catalog.managed_names().any(|name| {
        gents_protocol::schemas::IDENTITY_POLICY_BINDINGS
            .iter()
            .any(|(collection, _)| *collection == name)
    })
}

#[cfg(feature = "embedded-node")]
fn manages_client_journal(catalog: &Catalog<'_>) -> bool {
    catalog.manages(gents_protocol::schemas::PENDING_CHAT_SUBMISSION_NAME)
}

#[cfg(feature = "embedded-node")]
fn manages_file_images(catalog: &Catalog<'_>) -> bool {
    catalog.managed_names().any(|name| {
        FILE_COLLECTION_POLICIES
            .iter()
            .any(|(collection, _)| *collection == name)
    })
}

#[cfg(feature = "embedded-node")]
fn node_context(node: &EmbeddedNode) -> RequestContext {
    RequestContext::default().with_identity(node.node_identity_did().map(str::to_owned))
}
