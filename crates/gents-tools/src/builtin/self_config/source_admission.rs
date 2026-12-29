//! The reads of a source install's staged admission (`source_install`), as
//! the calling Agent makes them, shared by `config source` and by a schema
//! migration that names a lens workspace: the workspace, the Node's newest
//! build receipt of it, the sealed build that receipt names, and the fence a
//! publication reads again in its own transaction.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use futures::future::BoxFuture;
use gents_documents::source_workspace::{
    find_workspace, read_receipts, read_tree, receipt_ids, receipt_owners, LensSpec, OwnerRead,
    ReceiptOwners, SourceKind, SourceSpec, SourceWorkspaceDocument, SourceWorkspaceError,
    StoredReceipt, StoredWorkspace,
};
use gents_pack::source::lens::{lens_modules, open_sealed_lens, SealedLens};
use gents_pack::source::page::{open_sealed_page, SealedPage};
use gents_pack::source::view::{open_sealed_view, SealedView};
use gents_pack::source::{open_sealed, SealedArchive};
use gents_protocol::error_chain::PassedThrough;
use gents_store::config_client::schema_gate::SchemaChange;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn, ConfigRead};
use gents_store::local::scratch::{ScratchClass, ScratchRoot};

use super::source_install::{
    artifact_read, install_admission, select_receipt, ArtifactRead, Candidate, LensObserved,
    PreviewRead, ReceiptRead, Sealed, Step, WorkspaceRead,
};

/// The name a scratch lease of this process is held under.
pub(crate) fn scratch_holder() -> String {
    gents_store::local::scratch::runtime_holder(std::process::id())
}

pub(crate) fn coordinate_of(id: &str) -> String {
    format!(
        "{}/{id}",
        gents_documents::source_workspace::PLUGIN_SOURCE_NAMESPACE
    )
}

/// A build's sealed object, read back and hashed again.
pub(crate) enum SealedBuild {
    Plugin(Box<SealedArchive>),
    Lens(SealedLens),
    Page(SealedPage),
    View(SealedView),
}

impl SealedBuild {
    pub(crate) fn archive_digest(&self) -> &str {
        match self {
            Self::Plugin(sealed) => &sealed.archive_digest,
            Self::Lens(sealed) => &sealed.archive_digest,
            Self::Page(sealed) => &sealed.archive_digest,
            Self::View(sealed) => &sealed.archive_digest,
        }
    }

    pub(crate) fn artifact_digest(&self) -> &str {
        match self {
            Self::Plugin(sealed) => &sealed.artifact_digest,
            Self::Lens(sealed) => &sealed.artifact_digest,
            Self::Page(sealed) => &sealed.artifact_digest,
            Self::View(sealed) => &sealed.artifact_digest,
        }
    }
}

/// What each stage of one admission answered.
#[derive(Debug, Clone, Copy)]
struct Stages {
    workspace: WorkspaceRead,
    receipt: ReceiptRead,
    artifact: ArtifactRead,
}

impl Default for Stages {
    fn default() -> Self {
        Self {
            workspace: WorkspaceRead::NotRead,
            receipt: ReceiptRead::NotRead,
            artifact: ArtifactRead::NotRead,
        }
    }
}

/// What the stages of one admission read.
#[derive(Default)]
pub(crate) struct Observed {
    pub(crate) workspace: Option<StoredWorkspace>,
    pub(crate) digest_now: Option<String>,
    pub(crate) receipt: Option<StoredReceipt>,
    pub(crate) sealed: Option<SealedBuild>,
    stages: Stages,
}

impl Observed {
    /// The admission's step once the caller compared what it was presented.
    pub(crate) fn compared(&self, grant_held: bool, preview: PreviewRead) -> Step {
        let Stages {
            workspace,
            receipt,
            artifact,
        } = self.stages;
        install_admission(grant_held, workspace, receipt, artifact, preview)
    }
}

/// What one read of a workspace's builds found in one transaction: what
/// selecting the Node's newest build receipt answered (Lean
/// `SourceInstall.selectReceipt`), that receipt, and the header and digest of
/// the tree it was compared against.
pub(crate) struct BuildRead {
    pub(crate) read: ReceiptRead,
    pub(crate) receipt: Option<StoredReceipt>,
    pub(crate) digest_now: Option<String>,
    pub(crate) header: Option<SourceWorkspaceDocument>,
}

