//! `source preview install` and `source install`: the staged admission of
//! `source_install::install_admission` (its reads are `source_admission`'s),
//! then one publication through the target's owner. A plugin is published by
//! the pack owner, which moves every staged pin in the same transaction or
//! publishes nothing, and a page by the page owner, each in a transaction
//! that reads the source fence again first. A view is published in a schema
//! transaction its actor owns, which holds its fence and its lens's again
//! before it changes anything (`source_admission::hold_in`). A lens is never
//! published alone (`source_install::published_alone`): the view or
//! migration that binds it publishes it.

use super::receipts::{new_attempt, Attestation};
use super::*;
use crate::builtin::self_config::source_admission::{
    coordinate_of, hold_in, read_fences, LensRead, Observed, SealedBuild, SourceFence,
    SourceFenceRefusal, SourceReads,
};
use crate::builtin::self_config::source_install::{
    install_grants, lenses_admission, published_alone, refusal_fix, Fix, Grant, Plan, PreviewRead,
    Step,
};
use gents_documents::source_workspace::{LensBinding, SourceSpec, StoredReceipt, StoredWorkspace};
use gents_pack::pack::node_packs::PublicationGuards;
use gents_pack::pack::store::PackStore;
use gents_pack::pack::{
    plan_archive_pins, PinMigrationError, PinPlan, PinRefusal, PinsToMove, Publication,
    PublicationFence as _,
};
use gents_pack::source::page::SealedPage;
use gents_pack::source::view::SealedView;
use gents_pack::source::SealedArchive;
use gents_protocol::operations::pack::PackSource;
use gents_store::config_client::schema_gate::{SchemaCall, SchemaChangeError};

/// What a preview binds beside the receipt and the sealed bytes: the pin
/// plan of a plugin, the revision of the page a page replaces (none when it
/// creates one), or the lens a view reads through.
#[derive(Default)]
pub(super) struct Bound {
    pins: Option<PinPlan>,
    page: Option<Option<String>>,
    lens: Option<LensRead>,
}

/// The revision of a stored page document, or none when there is no page.
fn page_revision(stored: &serde_json::Map<String, Value>) -> Option<String> {
    (!stored.is_empty()).then(|| {
        gents_pack::plugin::store::content_digest_hex(
            Value::Object(stored.clone()).to_string().as_bytes(),
        )
    })
}

/// A lens named to `source install`, which a lens is not published by.
fn lens_alone(id: &str) -> CommandGuidance {
    CommandGuidance {
        message: format!(
            "source {id} is a lens, which is not installed alone: a view publishes it by naming it in spec.lens, and a schema collection update applies a migration lens with options.migration {{\"lenses\":[{{\"source\":\"{id}\"}}]}}. Nothing was installed."
        ),
        next_call: json!({"argv":["source","list"],"options":{"kind":"view"}}),
    }
}

/// One admission: the step it reached and what it read.
pub(super) struct Admission {
    pub(super) step: Step,
    pub(super) observed: Observed,
    bound: Bound,
}

