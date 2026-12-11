//! `source preview install` and `source install`: the staged admission of
//! `source_install::install_admission`, then one publication through the
//! pack owner, which installs the sealed archive and moves every staged pin
//! in the same transaction or publishes nothing.

use super::receipts::new_attempt;
use super::*;
use crate::builtin::self_config::source_install::{
    artifact_read, install_admission, install_grants, refusal_fix, select_receipt, ArtifactRead,
    Candidate, Fix, Grant, PreviewRead, ReceiptRead, Sealed, Step, WorkspaceRead,
};
use futures::future::BoxFuture;
use gents_documents::source_workspace::{attested_receipts, StoredReceipt};
use gents_pack::pack::node_packs::PublicationGuards;
use gents_pack::pack::store::PackStore;
use gents_pack::pack::{
    plan_archive_pins, PackSource, PinMigrationError, PinPlan, PinRefusal, PinsToMove, Publication,
    PublicationFence,
};
use gents_pack::source::{open_sealed, SealedArchive};
use gents_protocol::error_chain::PassedThrough;
use gents_store::config_client::ConfigApplyTxn;
use gents_store::local::scratch::{ScratchClass, ScratchRoot};

/// What the stages of one admission read.
#[derive(Default)]
pub(super) struct Observed {
    pub(super) workspace: Option<StoredWorkspace>,
    pub(super) digest_now: Option<String>,
    pub(super) receipt: Option<StoredReceipt>,
    pub(super) sealed: Option<SealedArchive>,
    pub(super) pins: Option<PinPlan>,
}

impl Observed {
    /// What a preview shows and an install presents back: the receipt, the
    /// exact sealed bytes and the pin plan, with the installation and every
    /// Tools before value it read (Lean `SourceInstall.PreviewRead`).
    fn token(&self) -> Option<String> {
        let (receipt, sealed, pins) = (
            self.receipt.as_ref()?,
            self.sealed.as_ref()?,
            self.pins.as_ref()?,
        );
        let bound = json!([receipt.doc_id, sealed.archive_digest, pins.digest()]);
        Some(format!(
            "sha256:{}",
            gents_pack::plugin::store::content_digest_hex(bound.to_string().as_bytes())
        ))
    }
}

/// What an install compares at the preview stage.
#[derive(Debug, Clone, Copy)]
pub(super) enum Presented<'a> {
    /// Nothing: the call is the preview.
    Nothing,
    /// The digest the preview returned.
    Token(&'a str),
    /// The build receipt this call just wrote: `source build` with `install`
    /// installs exactly that build.
    Build(&'a str),
}

/// The admitted inputs of an install, read again in its publishing
/// transaction: the workspace still digests to what the receipt built, and
/// the Node's newest build receipt is still the admitted one and current.
struct SourceFence {
    node: identity::Did,
    workspace_doc_id: String,
    receipt_doc_id: String,
}

/// An install whose admitted inputs changed before it published.
#[derive(Debug, thiserror::Error)]
#[error("the source this install was admitted from changed before it published")]
pub(super) struct SourceFenceRefusal {
    step: Step,
}

impl SourceFenceRefusal {
    /// The admission step the fence refused with, if `error` carries one.
    fn in_chain(error: &(dyn std::error::Error + 'static)) -> Option<Step> {
        gents_protocol::error_chain::find_source::<Self>(error).map(|refusal| refusal.step)
    }
}

/// The Node's newest build receipt of the workspace, what it answers, and
/// the workspace's digest now, in the caller's transaction (Lean
/// `SourceInstall.selectReceipt`).
async fn select_build_in(
    txn: &ConfigApplyTxn<'_>,
    node: &identity::Did,
    workspace_doc_id: &str,
) -> Result<(ReceiptRead, Option<StoredReceipt>, Option<String>), SourceWorkspaceError> {
    let digest_now = read_tree(txn, workspace_doc_id)
        .await?
        .and_then(|tree| tree.digest());
    let attested = attested_receipts(txn, node, workspace_doc_id, Some("build")).await?;
    let candidates = attested
        .others
        .iter()
        .map(|(_, owner)| Candidate {
            owner: *owner,
            verified: false,
            digest_current: false,
        })
        .chain(attested.own.iter().map(|receipt| Candidate {
            owner: gents_documents::source_workspace::OwnerRead::ThisNode,
            verified: receipt.document.outcome == "verified",
            digest_current: digest_now.as_deref() == Some(receipt.document.source_digest.as_str()),
        }));
    let read = select_receipt(candidates);
    Ok((read, attested.own.last().cloned(), digest_now))
}

impl PublicationFence for SourceFence {
    fn holds<'t>(
        &'t self,
        txn: &'t ConfigApplyTxn<'_>,
    ) -> BoxFuture<'t, Result<(), PassedThrough>> {
        Box::pin(async move {
            let (read, own, digest_now) = select_build_in(txn, &self.node, &self.workspace_doc_id)
                .await
                .map_err(PassedThrough::error)?;
            let workspace = if digest_now.is_some() {
                WorkspaceRead::Present
            } else {
                WorkspaceRead::Deleted
            };
            let step = match install_admission(
                true,
                workspace,
                read,
                ArtifactRead::Matches,
                PreviewRead::Matches,
            ) {
                Step::Admit
                    if own.as_ref().map(|receipt| receipt.doc_id.as_str())
                        != Some(self.receipt_doc_id.as_str()) =>
                {
                    Step::RefusePreviewMismatch
                }
                step => step,
            };
            match step {
                Step::Admit => Ok(()),
                step => Err(PassedThrough::error(SourceFenceRefusal { step })),
            }
        })
    }
}