/// Selects the Node's newest build receipt among the rows `owners` read, in
/// `reader`'s transaction and against the tree it reads there.
async fn select_build_over(
    reader: &dyn ConfigRead,
    workspace_doc_id: &str,
    owners: &ReceiptOwners,
) -> Result<BuildRead, SourceWorkspaceError> {
    let tree = read_tree(reader, workspace_doc_id).await?;
    let digest_now = tree.as_ref().and_then(|tree| tree.digest());
    let own = read_receipts(reader, &owners.own).await?;
    let candidates = owners
        .others
        .iter()
        .map(|(_, owner)| Candidate {
            owner: *owner,
            verified: false,
            digest_current: false,
        })
        .chain(own.iter().map(|receipt| Candidate {
            owner: OwnerRead::ThisNode,
            verified: receipt.document.outcome == "verified",
            digest_current: digest_now.as_deref() == Some(receipt.document.source_digest.as_str()),
        }));
    Ok(BuildRead {
        read: select_receipt(candidates),
        receipt: own.last().cloned(),
        digest_now,
        header: tree.map(|tree| tree.header),
    })
}

/// [`select_build_over`] the build receipts of the workspace whose owners
/// the caller's transaction reads as the Node `node`.
pub(crate) async fn select_build_in(
    txn: &ConfigApplyTxn<'_>,
    node: &identity::Did,
    workspace_doc_id: &str,
) -> Result<BuildRead, SourceWorkspaceError> {
    let owners = receipt_owners(txn, node, workspace_doc_id, Some("build")).await?;
    select_build_over(txn, workspace_doc_id, &owners).await
}

/// The admitted inputs of an install, read again in its publishing
/// transaction: the workspace still digests to what the receipt built, and
/// the Node's newest build receipt is still the admitted one and current.
#[derive(Clone)]
pub(crate) struct SourceFence {
    pub(crate) node: identity::Did,
    pub(crate) workspace_doc_id: String,
    pub(crate) receipt_doc_id: String,
}

/// An install whose admitted inputs, those of `workspace_doc_id`, changed
/// before it published.
#[derive(Debug, thiserror::Error)]
#[error("the source this install was admitted from changed before it published")]
pub(crate) struct SourceFenceRefusal {
    pub(crate) step: Step,
    pub(crate) workspace_doc_id: String,
}

impl SourceFenceRefusal {
    /// The fence refusal `error` carries, if any.
    pub(crate) fn in_chain<'e>(error: &'e (dyn std::error::Error + 'static)) -> Option<&'e Self> {
        gents_protocol::error_chain::find_source::<Self>(error)
    }
}

impl SourceFence {
    /// This fence's refusal with `step`.
    pub(crate) fn refusal(&self, step: Step) -> PassedThrough {
        PassedThrough::error(SourceFenceRefusal {
            step,
            workspace_doc_id: self.workspace_doc_id.clone(),
        })
    }

    /// Admits `build` only while the workspace is present, its newest build
    /// is current and verified, and that build is the admitted receipt.
    fn held(&self, build: &BuildRead) -> Result<(), PassedThrough> {
        let workspace = if build.digest_now.is_some() {
            WorkspaceRead::Present
        } else {
            WorkspaceRead::Deleted
        };
        let step = match install_admission(
            true,
            workspace,
            build.read,
            ArtifactRead::Matches,
            PreviewRead::Matches,
        ) {
            Step::Admit
                if build
                    .receipt
                    .as_ref()
                    .map(|receipt| receipt.doc_id.as_str())
                    != Some(self.receipt_doc_id.as_str()) =>
            {
                Step::RefusePreviewMismatch
            }
            step => step,
        };
        match step {
            Step::Admit => Ok(()),
            step => Err(self.refusal(step)),
        }
    }
}

impl gents_pack::pack::PublicationFence for SourceFence {
    fn holds<'t>(
        &'t self,
        txn: &'t ConfigApplyTxn<'_>,
    ) -> BoxFuture<'t, Result<(), PassedThrough>> {
        Box::pin(async move {
            let build = select_build_in(txn, &self.node, &self.workspace_doc_id)
                .await
                .map_err(PassedThrough::error)?;
            self.held(&build)
        })
    }
}

