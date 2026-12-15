//! The decisions of a source install (Lean `Tools.SourceInstall`): what the
//! next read is, which build receipt is the Node's, whether the sealed bytes
//! are the receipt's, and what call repairs a refusal. Each is a pure
//! function of what the install observed. What a publication does with each
//! pin is the pack owner's (`gents_pack::pack::publication`).

use gents_documents::source_workspace::{
    attested_by_node, LensBinding, LensUse, OwnerRead, SourceKind,
};
use gents_pack::source::{host_compiler, Target};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceRead {
    NotRead,
    Deleted,
    OtherKind,
    Present,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptRead {
    NotRead,
    Absent,
    AttestorUnknown,
    AttestorForeign,
    Unverified,
    Stale,
    Current,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactRead {
    NotRead,
    ArchiveMissing,
    ArtifactDiffers,
    Matches,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewRead {
    NotCompared,
    Differs,
    Matches,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    ReadWorkspace,
    ReadReceipt,
    ReadArtifact,
    ComparePreview,
    Admit,
    RefuseGrant,
    RefuseDeleted,
    RefuseKindMismatch,
    RefuseNoReceipt,
    RefuseUnknownAttestor,
    RefuseForeignAttestor,
    RefuseUnverified,
    RefuseStale,
    RefuseArchiveMissing,
    RefuseArtifactMismatch,
    RefusePreviewMismatch,
}

/// The next step of an install: a stage is read only when every stage
/// before it passed, and the grant is the first.
pub fn install_admission(
    grant_held: bool,
    workspace: WorkspaceRead,
    receipt: ReceiptRead,
    artifact: ArtifactRead,
    preview: PreviewRead,
) -> Step {
    if !grant_held {
        return Step::RefuseGrant;
    }
    match workspace {
        WorkspaceRead::NotRead => return Step::ReadWorkspace,
        WorkspaceRead::Deleted => return Step::RefuseDeleted,
        WorkspaceRead::OtherKind => return Step::RefuseKindMismatch,
        WorkspaceRead::Present => {}
    }
    match receipt {
        ReceiptRead::NotRead => return Step::ReadReceipt,
        ReceiptRead::Absent => return Step::RefuseNoReceipt,
        ReceiptRead::AttestorUnknown => return Step::RefuseUnknownAttestor,
        ReceiptRead::AttestorForeign => return Step::RefuseForeignAttestor,
        ReceiptRead::Unverified => return Step::RefuseUnverified,
        ReceiptRead::Stale => return Step::RefuseStale,
        ReceiptRead::Current => {}
    }
    match artifact {
        ArtifactRead::NotRead => return Step::ReadArtifact,
        ArtifactRead::ArchiveMissing => return Step::RefuseArchiveMissing,
        ArtifactRead::ArtifactDiffers => return Step::RefuseArtifactMismatch,
        ArtifactRead::Matches => {}
    }
    match preview {
        PreviewRead::NotCompared => Step::ComparePreview,
        PreviewRead::Differs => Step::RefusePreviewMismatch,
        PreviewRead::Matches => Step::Admit,
    }
}

fn receipt_read(verified: bool, digest_current: bool) -> ReceiptRead {
    if !verified {
        ReceiptRead::Unverified
    } else if !digest_current {
        ReceiptRead::Stale
    } else {
        ReceiptRead::Current
    }
}

fn own(read: ReceiptRead) -> bool {
    matches!(
        read,
        ReceiptRead::Unverified | ReceiptRead::Stale | ReceiptRead::Current
    )
}

/// The receipt selected after one more candidate, in creation order: only a
/// receipt whose owner reads as this Node is selected, and the newest is the
/// one.
pub fn select_step(
    selected: ReceiptRead,
    owner: OwnerRead,
    verified: bool,
    digest_current: bool,
) -> ReceiptRead {
    if attested_by_node(owner) {
        receipt_read(verified, digest_current)
    } else if own(selected) {
        selected
    } else if owner == OwnerRead::Unknown || selected == ReceiptRead::AttestorUnknown {
        ReceiptRead::AttestorUnknown
    } else {
        ReceiptRead::AttestorForeign
    }
}

/// One build receipt found for the workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    pub owner: OwnerRead,
    pub verified: bool,
    pub digest_current: bool,
}

/// The receipt an install reads, from the workspace's build receipts oldest
/// first.
pub fn select_receipt(candidates: impl IntoIterator<Item = Candidate>) -> ReceiptRead {
    candidates
        .into_iter()
        .fold(ReceiptRead::Absent, |selected, candidate| {
            select_step(
                selected,
                candidate.owner,
                candidate.verified,
                candidate.digest_current,
            )
        })
}

/// The digests of a sealed object as the install hashed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sealed<'a> {
    pub archive: &'a str,
    pub artifact: &'a str,
}

/// Whether the sealed bytes are the receipt's: found by the archive digest
/// it names, then compared by the artifact digest their owner derives.
pub fn artifact_read(
    named_archive: &str,
    named_artifact: &str,
    sealed: Option<Sealed<'_>>,
) -> ArtifactRead {
    match sealed {
        None => ArtifactRead::ArchiveMissing,
        Some(held) if held.archive != named_archive => ArtifactRead::ArchiveMissing,
        Some(held) if held.artifact != named_artifact => ArtifactRead::ArtifactDiffers,
        Some(_) => ArtifactRead::Matches,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fix {
    None,
    Grant,
    Build,
    Preview,
    NameAnotherWorkspace,
    Retry,
}

/// The call that repairs a refusal.
pub fn refusal_fix(step: Step) -> Fix {
    match step {
        Step::RefuseGrant => Fix::Grant,
        Step::RefuseKindMismatch => Fix::NameAnotherWorkspace,
        Step::RefuseUnknownAttestor => Fix::Retry,
        Step::RefuseNoReceipt
        | Step::RefuseForeignAttestor
        | Step::RefuseUnverified
        | Step::RefuseStale
        | Step::RefuseArchiveMissing
        | Step::RefuseArtifactMismatch => Fix::Build,
        Step::RefusePreviewMismatch => Fix::Preview,
        Step::ReadWorkspace
        | Step::ReadReceipt
        | Step::ReadArtifact
        | Step::ComparePreview
        | Step::Admit
        | Step::RefuseDeleted => Fix::None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grant {
    ToolsCategory,
    PackAuthority,
    PackInstall,
    SchemaTool,
}

/// The grants a build needs: pack authority only when a host program runs.
pub fn build_grants(target: Target) -> Vec<Grant> {
    if host_compiler(target) {
        vec![Grant::ToolsCategory, Grant::PackAuthority]
    } else {
        vec![Grant::ToolsCategory]
    }
}

/// The grants publishing a kind needs.
pub fn install_grants(kind: SourceKind) -> Vec<Grant> {
    match kind {
        SourceKind::Plugin => vec![Grant::ToolsCategory, Grant::PackInstall],
        SourceKind::Page => vec![Grant::ToolsCategory],
        SourceKind::Lens | SourceKind::View => vec![Grant::ToolsCategory, Grant::SchemaTool],
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Chain {
    InstallNow,
    ReturnPreview,
    Nothing,
}

/// What `source build` with `install: true` does once the build is verified.
pub fn install_chain(kind: SourceKind) -> Chain {
    match kind {
        SourceKind::Plugin | SourceKind::Page => Chain::InstallNow,
        SourceKind::View => Chain::ReturnPreview,
        SourceKind::Lens => Chain::Nothing,
    }
}

/// Whether `source install` publishes a kind by itself: a lens is published
/// only by the view or migration that binds it.
pub fn published_alone(kind: SourceKind) -> bool {
    !matches!(kind, SourceKind::Lens)
}

/// What an install publishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan<'a> {
    Plugin,
    Page,
    View(Option<&'a LensBinding>),
    Migration(&'a [LensBinding]),
}

impl Plan<'_> {
    /// The lenses the plan needs and the use each must have been built for,
    /// read from the frozen plan and never supplied beside it.
    pub fn required(&self) -> Vec<(&LensBinding, LensUse)> {
        match self {
            Self::Plugin | Self::Page => Vec::new(),
            Self::View(lens) => lens.iter().map(|lens| (*lens, LensUse::View)).collect(),
            Self::Migration(lenses) => lenses
                .iter()
                .map(|lens| (lens, LensUse::Migration))
                .collect(),
        }
    }
}

/// What the install observed of one lens workspace: its own staged
/// admission as a lens, the lens ID of the receipt it admitted, and the use
/// its spec names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LensObserved {
    pub source: String,
    pub admission: Step,
    pub cid: String,
    #[serde(rename = "use")]
    pub lens_use: LensUse,
}

/// Whether an install that binds lenses is admitted: its own admission, and
/// every lens its plan binds admitted, the build the plan pins, and built
/// for the plan's use.
pub fn lenses_admission(own: Step, plan: Plan<'_>, observed: &[LensObserved]) -> bool {
    own == Step::Admit
        && plan.required().into_iter().all(|(lens, lens_use)| {
            observed.iter().any(|seen| {
                seen.source == lens.source
                    && seen.admission == Step::Admit
                    && seen.cid == lens.cid
                    && seen.lens_use == lens_use
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_lean_vocab::families;

    #[test]
    fn admission_replays_the_model() {
        families::source_install_admission::replay::<
            ArtifactRead,
            PreviewRead,
            ReceiptRead,
            Step,
            WorkspaceRead,
        >(|input| {
            install_admission(
                input.grant_held,
                input.workspace,
                input.receipt,
                input.artifact,
                input.preview,
            )
        });
    }

    #[test]
    fn select_step_replays_the_model() {
        families::source_install_select_step::replay::<OwnerRead, ReceiptRead>(|input| {
            select_step(
                input.selected,
                input.owner,
                input.verified,
                input.digest_current,
            )
        });
    }

    #[test]
    fn select_receipt_replays_the_model() {
        families::source_install_select_receipt::replay::<OwnerRead, ReceiptRead>(|input| {
            select_receipt(input.candidates.iter().map(|candidate| Candidate {
                owner: candidate.owner,
                verified: candidate.verified,
                digest_current: candidate.digest_current,
            }))
        });
    }

    #[test]
    fn artifact_read_replays_the_model() {
        families::source_install_artifact_read::replay::<ArtifactRead>(|input| {
            artifact_read(
                &input.named_archive,
                &input.named_artifact,
                input.sealed.as_ref().map(|sealed| Sealed {
                    archive: &sealed.archive,
                    artifact: &sealed.artifact,
                }),
            )
        });
    }

    #[test]
    fn refusal_fix_replays_the_model() {
        families::source_install_refusal_fix::replay::<Fix, Step>(|input| refusal_fix(input.step));
    }

    #[test]
    fn build_grants_replay_the_model() {
        families::source_install_build_grants::replay::<Grant, Target>(|input| {
            build_grants(input.target)
        });
    }

    #[test]
    fn install_grants_replay_the_model() {
        families::source_install_install_grants::replay::<Grant, SourceKind>(|input| {
            install_grants(input.kind)
        });
    }

    #[derive(Debug, Clone, Copy, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum PlanKind {
        Plugin,
        Page,
        View,
        Migration,
    }

    #[test]
    fn lenses_admission_replays_the_model() {
        families::source_install_lenses_admission::replay::<PlanKind, Step, LensUse>(|input| {
            let lenses: Vec<LensBinding> = gents_lean_vocab::family::recode(&input.lenses);
            let observed: Vec<LensObserved> = gents_lean_vocab::family::recode(&input.observed);
            let plan = match input.plan {
                PlanKind::Plugin => Plan::Plugin,
                PlanKind::Page => Plan::Page,
                PlanKind::View => Plan::View(lenses.first()),
                PlanKind::Migration => Plan::Migration(&lenses),
            };
            lenses_admission(input.own, plan, &observed)
        });
    }

    #[test]
    fn published_alone_replays_the_model() {
        families::source_install_published_alone::replay::<SourceKind>(|input| {
            published_alone(input.kind)
        });
    }

    #[test]
    fn the_install_chain_replays_the_model() {
        families::source_install_chain::replay::<Chain, SourceKind>(|input| {
            install_chain(input.kind)
        });
    }
}