pub(super) fn coordinate_of(id: &str) -> String {
    format!("{}/{id}", gents_documents::PLUGIN_SOURCE_NAMESPACE)
}

fn grant_name(grant: Grant) -> &'static str {
    match grant {
        Grant::ToolsCategory => "the tools category of self_config",
        Grant::PackAuthority => "self_config.enable_pack_authority",
        Grant::PackInstall => "self_config.enable_pack_install",
        Grant::SchemaTool => "built_ins.enable_schema_tool",
    }
}

/// The message and next call of a refused install, chosen by the fix the
/// model names for the refusal.
fn refusal(
    id: &str,
    wanted: SourceKind,
    step: Step,
    observed: &Observed,
    retry: Value,
) -> CommandGuidance {
    let short = |digest: Option<&str>| {
        digest.map_or_else(
            || "nothing".to_owned(),
            |digest| digest.chars().take(19).collect::<String>(),
        )
    };
    let receipt = observed.receipt.as_ref().map(|receipt| &receipt.document);
    let message = match step {
        Step::RefuseGrant => format!(
            "source {id}: installing a {wanted} needs {} on this agent's Tools.",
            install_grants(wanted)
                .into_iter()
                .map(grant_name)
                .collect::<Vec<_>>()
                .join(" and ")
        ),
        Step::RefuseDeleted => format!("source {id} no longer exists; nothing was installed."),
        Step::RefuseKindMismatch => format!(
            "{id} is a {} workspace; this call needs a {wanted} workspace.",
            observed
                .workspace
                .as_ref()
                .map_or("different", |workspace| workspace.document.kind.as_str())
        ),
        Step::RefuseNoReceipt => format!("source {id} has no build on this node."),
        Step::RefuseUnknownAttestor => format!(
            "source {id}'s build could not be checked: the node could not read who attested it. Nothing was installed; the same call can be made again."
        ),
        Step::RefuseForeignAttestor => {
            format!("source {id} has no build attested by this node; nothing was installed.")
        }
        Step::RefuseUnverified => format!(
            "source {id}'s build is not verified: {}.",
            receipt.map_or("unknown", |receipt| receipt.outcome.as_str())
        ),
        Step::RefuseStale => format!(
            "source {id} changed after its last verified build (built {}…, now {}…); nothing was installed.",
            short(receipt.map(|receipt| receipt.source_digest.as_str())),
            short(observed.digest_now.as_deref())
        ),
        Step::RefuseArchiveMissing => format!(
            "source {id}'s verified build is no longer on this host; nothing was installed."
        ),
        Step::RefuseArtifactMismatch => format!(
            "source {id}'s stored build is not the one its receipt names; nothing was installed."
        ),
        Step::RefusePreviewMismatch => {
            format!("source {id} is not what that preview showed; nothing was installed.")
        }
        Step::ReadWorkspace
        | Step::ReadReceipt
        | Step::ReadArtifact
        | Step::ComparePreview
        | Step::Admit => format!("source {id} was not installed."),
    };
    let next_call = match refusal_fix(step) {
        Fix::None => Value::Null,
        Fix::Grant => json!({"argv":["tools","get"]}),
        Fix::Build => json!({"argv":["source","build",id]}),
        Fix::Preview => json!({"argv":["source","preview","install",id]}),
        Fix::NameAnotherWorkspace => {
            json!({"argv":["source","list"],"options":{"kind":wanted.as_str()}})
        }
        Fix::Retry => retry,
    };
    CommandGuidance { message, next_call }
}