/// A fence whose receipt owners were read where the Node observes them, to
/// be held again in a schema change, whose transaction its actor owns and
/// where owners are not observed.
pub(crate) struct SchemaFence {
    fence: SourceFence,
    owners: ReceiptOwners,
}

impl SchemaFence {
    /// Holds the fence in `schema`'s own transaction: the same receipt rows
    /// are found there, so their owners are the ones read, and the selection
    /// over the tree read there admits the same receipt. A write that
    /// commits after these reads aborts the change at its commit.
    async fn holds_in(&self, schema: &SchemaChange<'_>) -> Result<(), PassedThrough> {
        let workspace = &self.fence.workspace_doc_id;
        let found = receipt_ids(schema, workspace, Some("build"))
            .await
            .map_err(PassedThrough::error)?;
        if !self.owners.read_for(&found) {
            return Err(self.fence.refusal(Step::RefusePreviewMismatch));
        }
        let build = select_build_over(schema, workspace, &self.owners)
            .await
            .map_err(PassedThrough::error)?;
        self.fence.held(&build)
    }
}

/// Reads each fence and the owners of its receipt rows in one read-only
/// transaction, refusing the first that no longer holds.
pub(crate) async fn read_fences(
    access: &ConfigAccess,
    fences: &[SourceFence],
) -> Result<Vec<SchemaFence>> {
    let read = access
        .transact_readonly("source.fence", |txn| {
            Box::pin(async move {
                let mut read = Vec::with_capacity(fences.len());
                for fence in fences {
                    let owners =
                        receipt_owners(txn, &fence.node, &fence.workspace_doc_id, Some("build"))
                            .await?;
                    let build = select_build_over(txn, &fence.workspace_doc_id, &owners).await?;
                    fence.held(&build).map_err(anyhow::Error::new)?;
                    read.push(SchemaFence {
                        fence: fence.clone(),
                        owners,
                    });
                }
                Ok::<_, anyhow::Error>(read)
            })
        })
        .await?;
    #[cfg(any(test, feature = "test-fixtures"))]
    fence_pause::reached().await;
    Ok(read)
}

/// A pause between reading a publication's fences and the schema change that
/// holds them again, for tests that change a source in that window.
#[cfg(any(test, feature = "test-fixtures"))]
pub mod fence_pause {
    use std::sync::Arc;

    nuclei::task_local! {
        static AFTER_FENCES_READ: (Arc<nuclei::sync::Notify>, Arc<nuclei::sync::Notify>);
    }

    /// Runs `future`, notifying `reached` once its fences are read and
    /// waiting for `release` before it publishes.
    pub async fn after_fences_read<F>(
        reached: Arc<nuclei::sync::Notify>,
        release: Arc<nuclei::sync::Notify>,
        future: F,
    ) -> F::Output
    where
        F: std::future::Future,
    {
        AFTER_FENCES_READ.scope((reached, release), future).await
    }

    pub(crate) async fn reached() {
        if let Ok((reached, release)) = AFTER_FENCES_READ.try_with(Clone::clone) {
            reached.notify_one();
            release.notified().await;
        }
    }
}

/// Holds every fence in the schema change, before it changes anything.
pub(crate) async fn hold_in(schema: &SchemaChange<'_>, fences: &[SchemaFence]) -> Result<()> {
    for fence in fences {
        fence.holds_in(schema).await.map_err(anyhow::Error::new)?;
    }
    Ok(())
}

/// What one lens workspace a plan binds was observed to be: its own staged
/// admission as a lens (a bound lens presents no preview of its own: the
/// dependant's preview binds its receipt), its receipt, and its sealed
/// module with the arguments it runs with.
pub(crate) struct LensRead {
    pub(crate) observed: LensObserved,
    pub(crate) receipt: Option<StoredReceipt>,
    pub(crate) workspace_doc_id: Option<String>,
    pub(crate) sealed: Option<SealedLens>,
    pub(crate) spec: Option<LensSpec>,
}