impl Admission {
    /// What a preview shows and an install presents back: the receipt, the
    /// exact sealed bytes and what the plan binds (Lean
    /// `SourceInstall.PreviewRead`).
    fn token(&self) -> Option<String> {
        let (receipt, sealed) = (
            self.observed.receipt.as_ref()?,
            self.observed.sealed.as_ref()?,
        );
        let plan = match sealed {
            SealedBuild::Plugin(_) => json!(self.bound.pins.as_ref()?.digest()),
            SealedBuild::View(_) => json!(self.bound.lens.as_ref().map(|lens| json!([
                lens.receipt.as_ref().map(|receipt| &receipt.doc_id),
                lens.observed.cid
            ]))),
            SealedBuild::Page(_) => json!(self.bound.page.as_ref()?),
            SealedBuild::Lens(_) => Value::Null,
        };
        let bound = json!([receipt.doc_id, sealed.archive_digest(), plan]);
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

/// A view's lens that its install cannot bind, and the call that fixes it.
fn lens_refusal(
    id: &str,
    spec: &Value,
    binding: &LensBinding,
    lens: Option<&LensRead>,
) -> CommandGuidance {
    let Some(lens) = lens.filter(|lens| lens.observed.admission == Step::Admit) else {
        return CommandGuidance {
            message: format!(
                "source {id} reads through lens {}, which cannot be bound: {}. Nothing was installed.",
                binding.source,
                lens.map_or_else(|| "it was not read".to_owned(), LensRead::refusal)
            ),
            next_call: json!({"argv":["source","build",binding.source]}),
        };
    };
    let next_call = if lens.observed.lens_use == gents_documents::source_workspace::LensUse::View {
        let mut updated = spec.clone();
        if let Some(lens_obj) = updated.get_mut("lens").and_then(Value::as_object_mut) {
            lens_obj.insert("cid".to_owned(), json!(lens.observed.cid));
            json!({"argv":["source","update",id],"set":{"spec":updated}})
        } else {
            json!({"argv":["source","get",id]})
        }
    } else {
        json!({"argv":["source","get",id]})
    };
    CommandGuidance {
        message: format!(
            "source {id} pins lens {} at {}, but its verified build is {} for use {}; a view binds the build its spec.lens.cid names, built for use view. After updating spec.lens.cid, run source build {id} before retrying source install. Nothing was installed.",
            binding.source,
            binding.cid,
            lens.observed.cid,
            lens.observed.lens_use.as_str()
        ),
        next_call,
    }
}

/// One admitted install: what it was admitted from, and how it answers a
/// refusal.
struct Installing<'a> {
    id: &'a str,
    wanted: SourceKind,
    admission: &'a Admission,
    workspace: &'a StoredWorkspace,
    receipt: &'a StoredReceipt,
    token: String,
    retry: Value,
    preview: bool,
}

impl Installing<'_> {
    fn refused(&self, step: Step) -> anyhow::Error {
        refusal(
            self.id,
            self.wanted,
            step,
            &self.admission.observed,
            self.retry.clone(),
        )
        .into()
    }

    /// The fence the publication reads again.
    fn fence(&self, node: identity::Did) -> SourceFence {
        SourceFence {
            node,
            workspace_doc_id: self.workspace.doc_id.clone(),
            receipt_doc_id: self.receipt.doc_id.clone(),
        }
    }

    fn spec(&self) -> Result<SourceSpec> {
        SourceSpec::decode(self.workspace.document.kind, &self.workspace.document.spec)
            .with_context(|| format!("source {}'s spec does not decode", self.id))
    }

    /// A publication that did not commit, as the model reads it.
    fn failed(&self, error: anyhow::Error) -> anyhow::Error {
        if let Some(refusal) = SourceFenceRefusal::in_chain(error.as_ref()) {
            return self.refused(refusal.step);
        }
        if let Some(missing) = SchemaChangeError::refused_in(error.as_ref()) {
            return CommandGuidance {
                message: format!(
                    "source {} was not installed: this agent does not hold the node permissions {} that the change needs; the node's administrator grants them.",
                    self.id,
                    json!(missing)
                ),
                next_call: Value::Null,
            }
            .into();
        }
        error.context(format!("source {} was not installed", self.id))
    }

    fn summary(&self) -> Vec<(&'static str, Value)> {
        let build = &self.receipt.document;
        vec![
            ("archive_digest", json!(build.archive_digest)),
            ("artifact_digest", json!(build.artifact_digest)),
            ("source_digest", json!(build.source_digest)),
            ("build_receipt_id", json!(build.receipt_id)),
        ]
    }

    fn apply_with(&self) -> Value {
        json!({"argv":["source","install",self.id],"options":{"digest":self.token}})
    }
}