impl ConfigCommandTool {
    pub(super) fn source_holds(&self, grants: &[Grant]) -> bool {
        let held = self.core.held_grants();
        grants.iter().all(|grant| match grant {
            Grant::ToolsCategory => self.categories.contains("tools"),
            Grant::PackAuthority => held.pack_authority,
            Grant::PackInstall => held.pack_install,
            Grant::SchemaTool => false,
        })
    }

    pub(super) fn source_home(&self) -> Result<std::path::PathBuf> {
        Ok(self
            .plugins
            .store_writer()
            .context("this runtime has no plugin home")?
            .home()
            .to_owned())
    }

    /// The Node's newest build receipt of the workspace and what it answers,
    /// read with the workspace's current digest in one transaction.
    async fn source_select_build(
        &self,
        workspace_doc_id: &str,
    ) -> Result<(ReceiptRead, Option<StoredReceipt>, Option<String>)> {
        let (access, node) = self.source_node()?;
        Ok(access
            .transact_readonly("source.select_build", |txn| {
                let node = &node;
                Box::pin(async move { select_build_in(txn, node, workspace_doc_id).await })
            })
            .await?)
    }

    /// The sealed archive the receipt names, hashed again under a lease of
    /// the workspace's scratch key.
    async fn source_sealed(
        &self,
        workspace: &StoredWorkspace,
        archive_digest: &str,
    ) -> Result<Option<SealedArchive>> {
        let home = self.source_home()?;
        let key = workspace.doc_id.clone();
        let coordinate = coordinate_of(&workspace.document.workspace_id);
        let archive_digest = archive_digest.to_owned();
        nuclei::task::spawn_blocking(move || -> Result<Option<SealedArchive>> {
            let lease = ScratchRoot::open(&home)?.acquire(
                ScratchClass::Source,
                &key,
                &build::scratch_holder(),
            )?;
            let sealed = open_sealed(&lease, &coordinate, &archive_digest)?;
            lease.release()?;
            Ok(sealed)
        })
        .join()
        .await
        .map_err(|error| anyhow!("reading the sealed build did not finish: {error}"))?
    }