impl LensRead {
    /// The modules DefraDB runs for the lens, once it is admitted.
    pub(crate) fn modules(&self) -> Option<Vec<lens::LensModule>> {
        let (sealed, spec) = (self.sealed.as_ref()?, self.spec.as_ref()?);
        (self.observed.admission == Step::Admit)
            .then(|| lens_modules(&sealed.bytes, spec.arguments.as_ref()))
    }

    /// The fence its publication reads again, once it is admitted.
    pub(crate) fn fence(&self, node: &identity::Did) -> Option<SourceFence> {
        Some(SourceFence {
            node: node.clone(),
            workspace_doc_id: self.workspace_doc_id.clone()?,
            receipt_doc_id: self.receipt.as_ref()?.doc_id.clone(),
        })
    }

    /// Why the lens is not admitted, in words a model reads.
    pub(crate) fn refusal(&self) -> String {
        let source = &self.observed.source;
        match self.observed.admission {
            Step::Admit => format!("lens {source} is admitted"),
            Step::RefuseGrant => format!(
                "binding lens {source} needs the tools category of self_config and the schema tool"
            ),
            Step::RefuseDeleted => format!("lens workspace {source} does not exist"),
            Step::RefuseKindMismatch => format!("{source} is not a lens workspace"),
            Step::RefuseNoReceipt | Step::RefuseForeignAttestor => {
                format!("lens {source} has no build attested by this node")
            }
            Step::RefuseUnverified => format!("lens {source}'s newest build is not verified"),
            Step::RefuseStale => format!("lens {source} changed after its last verified build"),
            Step::RefuseArchiveMissing | Step::RefuseArtifactMismatch => {
                format!("lens {source}'s verified build is no longer on this host")
            }
            _ => format!("lens {source} could not be read"),
        }
    }
}

/// The reads one admission makes, as the calling Agent.
pub(crate) struct SourceReads<'a> {
    pub(crate) access: &'a ConfigAccess,
    pub(crate) node: &'a identity::Did,
    pub(crate) home: &'a Path,
}