/// A preview of a lens, page or view install.
fn preview_of(
    at: &Installing<'_>,
    ready: bool,
    fields: Vec<(&'static str, Value)>,
) -> Result<String> {
    let mut preview = serde_json::Map::from_iter([
        ("committed".to_owned(), json!(false)),
        ("ready".to_owned(), json!(ready)),
        (at.wanted.as_str().to_owned(), json!(at.id)),
        ("digest".to_owned(), json!(ready.then_some(&at.token))),
    ]);
    preview.extend(
        at.summary()
            .into_iter()
            .chain(fields)
            .map(|(key, value)| (key.to_owned(), value)),
    );
    preview.insert(
        "apply_with".to_owned(),
        if ready { at.apply_with() } else { Value::Null },
    );
    Ok(serde_json::to_string_pretty(&Value::Object(preview))?)
}

impl ConfigCommandTool {
    pub(super) fn source_holds(&self, grants: &[Grant]) -> bool {
        let held = self.core.held_grants();
        grants.iter().all(|grant| match grant {
            Grant::ToolsCategory => self.categories.contains("tools"),
            Grant::PackAuthority => held.pack_authority,
            Grant::PackInstall => held.pack_install,
            Grant::SchemaTool => self.schema_tool,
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

    /// Runs the admission of workspace `id` as a `wanted`, binds what its
    /// plan names at the preview stage, and compares what was presented.
    pub(super) async fn source_admission(
        &self,
        id: &str,
        wanted: SourceKind,
        grant_held: bool,
        presented: Presented<'_>,
    ) -> Result<Admission> {
        let access = self.core.access()?;
        let (_, node) = self.source_node()?;
        let home = self.source_home()?;
        let reads = SourceReads {
            access: &access,
            node: &node,
            home: &home,
        };
        let (step, observed) = reads.stage(id, wanted, grant_held).await?;
        let mut admission = Admission {
            step,
            observed,
            bound: Bound::default(),
        };
        if step != Step::ComparePreview {
            return Ok(admission);
        }
        match &admission.observed.sealed {
            Some(SealedBuild::Plugin(sealed)) => {
                admission.bound.pins = Some(
                    plan_archive_pins(
                        &access,
                        self.core.node_did(),
                        &sealed.archive,
                        PinsToMove::EveryPrevious,
                    )
                    .await?,
                );
            }
            Some(SealedBuild::Page(_)) => {
                admission.bound.page = Some(
                    self.page_stored(id)
                        .await?
                        .and_then(|stored| page_revision(&stored)),
                );
            }
            Some(SealedBuild::View(sealed)) => {
                if let Some(binding) = &sealed.definition.lens {
                    let lens_grants = self.source_holds(&install_grants(SourceKind::Lens));
                    admission.bound.lens = Some(reads.lens(&binding.source, lens_grants).await?);
                }
            }
            Some(SealedBuild::Lens(_)) | None => {}
        }
        let matches = match presented {
            Presented::Nothing => return Ok(admission),
            Presented::Token(token) => admission.token().as_deref() == Some(token),
            Presented::Build(doc_id) => admission
                .observed
                .receipt
                .as_ref()
                .is_some_and(|receipt| receipt.doc_id == doc_id),
        };
        admission.step = admission.observed.compared(
            grant_held,
            if matches {
                PreviewRead::Matches
            } else {
                PreviewRead::Differs
            },
        );
        Ok(admission)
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

    /// Admits and publishes workspace `id` through its kind's owner. With
    /// nothing presented it stops at the preview and reports what an install
    /// would publish.
    pub(super) async fn source_install_admitted(
        &self,
        id: &str,
        presented: Presented<'_>,
    ) -> Result<String> {
        let present = self.source_workspace_if_present(id).await?;
        let wanted = present
            .as_ref()
            .map_or(SourceKind::Plugin, |found| found.document.kind);
        if !published_alone(wanted) {
            return Err(lens_alone(id).into());
        }
        let grant_held = self.source_holds(&install_grants(wanted));
        if let (SourceKind::Plugin, true, Some(workspace)) = (wanted, grant_held, &present) {
            if !matches!(presented, Presented::Nothing) {
                self.source_reconcile_installs(workspace, &coordinate_of(id))
                    .await?;
            }
        }
        let admission = self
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
        let observed = &admission.observed;
        let (
            Step::ComparePreview | Step::Admit,
            Some(workspace),
            Some(receipt),
            Some(sealed),
            Some(token),
        ) = (
            admission.step,
            observed.workspace.as_ref(),
            observed.receipt.as_ref(),
            observed.sealed.as_ref(),
            admission.token(),
        )
        else {
            return Err(refusal(id, wanted, admission.step, observed, retry).into());
        };
        let plan = match sealed {
            SealedBuild::Plugin(_) => Some(Plan::Plugin),
            SealedBuild::Page(_) => Some(Plan::Page),
            SealedBuild::View(view) => Some(Plan::View(view.definition.lens.as_ref())),
            SealedBuild::Lens(_) => None,
        };
        let lenses: Vec<_> = admission
            .bound
            .lens
            .iter()
            .map(|lens| lens.observed.clone())
            .collect();
        if plan.is_some_and(|plan| !lenses_admission(Step::Admit, plan, &lenses)) {
            let binding = match sealed {
                SealedBuild::View(view) => view.definition.lens.as_ref(),
                SealedBuild::Plugin(_) | SealedBuild::Page(_) | SealedBuild::Lens(_) => None,
            }
            .context("only a plan that binds a lens refuses one")?;
            return Err(lens_refusal(
                id,
                &workspace.document.spec,
                binding,
                admission.bound.lens.as_ref(),
            )
            .into());
        }
        let at = Installing {
            id,
            wanted,
            admission: &admission,
            workspace,
            receipt,
            token,
            retry,
            preview: admission.step == Step::ComparePreview,
        };
        match sealed {
            SealedBuild::Plugin(sealed) => {
                let pins = admission
                    .bound
                    .pins
                    .as_ref()
                    .context("a plugin preview binds its pin plan")?;
                self.source_install_plugin(&at, sealed, pins).await
            }
            SealedBuild::Lens(_) => Err(lens_alone(id).into()),
            SealedBuild::Page(sealed) => self.source_install_page(&at, sealed).await,
            SealedBuild::View(sealed) => self.source_install_view(&at, sealed).await,
        }
    }

    /// The Node's receipt of an install that committed; `again` says how
    /// a receipt that was not written is written later.
    async fn source_install_receipt(
        &self,
        at: &Installing<'_>,
        installed_ref: &str,
        again: &str,
    ) -> Result<StoredReceipt> {
        let build = &at.receipt.document;
        self.source_attest(Attestation {
            workspace: at.workspace,
            phase: "install",
            outcome: "installed",
            source_digest: &build.source_digest,
            inputs: build.inputs.clone(),
            toolchain: build.toolchain.clone(),
            cases: Value::Null,
            checks: Value::Null,
            archive_digest: build.archive_digest.as_deref(),
            artifact_digest: build.artifact_digest.as_deref(),
            artifact_bytes: build.artifact_bytes,
            build_receipt_id: Some(&build.receipt_id),
            installed_ref: Some(installed_ref.to_owned()),
            attempt_id: None,
            sequence: build.sequence,
        })
        .await
        .with_context(|| {
            format!(
                "source {} is installed as {installed_ref}, but its install receipt was not written; {again}",
                at.id
            )
        })
    }

    async fn source_install_page(
        &self,
        at: &Installing<'_>,
        sealed: &SealedPage,
    ) -> Result<String> {
        let SourceSpec::Page(spec) = at.spec()? else {
            bail!("source {} is not a page", at.id);
        };
        let previewed = at
            .admission
            .bound
            .page
            .clone()
            .context("a page preview binds the page it replaces")?;
        let replaces = previewed.is_some();
        if at.preview {
            return preview_of(
                at,
                true,
                vec![
                    ("replaces", json!(replaces)),
                    ("module_bytes", json!(sealed.module.len())),
                    ("css_bytes", json!(sealed.css.as_ref().map(String::len))),
                ],
            );
        }
        let target = SelfConfigTarget::Page;
        let patch: SelfConfigPatch = vec![
            ("module".to_owned(), Some(json!(sealed.module))),
            ("css".to_owned(), sealed.css.as_ref().map(|css| json!(css))),
            (
                "display_name".to_owned(),
                spec.display_name
                    .as_ref()
                    .or(at.workspace.document.display_name.as_ref())
                    .map(|name| json!(name)),
            ),
            (
                "description".to_owned(),
                at.workspace.document.description.as_ref().map(|d| json!(d)),
            ),
            (
                "tags".to_owned(),
                (!at.workspace.document.tags.is_empty())
                    .then(|| json!(&at.workspace.document.tags)),
            ),
            (
                "data".to_owned(),
                (!spec.data.is_empty()).then(|| json!(spec.data)),
            ),
        ];
        let mut request = ApplyRequest::new(target, patch);
        request.allow_create = true;
        let unique = at.id.to_owned();
        request.resolve_unique = Box::new(move |_| Ok(unique.clone()));
        let owner = self.node_did.clone();
        request.on_create = Box::new(move |id, doc| {
            doc.insert(target.unique_field().into(), json!(id));
            doc.insert("node_did".into(), json!(owner));
            Ok(())
        });
        let (_, node) = self.source_node()?;
        let fence = std::sync::Arc::new(at.fence(node));
        request.validate = Box::new(move |txn, _, stored, _| {
            let (fence, previewed) = (fence.clone(), previewed.clone());
            let revision = page_revision(stored);
            Box::pin(async move {
                if revision != previewed {
                    return Err(anyhow::Error::new(
                        fence.refusal(Step::RefusePreviewMismatch),
                    ));
                }
                fence.holds(txn).await.map_err(anyhow::Error::new)
            })
        });
        self.patch(&self.core, "edit", request)
            .await
            .map_err(|error| at.failed(error))?;
        let artifact = at
            .receipt
            .document
            .artifact_digest
            .as_deref()
            .unwrap_or_default();
        let installed_ref = format!("page/{}@{artifact}", at.id);
        let attested = self
            .source_install_receipt(
                at,
                &installed_ref,
                "previewing and installing the same build again writes it",
            )
            .await?;
        let next_call = if super::super::ux_preview::renders(self.ux_preview_assets.as_deref()) {
            json!({"argv":["ux","preview",format!("page/{}", at.id)]})
        } else {
            json!({"argv":["page","lint",at.id]})
        };
        ordered! {
            "committed": true,
            "installed": true,
            "page": at.id,
            "replaced": replaces,
            "installed_ref": installed_ref,
            "receipt_id": attested.document.receipt_id,
            "build_receipt_id": at.receipt.document.receipt_id,
            "next_call": next_call,
        }
        .pretty()
    }

    async fn source_install_view(
        &self,
        at: &Installing<'_>,
        sealed: &SealedView,
    ) -> Result<String> {
        enum ViewTxnError {
            Fence(anyhow::Error),
            Change(SchemaChangeError),
        }
        impl From<SchemaChangeError> for ViewTxnError {
            fn from(error: SchemaChangeError) -> Self {
                Self::Change(error)
            }
        }
        let view_refusal = |error: gents_store::config_client::SchemaViewError| -> anyhow::Error {
            use gents_store::config_client::{SchemaViewError, ViewStorage};
            let next_call = match &error {
                SchemaViewError::ConfigClient(_) => return at.failed(error.into()),
                SchemaViewError::Refused(refused) if refused.storage == ViewStorage::Downsample => {
                    json!({"tool": gents_protocol::tool_names::DB_TOOL_NAME, "args": {"argv": ["help", "schema", "collections", "downsample"]}})
                }
                SchemaViewError::Refused(_) => {
                    json!({"tool": gents_protocol::tool_names::DB_TOOL_NAME, "args": {"argv": ["help", "schema", "views", "virtual"]}})
                }
                _ => Value::Null,
            };
            CommandGuidance {
                message: format!("source {} was not installed: {error}", at.id),
                next_call,
            }
            .into()
        };
        let definition = &sealed.definition;
        let lens = at.admission.bound.lens.as_ref();
        let call = if definition.lens.is_some() {
            SchemaCall::ViewWithLens
        } else {
            SchemaCall::View
        };
        let access = self.core.access()?;
        if at.preview {
            let gate = access
                .schema_change_admitted(call)
                .await
                .map_err(|error| at.failed(error.into()))?;
            if let Err(error) = access
                .check_schema_view(&definition.query, &definition.sdl)
                .await
            {
                return Err(view_refusal(error));
            }
            return preview_of(
                at,
                gate,
                vec![
                    ("query", json!(definition.query)),
                    ("sdl", json!(definition.sdl)),
                    ("lens", json!(definition.lens)),
                    (
                        "guidance",
                        json!((!gate).then_some(
                            "Creating this view needs node permissions this agent does not hold (get-collection, add-view, and add-lens for a lens-backed view); the node's administrator grants them."
                        )),
                    ),
                ],
            );
        }
        let modules = lens.and_then(LensRead::modules);
        let (_, node) = self.source_node()?;
        let lens_fence = lens.and_then(|lens| lens.fence(&node));
        let fences: Vec<SourceFence> = std::iter::once(at.fence(node.clone()))
            .chain(lens_fence.clone())
            .collect();
        let lens_failed = |error: anyhow::Error| -> anyhow::Error {
            let lens_changed =
                SourceFenceRefusal::in_chain(error.as_ref()).is_some_and(|refusal| {
                    lens_fence
                        .as_ref()
                        .is_some_and(|fence| fence.workspace_doc_id == refusal.workspace_doc_id)
                });
            match (&definition.lens, lens_changed) {
                (Some(binding), true) => CommandGuidance {
                    message: format!(
                        "source {} was not installed: lens {} changed after this install was previewed.",
                        at.id, binding.source
                    ),
                    next_call: json!({"argv":["source","build",binding.source]}),
                }
                .into(),
                _ => at.failed(error),
            }
        };
        self.execution.enter_mutation();
        let held = read_fences(&access, &fences).await.map_err(lens_failed)?;
        let (query, sdl) = (definition.query.clone(), definition.sdl.clone());
        let created = access
            .transact_schema(move |schema| {
                Box::pin(async move {
                    hold_in(schema, &held).await.map_err(ViewTxnError::Fence)?;
                    Ok::<_, ViewTxnError>(
                        schema
                            .add_lens_backed_view(&query, &sdl, modules.as_deref())
                            .await?,
                    )
                })
            })
            .await
            .map_err(|error| match error {
                ViewTxnError::Fence(error) => lens_failed(error),
                ViewTxnError::Change(SchemaChangeError::View(error)) => view_refusal(error),
                ViewTxnError::Change(error) => at.failed(error.into()),
            })?;
        let collections: Vec<Value> = created
            .versions
            .iter()
            .filter_map(|version| version.get("Name").cloned())
            .collect();
        let artifact = at
            .receipt
            .document
            .artifact_digest
            .as_deref()
            .unwrap_or_default();
        let installed_ref = format!("view/{}@{artifact}", at.id);
        let attested = self
            .source_install_receipt(
                at,
                &installed_ref,
                "the view is published, and the node keeps no record of which install published it, so the receipt cannot be written later",
            )
            .await?;
        let view_fields: Vec<String> = created
            .versions
            .first()
            .and_then(|version| version.get("Fields"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|field| field.get("Name").and_then(Value::as_str))
            .filter(|name| !name.starts_with('_'))
            .map(str::to_owned)
            .collect();
        let view_query = collections
            .first()
            .and_then(Value::as_str)
            .map(|collection| {
                if view_fields.is_empty() {
                    json!({
                        "tool": gents_protocol::tool_names::DB_TOOL_NAME,
                        "args": {
                            "argv": ["query", "fields"],
                            "options": {"collection": collection},
                        },
                    })
                } else {
                    json!({
                        "tool": gents_protocol::tool_names::DB_TOOL_NAME,
                        "args": {
                            "argv": ["query", "find"],
                            "options": {"collection": collection, "fields": view_fields},
                        },
                    })
                }
            });
        ordered! {
            "committed": true,
            "installed": true,
            "view": at.id,
            "collections": collections,
            "lens_id": created.lens_id,
            "installed_ref": installed_ref,
            "receipt_id": attested.document.receipt_id,
            "build_receipt_id": at.receipt.document.receipt_id,
            "next_call": view_query,
            "guidance": "Query the view by its collection name with db [\"query\",\"find\"] and options.collection and options.fields.",
        }
        .pretty()
    }

    async fn source_install_plugin(
        &self,
        at: &Installing<'_>,
        sealed: &SealedArchive,
        pins: &PinPlan,
    ) -> Result<String> {
        let (id, workspace, receipt, token) = (at.id, at.workspace, at.receipt, &at.token);
        let coordinate = coordinate_of(id);
        let pins_left: Vec<Value> = pins
            .found()
            .iter()
            .filter(|found| !found.observation.staged())
            .map(|found| json!({"tools": found.tools, "plugin": found.plugin, "pin": found.pin}))
            .collect();
        let ready = pins.publication() == Publication::Published;
        if at.preview {
            let mut preview = serde_json::Map::from_iter([
                ("committed".to_owned(), json!(false)),
                ("ready".to_owned(), json!(ready)),
                ("plugin".to_owned(), json!(coordinate)),
                ("digest".to_owned(), json!(ready.then_some(&token))),
                ("archive_digest".to_owned(), json!(sealed.archive_digest)),
                ("artifact_digest".to_owned(), json!(sealed.artifact_digest)),
                (
                    "source_digest".to_owned(),
                    json!(receipt.document.source_digest),
                ),
                (
                    "build_receipt_id".to_owned(),
                    json!(receipt.document.receipt_id),
                ),
                ("pins_left".to_owned(), json!(pins_left)),
            ]);
            if !pins.moving().is_empty() {
                preview.insert("selections_to_move".to_owned(), json!(pins.moving()));
            }
            if !ready {
                preview.insert(
                    "guidance".to_owned(),
                    json!("Each of pins_left pins this plugin to a digest the install does not replace; publishing beside it would change what it selects. Move or clear that pin with tools update, then preview again."),
                );
            }
            preview.insert(
                "apply_with".to_owned(),
                if ready {
                    json!({"argv":["source","install",id],"options":{"digest":token}})
                } else {
                    Value::Null
                },
            );
            if !ready {
                preview.insert("next_call".to_owned(), json!({"argv":["tools","get"]}));
            }
            return Ok(serde_json::to_string_pretty(&Value::Object(preview))?);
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
            fence: Some(std::sync::Arc::new(at.fence(node))),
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
                if let Some(refusal) = SourceFenceRefusal::in_chain(&error) {
                    return Err(at.refused(refusal.step));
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
        let pins_moved = !pins.moving().is_empty();
        ordered! {
            "committed": true,
            "installed": true,
            "plugin": coordinate,
            "digest": sealed.artifact_digest,
            "installed_ref": installed_ref,
            "receipt_id": attested.document.receipt_id,
            "build_receipt_id": receipt.document.receipt_id,
            "selections_moved": pins_moved.then_some(pins.moving()),
            "selection": json!({"plugin": coordinate, "digest": sealed.artifact_digest}),
            "next_call": (!pins_moved).then(|| json!({"argv":["pack","preview","wire",coordinate]})),
            "guidance": if pins_moved {
                "Existing Tools pins were migrated to the new build (selections_moved); pack wire is only needed to select it on additional Tools."
            } else {
                "Installed is not selected: pack wire selects it on your Tools."
            },
        }
        .pretty()
    }
}
