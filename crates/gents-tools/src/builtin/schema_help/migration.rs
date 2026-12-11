//! `collection update` with `options.migration`: a schema patch that carries
//! the lenses of verified lens workspaces as the migration to the version
//! it adds. Each lens is admitted as `source_install` admits the lenses of a
//! plan (`SourceInstall.admittedWith`), its receipt and lens ID are part of
//! the preview's digest, and the patch and its gate run in one schema
//! transaction the agent owns, which holds each lens's fence again before it
//! changes anything (`source_admission::hold_in`).

use anyhow::{Context, Result};
use gents_documents::source_workspace::{LensBinding, LensUse};
use gents_store::config_client::schema_gate::SchemaChangeError;
use gents_store::config_client::ConfigAccess;
use serde_json::{json, Value};

use crate::builtin::self_config::source_admission::{
    hold_in, read_fences, LensRead, SourceFenceRefusal, SourceReads,
};
use crate::builtin::self_config::source_install::{lenses_admission, Plan, Step};

/// The lens workspaces `options.migration` names, in order.
fn migration_sources(migration: &Value) -> Result<Vec<String>> {
    let lenses = migration
        .get("Lenses")
        .and_then(Value::as_array)
        .filter(|lenses| !lenses.is_empty())
        .context(
            "options.migration is {\"Lenses\":[{\"Source\":LENS}]}: one or more verified lens workspaces, applied in order",
        )?;
    lenses
        .iter()
        .map(|lens| {
            let named = lens
                .as_object()
                .filter(|lens| lens.len() == 1)
                .and_then(|lens| lens.get("Source"))
                .and_then(Value::as_str)
                .filter(|source| !source.is_empty());
            named.map(str::to_owned).context(
                "each migration lens is {\"Source\":LENS}, a lens workspace with a verified build; inline modules, paths, arguments and inverses are refused",
            )
        })
        .collect()
}

/// The lenses a migration binds, as the preview observed them.
pub(super) struct MigrationLenses {
    reads: Vec<LensRead>,
    node: identity::Did,
}

impl MigrationLenses {
    /// What the preview shows and its digest covers: each lens's receipt
    /// and lens ID.
    pub(super) fn seen(&self) -> Value {
        Value::Array(
            self.reads
                .iter()
                .map(|lens| {
                    json!({
                        "source": lens.observed.source,
                        "cid": lens.observed.cid,
                        "build_receipt_id": lens.receipt.as_ref().map(|receipt| &receipt.document.receipt_id),
                    })
                })
                .collect(),
        )
    }

    /// Patches `collection` with the migration in one schema transaction
    /// that holds each lens's fence and reads the gate's permissions.
    pub(super) async fn apply(
        &self,
        access: &ConfigAccess,
        collection: &str,
        patch: &Value,
    ) -> Result<()> {
        let modules: Vec<lens::LensModule> = self
            .reads
            .iter()
            .map(|lens| lens.modules().context("an admitted lens has modules"))
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect();
        let fences: Vec<_> = self
            .reads
            .iter()
            .map(|lens| {
                lens.fence(&self.node)
                    .context("an admitted lens has a fence")
            })
            .collect::<Result<_>>()?;
        let patch = patch.clone();
        let patched = match read_fences(access, &fences).await {
            Ok(held) => {
                access
                    .transact_schema(move |schema| {
                        Box::pin(async move {
                            hold_in(schema, &held).await?;
                            schema
                                .patch_collection_with_migration(&patch, &modules)
                                .await?;
                            Ok::<_, anyhow::Error>(())
                        })
                    })
                    .await
            }
            Err(error) => Err(error),
        };
        patched.map_err(|error| {
                if let Some(missing) = SchemaChangeError::refused_in(error.as_ref()) {
                    return anyhow::anyhow!(
                        "{collection} was not patched: a patch that carries a migration needs both the patch-collection and set-migration node permissions, and this agent lacks {}; the node's administrator grants them",
                        json!(missing)
                    );
                }
                if SourceFenceRefusal::in_chain(error.as_ref()).is_some() {
                    return anyhow::anyhow!(
                        "{collection} was not patched: a migration lens changed after the preview; preview the update again"
                    );
                }
                error.context(format!("{collection} was not patched"))
            })
    }
}

/// Observes each lens `migration` names and admits them together, or says
/// which lens refuses and why; `grant_held` says whether the caller holds
/// the grants binding a lens needs.
pub(super) async fn observe(
    access: &ConfigAccess,
    node_did: &str,
    home: Option<&std::path::Path>,
    migration: &Value,
    grant_held: bool,
) -> Result<MigrationLenses> {
    let sources = migration_sources(migration)?;
    let home =
        home.context("this runtime has no plugin home, where verified lens builds are kept")?;
    let node = identity::Did::new(node_did)
        .map_err(|error| anyhow::anyhow!("the node DID is not ACP-addressable: {error}"))?;
    let reads_of = SourceReads {
        access,
        node: &node,
        home,
    };
    let mut reads = Vec::with_capacity(sources.len());
    for source in &sources {
        reads.push(reads_of.lens(source, grant_held).await?);
    }
    let plan: Vec<LensBinding> = reads
        .iter()
        .map(|lens| LensBinding {
            source: lens.observed.source.clone(),
            cid: lens.observed.cid.clone(),
        })
        .collect();
    let observed: Vec<_> = reads.iter().map(|lens| lens.observed.clone()).collect();
    if !lenses_admission(Step::Admit, Plan::Migration(&plan), &observed) {
        let refusals: Vec<String> = reads
            .iter()
            .filter(|lens| {
                lens.observed.admission != Step::Admit
                    || lens.observed.lens_use != LensUse::Migration
            })
            .map(|lens| match lens.observed.admission {
                Step::Admit => format!(
                    "lens {} was built for use {}; a migration needs use migration",
                    lens.observed.source,
                    lens.observed.lens_use.as_str()
                ),
                _ => lens.refusal(),
            })
            .collect();
        anyhow::bail!(
            "the migration is refused: {}. Build each lens with source build and preview again",
            refusals.join("; ")
        );
    }
    Ok(MigrationLenses { reads, node })
}