impl SourceReads<'_> {
    pub(crate) async fn workspace(&self, id: &str) -> Result<Option<StoredWorkspace>> {
        let owner = self.node.as_str();
        Ok(self
            .access
            .transact_readonly("source.find", |txn| {
                Box::pin(async move { find_workspace(txn, owner, id).await })
            })
            .await?)
    }

    async fn select_build(&self, workspace_doc_id: &str) -> Result<BuildRead> {
        let node = self.node;
        Ok(self
            .access
            .transact_readonly("source.select_build", |txn| {
                Box::pin(async move { select_build_in(txn, node, workspace_doc_id).await })
            })
            .await?)
    }

    /// The sealed build the receipt names, hashed again under a lease of
    /// the workspace's scratch key.
    async fn sealed(
        &self,
        workspace: &StoredWorkspace,
        archive_digest: &str,
    ) -> Result<Option<SealedBuild>> {
        let home: PathBuf = self.home.to_owned();
        let key = workspace.doc_id.clone();
        let id = workspace.document.workspace_id.clone();
        let spec = SourceSpec::decode(workspace.document.kind, &workspace.document.spec)?;
        let archive_digest = archive_digest.to_owned();
        nuclei::task::spawn_blocking(move || -> Result<Option<SealedBuild>> {
            let lease =
                ScratchRoot::open(&home)?.acquire(ScratchClass::Source, &key, &scratch_holder())?;
            let sealed = match spec {
                SourceSpec::Plugin(_) => open_sealed(&lease, &coordinate_of(&id), &archive_digest)?
                    .map(|sealed| SealedBuild::Plugin(Box::new(sealed))),
                SourceSpec::Lens(spec) => {
                    open_sealed_lens(&lease, &archive_digest, spec.arguments.as_ref())?
                        .map(SealedBuild::Lens)
                }
                SourceSpec::Page(_) => {
                    open_sealed_page(&lease, &archive_digest)?.map(SealedBuild::Page)
                }
                SourceSpec::View(_) => {
                    open_sealed_view(&lease, &archive_digest)?.map(SealedBuild::View)
                }
            };
            lease.release()?;
            Ok(sealed)
        })
        .join()
        .await
        .map_err(|error| anyhow!("reading the sealed build did not finish: {error}"))?
    }

    /// Runs the admission of workspace `id` as a `wanted` until it admits,
    /// refuses, or reaches the preview comparison, which is the caller's.
    pub(crate) async fn stage(
        &self,
        id: &str,
        wanted: SourceKind,
        grant_held: bool,
    ) -> Result<(Step, Observed)> {
        let mut observed = Observed::default();
        loop {
            let step = observed.compared(grant_held, PreviewRead::NotCompared);
            match step {
                Step::ReadWorkspace => {
                    observed.workspace = self.workspace(id).await?;
                    observed.stages.workspace = match &observed.workspace {
                        None => WorkspaceRead::Deleted,
                        Some(found) if found.document.kind != wanted => WorkspaceRead::OtherKind,
                        Some(_) => WorkspaceRead::Present,
                    };
                }
                Step::ReadReceipt => {
                    let doc_id = observed
                        .workspace
                        .as_ref()
                        .map(|found| found.doc_id.clone());
                    let build = self
                        .select_build(doc_id.as_deref().unwrap_or_default())
                        .await?;
                    observed.stages.receipt = build.read;
                    observed.receipt = build.receipt;
                    observed.digest_now = build.digest_now;
                    match (build.header, observed.workspace.as_mut()) {
                        (Some(header), Some(found)) => {
                            if header.kind != wanted {
                                observed.stages.workspace = WorkspaceRead::OtherKind;
                            }
                            found.document = header;
                        }
                        _ => observed.stages.workspace = WorkspaceRead::Deleted,
                    }
                }
                Step::ReadArtifact => {
                    let named = observed.receipt.as_ref().map(|receipt| &receipt.document);
                    let named_archive = named
                        .and_then(|receipt| receipt.archive_digest.clone())
                        .unwrap_or_default();
                    let named_artifact = named
                        .and_then(|receipt| receipt.artifact_digest.clone())
                        .unwrap_or_default();
                    observed.sealed = match &observed.workspace {
                        Some(found) if !named_archive.is_empty() => {
                            self.sealed(found, &named_archive).await?
                        }
                        _ => None,
                    };
                    observed.stages.artifact = artifact_read(
                        &named_archive,
                        &named_artifact,
                        observed.sealed.as_ref().map(|sealed| Sealed {
                            archive: sealed.archive_digest(),
                            artifact: sealed.artifact_digest(),
                        }),
                    );
                }
                _ => return Ok((step, observed)),
            }
        }
    }

    /// The lens workspace `source` as a plan that binds it observes it; the
    /// caller says whether it holds the grants publishing a lens needs
    /// (`source_install::install_grants`).
    pub(crate) async fn lens(&self, source: &str, grant_held: bool) -> Result<LensRead> {
        let (step, observed) = self.stage(source, SourceKind::Lens, grant_held).await?;
        let admission = match step {
            Step::ComparePreview => Step::Admit,
            step => step,
        };
        let spec = observed.workspace.as_ref().and_then(|found| {
            match SourceSpec::decode(found.document.kind, &found.document.spec) {
                Ok(SourceSpec::Lens(spec)) => Some(spec),
                _ => None,
            }
        });
        let sealed = match observed.sealed {
            Some(SealedBuild::Lens(sealed)) => Some(sealed),
            _ => None,
        };
        Ok(LensRead {
            observed: LensObserved {
                source: source.to_owned(),
                admission,
                cid: observed
                    .receipt
                    .as_ref()
                    .and_then(|receipt| receipt.document.artifact_digest.clone())
                    .unwrap_or_default(),
                lens_use: spec
                    .as_ref()
                    .map_or(gents_documents::source_workspace::LensUse::View, |spec| {
                        spec.lens_use
                    }),
            },
            receipt: observed.receipt,
            workspace_doc_id: observed.workspace.map(|found| found.doc_id),
            sealed,
            spec,
        })
    }
}