    /// Runs the admission until it admits, refuses, or reaches the preview
    /// comparison with no digest presented.
    pub(super) async fn source_admission(
        &self,
        id: &str,
        wanted: SourceKind,
        grant_held: bool,
        presented: Presented<'_>,
    ) -> Result<(Step, Observed)> {
        let mut observed = Observed::default();
        let (mut workspace, mut receipt, mut artifact, mut preview) = (
            WorkspaceRead::NotRead,
            ReceiptRead::NotRead,
            ArtifactRead::NotRead,
            PreviewRead::NotCompared,
        );
        loop {
            let step = install_admission(grant_held, workspace, receipt, artifact, preview);
            match step {
                Step::ReadWorkspace => {
                    observed.workspace = self.source_workspace_if_present(id).await?;
                    workspace = match &observed.workspace {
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
                    let (read, own, digest_now) = self
                        .source_select_build(doc_id.as_deref().unwrap_or_default())
                        .await?;
                    (receipt, observed.receipt, observed.digest_now) = (read, own, digest_now);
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
                            self.source_sealed(found, &named_archive).await?
                        }
                        _ => None,
                    };
                    artifact = artifact_read(
                        &named_archive,
                        &named_artifact,
                        observed.sealed.as_ref().map(|sealed| Sealed {
                            archive: &sealed.archive_digest,
                            artifact: &sealed.artifact_digest,
                        }),
                    );
                }
                Step::ComparePreview => {
                    if let Some(sealed) = &observed.sealed {
                        observed.pins = Some(
                            plan_archive_pins(
                                &self.core.access()?,
                                self.core.node_did(),
                                &sealed.archive,
                                PinsToMove::EveryPrevious,
                            )
                            .await?,
                        );
                    }
                    let matches = match presented {
                        Presented::Nothing => return Ok((step, observed)),
                        Presented::Token(token) => observed.token().as_deref() == Some(token),
                        Presented::Build(doc_id) => observed
                            .receipt
                            .as_ref()
                            .is_some_and(|receipt| receipt.doc_id == doc_id),
                    };
                    preview = if matches {
                        PreviewRead::Matches
                    } else {
                        PreviewRead::Differs
                    };
                }
                _ => return Ok((step, observed)),
            }
        }
    }

    pub(super) async fn source_install(&self, argv: &[String], commit: bool) -> Result<String> {
        let parsed = ParsedArgs::parse_allowed(
            argv,
            &[],
            Some((
                &["digest"],
                "source install takes options.digest from its preview",
            )),
        )?;
        let [id] = parsed.positionals.as_slice() else {
            bail!("source install takes one workspace ID");
        };
        let presented = parsed.one("digest")?;
        if commit && presented.is_none() {
            return Err(CommandGuidance {
                message: format!("source install needs options.digest from the preview of {id}."),
                next_call: json!({"argv":["source","preview","install",id]}),
            }
            .into());
        }
        self.source_install_admitted(
            id,
            match presented.filter(|_| commit) {
                Some(token) => Presented::Token(token),
                None => Presented::Nothing,
            },
        )
        .await
    }

    /// Admits and publishes the plugin workspace `id`. With nothing presented
    /// it stops at the preview and reports what an install would publish.
    pub(super) async fn source_install_admitted(
        &self,
        id: &str,
        presented: Presented<'_>,
    ) -> Result<String> {
        let wanted = SourceKind::Plugin;
        let coordinate = coordinate_of(id);
        let grant_held = self.source_holds(&install_grants(wanted));
        if grant_held && !matches!(presented, Presented::Nothing) {
            if let Some(workspace) = self.source_workspace_if_present(id).await? {
                self.source_reconcile_installs(&workspace, &coordinate)
                    .await?;
            }
        }
        let (step, observed) = self
            .source_admission(id, wanted, grant_held, presented)
            .await?;
        let retry = match presented {
            Presented::Token(token) => {
                json!({"argv":["source","install",id],"options":{"digest":token}})
            }
            Presented::Nothing | Presented::Build(_) => {
                json!({"argv":["source","preview","install",id]})
            }
        };
        let (Some(workspace), Some(receipt), Some(sealed), Some(pins), Some(token)) = (
            observed.workspace.as_ref(),
            observed.receipt.as_ref(),
            observed.sealed.as_ref(),
            observed.pins.as_ref(),
            observed.token(),
        ) else {
            return Err(refusal(id, wanted, step, &observed, retry).into());
        };
        let pins_left: Vec<Value> = pins
            .found()
            .iter()
            .filter(|found| !found.observation.staged())
            .map(|found| json!({"tools": found.tools, "plugin": found.plugin, "pin": found.pin}))
            .collect();
        let ready = pins.publication() == Publication::Published;
        match step {
            Step::ComparePreview => {
                return ordered! {
                    "committed": false,
                    "ready": ready,
                    "plugin": coordinate,
                    "digest": ready.then_some(&token),
                    "archive_digest": sealed.archive_digest,
                    "artifact_digest": sealed.artifact_digest,
                    "source_digest": receipt.document.source_digest,
                    "build_receipt_id": receipt.document.receipt_id,
                    "pins_to_move": pins.moving(),
                    "pins_left": pins_left,
                    "guidance": (!ready).then_some("Each of pins_left pins this plugin to a digest the install does not replace; publishing beside it would change what it selects. Move or clear that pin with tools update, then preview again."),
                    "apply_with": ready.then(|| json!({"argv":["source","install",id],"options":{"digest":token}})),
                    "next_call": (!ready).then(|| json!({"argv":["tools","get"]})),
                }
                .pretty();
            }
            Step::Admit => {}
            _ => return Err(refusal(id, wanted, step, &observed, retry).into()),
        }
        if !ready {
            return Err(CommandGuidance {
                message: format!(
                    "source {id} was not installed: a Tools document pins {coordinate} to a digest this install does not replace."
                ),
                next_call: json!({"argv":["source","preview","install",id]}),
            }
            .into());
        }
        let store = self
            .plugins
            .store_writer()
            .context("this runtime has no plugin home")?;
        let home = store.home().to_owned();
        let (bytes, digest) = (sealed.bytes.clone(), sealed.pack_digest.clone());
        let archive = nuclei::task::spawn_blocking(move || {
            let packs = PackStore::new(&home);
            packs.import(bytes.as_slice(), Some(&digest))?;
            packs.open(&digest)
        })
        .join()
        .await
        .map_err(|error| anyhow!("storing the sealed build did not finish: {error}"))??;
        let attempt = new_attempt("install");
        let distribution = Distribution::stored(
            archive,
            PackSource::Workspace {
                workspace: workspace.doc_id.clone(),
                build_receipt: receipt.doc_id.clone(),
                attempt: attempt.clone(),
            },
        );
        let installer = PackInstaller {
            core: self.core.clone(),
            node: self.node.clone(),
            actor: self.identity.clone(),
            store: Some(store),
            envelope: gents_loop::tool::ToolCallEnvelope::default(),
        };
        let operation = if self.plugins.installed_record(&coordinate).is_ok() {
            "update"
        } else {
            "install"
        };
        let (_, node) = self.source_node()?;
        let guards = PublicationGuards {
            pins: Some(pins.clone()),
            fence: Some(std::sync::Arc::new(SourceFence {
                node,
                workspace_doc_id: workspace.doc_id.clone(),
                receipt_doc_id: receipt.doc_id.clone(),
            })),
        };
        self.execution.enter_mutation();
        let installed = installer
            .plugins_pack_guarded(
                operation,
                &PackChangeInput {
                    expected_digest: Some(sealed.pack_digest.clone()),
                    ..PackChangeInput::of(&coordinate)
                },
                &distribution,
                true,
                guards,
            )
            .await;
        match installed {
            Ok(_) => {}
            Err(retained @ node_packs::InstallError::Retained(_)) => {
                return Err(anyhow::Error::new(retained).context(format!(
                    "{coordinate} is installed, but the node's record of it was not confirmed; repeat the install to reconcile it"
                )));
            }
            Err(node_packs::InstallError::NotInstalled(error)) => {
                if let Some(step) = SourceFenceRefusal::in_chain(&error) {
                    return Err(refusal(id, wanted, step, &observed, retry).into());
                }
                let unpublished = |message: String, next_call: Value| -> anyhow::Error {
                    CommandGuidance {
                        message: format!(
                            "source {id} was not installed: {message} Nothing was published and no pin moved."
                        ),
                        next_call,
                    }
                    .into()
                };
                return Err(match PinMigrationError::refusal_in(&error) {
                    Some(PinRefusal::BeforeChanged) => unpublished(
                        "a Tools document or the installed plugin changed after the preview.".to_owned(),
                        json!({"argv":["source","preview","install",id]}),
                    ),
                    Some(PinRefusal::WriteRefused) => unpublished(
                        format!(
                            "this agent may not write a Tools document whose pin to {coordinate} the install moves; a preview again does not change that. The Tools' owner moves or clears that pin."
                        ),
                        json!({"argv":["tools","get"]}),
                    ),
                    Some(PinRefusal::PinSurvives) => unpublished(
                        format!(
                            "a Tools document pins {coordinate} to a digest this install does not replace."
                        ),
                        json!({"argv":["source","preview","install",id]}),
                    ),
                    None => error
                        .into_anyhow()
                        .context(format!("source {id} was not installed")),
                });
            }
        }
        let installed_ref = format!("{coordinate}@{}", sealed.artifact_digest);
        let attested = self
            .source_reconcile_installs(workspace, &coordinate)
            .await
            .with_context(|| {
                format!("{coordinate} is installed, but its install receipt was not written; the next install of {id} writes it")
            })?
            .into_iter()
            .find(|receipt| receipt.document.attempt_id == attempt)
            .with_context(|| {
                format!("{coordinate} is installed, but the node's record does not name this install; preview {id} again")
            })?;
        ordered! {
            "installed": true,
            "plugin": coordinate,
            "digest": sealed.artifact_digest,
            "installed_ref": installed_ref,
            "receipt_id": attested.document.receipt_id,
            "build_receipt_id": receipt.document.receipt_id,
            "pins_moved": pins.moving(),
            "selection": json!({"plugin": coordinate, "digest": sealed.artifact_digest}),
            "next_call": json!({"argv":["pack","preview","wire",coordinate]}),
            "guidance": "Installed is not selected: pack wire selects it on your Tools.",
        }
        .pretty()
    }
}
