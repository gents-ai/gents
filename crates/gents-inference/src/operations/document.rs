use anyhow::Context;
use gents_documents::patch::{
    apply_patch, diff_docs, ensure_admissible, FieldDelta, SelfConfigTarget,
};
use gents_documents::{
    apply_desired_state_plan_with_node_binding, list_inference_backends_in_txn,
    load_inference_backend_in_txn, read_desired_state_record_in_txn,
    read_desired_state_record_scoped_in_txn, validate_desired_state_plan, BackendAuth,
    ConfigurationNodeBinding, DesiredStateApplyDocument, DesiredStateApplyPlan, InferenceBackend,
    InferenceProfile,
};
use gents_protocol::operations::inference::{
    DocumentWrite, InferenceDocument, InferenceOperationError, RemoveReceipt, WriteMode,
};
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use serde_json::{json, Map, Value};

use super::decision::{
    acting, backend_create_decision, backend_update_decision, profile_choice_decision,
};
use super::OperationFailure;
use crate::backends::provider::BackendProviderOauthExt;
use crate::resolved::ProviderProfilePolicy;

pub type WriteReceipt = gents_protocol::operations::inference::WriteReceipt<FieldDelta>;

fn target(document: InferenceDocument) -> SelfConfigTarget {
    match document {
        InferenceDocument::Backend => SelfConfigTarget::InferenceBackend,
        InferenceDocument::Profile => SelfConfigTarget::InferenceProfile,
    }
}

fn invalid(error: impl Into<anyhow::Error>) -> OperationFailure {
    InferenceOperationError::Invalid(
        error
            .into()
            .reallocate_into_boxed_dyn_error_without_backtrace(),
    )
    .into()
}

fn single_plan(
    document: InferenceDocument,
    candidate: &Map<String, Value>,
) -> anyhow::Result<DesiredStateApplyPlan> {
    let value = Value::Object(candidate.clone());
    DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
        collection: target(document).collection(),
        add: value.clone(),
        update: value,
    }])
}

/// The edit a complete document stands for, and the node it names. A client
/// that holds the whole typed document has no omitted fields: every writable
/// field is set to the document's value and one it leaves empty is cleared.
/// A partial document a person wrote is `DocumentWrite::from_document`.
pub fn whole_document_write<T>(
    document: InferenceDocument,
    value: &T,
    mode: WriteMode,
) -> Result<(String, DocumentWrite), InferenceOperationError>
where
    T: serde::Serialize,
{
    let value = serde_json::to_value(value)
        .map_err(|error| InferenceOperationError::Invalid(error.into()))?;
    let (node_did, mut write) = DocumentWrite::from_document(document, &value, mode)?;
    for field in target(document).writable_fields() {
        if !write.patch.iter().any(|(name, _)| name == field) {
            write.patch.push((field.to_owned(), None));
        }
    }
    Ok((node_did, write))
}

/// The stored document and the candidate a write's patch produces, before
/// any rule has admitted it.
#[derive(Debug, Clone)]
pub struct MergedWrite {
    document: InferenceDocument,
    node_did: String,
    id: String,
    stored: Option<Map<String, Value>>,
    candidate: Map<String, Value>,
}

/// A write every rule admitted, ready to commit in the transaction that
/// planned it.
#[derive(Debug, Clone)]
pub struct PlannedWrite {
    merged: MergedWrite,
    warnings: Vec<String>,
}

impl MergedWrite {
    pub fn stored(&self) -> Option<&Map<String, Value>> {
        self.stored.as_ref()
    }

    pub fn candidate(&self) -> &Map<String, Value> {
        &self.candidate
    }

    pub fn created(&self) -> bool {
        self.stored.is_none()
    }

    /// Lean `InferenceOperations.backendUpdateDecision`,
    /// `backendCreateDecision`, `backendNameAdmitted` and
    /// `profileWriteDecision` for the actor that signs `txn`, then the
    /// document's own validation.
    pub async fn admit_in_txn(
        self,
        txn: &ConfigApplyTxn<'_>,
    ) -> Result<PlannedWrite, OperationFailure> {
        self.admit_beside_in_txn(txn, &[], &[]).await
    }

    /// [`Self::admit_in_txn`] for a write that commits in one plan with
    /// `pending`, backends the same plan already admitted, and
    /// `planned_backend_ids`, all `(node_did, backend_id)` pairs the plan
    /// writes.
    async fn admit_beside_in_txn(
        self,
        txn: &ConfigApplyTxn<'_>,
        pending: &[InferenceBackend],
        planned_backend_ids: &[(String, String)],
    ) -> Result<PlannedWrite, OperationFailure> {
        let actor = acting(txn, &self.node_did).await?;
        let decode_auth = |doc: &Map<String, Value>| {
            serde_json::from_value::<BackendAuth>(doc.get("auth").cloned().unwrap_or(Value::Null))
                .context("backend auth is not valid")
        };
        let mut warnings = Vec::new();
        match self.document {
            InferenceDocument::Backend => {
                let candidate: InferenceBackend =
                    serde_json::from_value(Value::Object(self.candidate.clone()))
                        .context("InferenceBackend document is not valid")
                        .map_err(invalid)?;
                match &self.stored {
                    Some(stored) => backend_update_decision(
                        actor,
                        &decode_auth(stored).map_err(invalid)?,
                        &candidate.auth,
                    ),
                    None => backend_create_decision(actor, &candidate),
                }
                .admit()?;
                candidate.validate().map_err(invalid)?;
                let stored_name = self
                    .stored
                    .as_ref()
                    .and_then(|stored| stored.get("name"))
                    .and_then(Value::as_str);
                ensure_unique_backend_name_in_txn(
                    txn,
                    &candidate,
                    stored_name,
                    pending,
                    planned_backend_ids,
                )
                .await?;
            }
            InferenceDocument::Profile => {
                let candidate: InferenceProfile = gents_documents::decode_desired_state_document(
                    &Value::Object(self.candidate.clone()),
                )
                .context("InferenceProfile document is not valid")
                .map_err(invalid)?;
                candidate.validate().map_err(invalid)?;
                let current_id = self
                    .stored
                    .as_ref()
                    .and_then(|stored| stored.get("backend_id"))
                    .and_then(Value::as_str);
                if current_id != Some(candidate.backend_id.as_str()) {
                    admit_backend_choice_beside_in_txn(
                        txn,
                        &self.node_did,
                        current_id,
                        &candidate.backend_id,
                        pending,
                    )
                    .await?;
                }
                if let Some(warning) =
                    profile_write_warning_in_txn(txn, &self.node_did, &candidate, pending).await?
                {
                    warnings.push(warning);
                }
            }
        }
        Ok(PlannedWrite {
            merged: self,
            warnings,
        })
    }
}

impl PlannedWrite {
    pub fn stored(&self) -> Option<&Map<String, Value>> {
        self.merged.stored.as_ref()
    }

    pub fn candidate(&self) -> &Map<String, Value> {
        &self.merged.candidate
    }

    pub fn created(&self) -> bool {
        self.merged.created()
    }

    /// The fields the write changes. A changed `auth` shows its kind and
    /// references, never a secret.
    pub fn changed(&self) -> Vec<FieldDelta> {
        let empty = Map::new();
        let mut deltas = diff_docs(
            target(self.merged.document),
            self.merged.stored.as_ref().unwrap_or(&empty),
            &self.merged.candidate,
        );
        for delta in &mut deltas {
            if delta.field == "auth" {
                for value in [&mut delta.from, &mut delta.to] {
                    if let Value::Object(auth) = value {
                        auth.retain(|key, _| {
                            matches!(
                                key.as_str(),
                                "kind" | "variable" | "account_ref" | "allow_overage" | "id"
                            )
                        });
                    }
                }
            }
        }
        deltas
    }

    fn receipt(&self, committed: bool, doc_id: Option<String>) -> WriteReceipt {
        WriteReceipt {
            committed,
            collection: self.merged.document.collection_name(),
            target_id: self.merged.id.clone(),
            created: self.created(),
            changed: self.changed(),
            doc_id,
            warnings: self.warnings.clone(),
        }
    }

    /// What the commit would write, checked against the node's references.
    pub async fn validate_in_txn(
        &self,
        txn: &ConfigApplyTxn<'_>,
    ) -> Result<WriteReceipt, OperationFailure> {
        validate_desired_state_plan(
            txn,
            &single_plan(self.merged.document, &self.merged.candidate)?,
            &ProviderProfilePolicy,
        )
        .await?;
        Ok(self.receipt(false, None))
    }

    pub async fn commit_in_txn(
        &self,
        txn: &ConfigApplyTxn<'_>,
        binding: Option<&ConfigurationNodeBinding>,
    ) -> Result<WriteReceipt, OperationFailure> {
        apply_desired_state_plan_with_node_binding(
            txn,
            &single_plan(self.merged.document, &self.merged.candidate)?,
            binding,
            &ProviderProfilePolicy,
        )
        .await?;
        let tenant_id = self
            .merged
            .candidate
            .get("tenant_id")
            .and_then(Value::as_str)
            .unwrap_or(gents_store::identity::DEFAULT_TENANT_ID);
        let doc_id = read_desired_state_record_scoped_in_txn(
            txn,
            target(self.merged.document).collection(),
            &self.merged.node_did,
            tenant_id,
            &self.merged.id,
        )
        .await?
        .context("the written document is missing")?
        .0;
        Ok(self.receipt(true, Some(doc_id)))
    }
}

/// Lean `InferenceOperations.profileChoiceDecision` for the actor that signs
/// `txn`: whether a selection that uses backend `current_backend_id` may move
/// to `next_backend_id`. A profile write, an Agent or Compaction that selects
/// another profile, and a pack slot binding all ask here.
pub async fn admit_backend_choice_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    current_backend_id: Option<&str>,
    next_backend_id: &str,
) -> Result<(), OperationFailure> {
    admit_backend_choice_beside_in_txn(txn, node_did, current_backend_id, next_backend_id, &[])
        .await
}

async fn admit_backend_choice_beside_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    current_backend_id: Option<&str>,
    next_backend_id: &str,
    pending: &[InferenceBackend],
) -> Result<(), OperationFailure> {
    let current = match current_backend_id {
        Some(id) => load_inference_backend_in_txn(txn, node_did, id).await?,
        None => None,
    };
    let planned = pending
        .iter()
        .find(|backend| backend.node_did == node_did && backend.backend_id == next_backend_id)
        .cloned();
    let next = match planned {
        Some(backend) => Some(backend),
        None => load_inference_backend_in_txn(txn, node_did, next_backend_id).await?,
    }
    .ok_or_else(|| InferenceOperationError::Missing {
        document: InferenceDocument::Backend,
        id: next_backend_id.to_owned(),
    })?;
    let default_account = match (&next.auth, next.provider_kind.oauth_provider()) {
        (BackendAuth::NodeOAuth { .. }, Some(provider)) => {
            crate::auth::credential::provider_default_account_ref(txn, node_did, provider).await?
        }
        _ => None,
    };
    profile_choice_decision(
        acting(txn, node_did).await?,
        current.as_ref(),
        &next,
        default_account.as_deref(),
    )
    .admit(&next.backend_id, &next.provider_kind.to_string())?;
    Ok(())
}

/// Reads the stored document and applies the write's patch to it. A field
/// the patch does not name keeps its stored value.
pub async fn merge_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    write: &DocumentWrite,
) -> Result<MergedWrite, OperationFailure> {
    let target = target(write.document);
    if write.id.trim().is_empty() {
        return Err(InferenceOperationError::IdRequired(write.document).into());
    }
    ensure_admissible(target, &write.patch).map_err(invalid)?;
    let stored = read_desired_state_record_in_txn(txn, target.collection(), node_did, &write.id)
        .await?
        .map(|(_, value)| match value {
            Value::Object(doc) => Ok(doc),
            _ => Err(anyhow::anyhow!("config object required")),
        })
        .transpose()?;
    match (&stored, write.mode) {
        (Some(_), WriteMode::Create) => {
            return Err(InferenceOperationError::Exists {
                document: write.document,
                id: write.id.clone(),
            }
            .into())
        }
        (None, WriteMode::Update) => {
            return Err(InferenceOperationError::Missing {
                document: write.document,
                id: write.id.clone(),
            }
            .into())
        }
        _ => {}
    }
    let empty = Map::new();
    let mut candidate = apply_patch(target, stored.as_ref().unwrap_or(&empty), &write.patch);
    if stored.is_none() {
        candidate.insert(target.unique_field().into(), json!(write.id));
        candidate.insert("node_did".into(), json!(node_did));
    }
    Ok(MergedWrite {
        document: write.document,
        node_did: node_did.to_owned(),
        id: write.id.clone(),
        stored,
        candidate,
    })
}

pub async fn plan_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    write: &DocumentWrite,
) -> Result<PlannedWrite, OperationFailure> {
    merge_in_txn(txn, node_did, write)
        .await?
        .admit_in_txn(txn)
        .await
}

/// The write inside a caller's transaction, for a save that writes several
/// documents atomically.
pub async fn write_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    write: &DocumentWrite,
) -> Result<WriteReceipt, OperationFailure> {
    write_in_txn_for_tenant(txn, node_did, write, None).await
}

pub async fn write_in_txn_for_tenant(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    write: &DocumentWrite,
    tenant_id: Option<&str>,
) -> Result<WriteReceipt, OperationFailure> {
    let mut merged = merge_in_txn(txn, node_did, write).await?;
    if write.document == InferenceDocument::Profile {
        if let Some(tenant_id) = tenant_id.filter(|id| !id.is_empty()) {
            merged
                .candidate
                .insert("tenant_id".to_owned(), Value::String(tenant_id.to_owned()));
        }
    }
    merged
        .admit_in_txn(txn)
        .await?
        .commit_in_txn(txn, None)
        .await
}

/// Edits or creates one backend or profile as whoever `access` signs for.
pub async fn write(
    access: &ConfigAccess,
    node_did: &str,
    write: &DocumentWrite,
) -> Result<WriteReceipt, InferenceOperationError> {
    access
        .transact_write("inference.document.write", |txn| {
            Box::pin(write_in_txn(txn, node_did, write))
        })
        .await
        .map_err(Into::into)
}

/// Removes one backend or profile. The shared apply refuses a document
/// another one still selects; an absent one is reported as not removed.
pub async fn remove_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    document: InferenceDocument,
    id: &str,
) -> Result<RemoveReceipt, OperationFailure> {
    if id.trim().is_empty() {
        return Err(InferenceOperationError::IdRequired(document).into());
    }
    let collection = target(document).collection();
    let existed = read_desired_state_record_in_txn(txn, collection, node_did, id)
        .await?
        .is_some();
    let plan = DesiredStateApplyPlan::new(Vec::new())?.with_removals(vec![(
        collection,
        node_did.to_owned(),
        id.to_owned(),
    )])?;
    apply_desired_state_plan_with_node_binding(txn, &plan, None, &ProviderProfilePolicy).await?;
    Ok(RemoveReceipt {
        committed: true,
        collection: document.collection_name(),
        target_id: id.to_owned(),
        removed: existed,
    })
}

pub async fn remove(
    access: &ConfigAccess,
    node_did: &str,
    document: InferenceDocument,
    id: &str,
) -> Result<RemoveReceipt, InferenceOperationError> {
    access
        .transact_write("inference.document.remove", |txn| {
            Box::pin(remove_in_txn(txn, node_did, document, id))
        })
        .await
        .map_err(Into::into)
}

/// A plan's failure to pass the inference rules, naming the document kind
/// whose admission refused it.
#[derive(Debug, thiserror::Error)]
pub enum PlanAdmissionFailure {
    #[error(transparent)]
    Backend(OperationFailure),
    #[error(transparent)]
    Profile(OperationFailure),
}

impl PlanAdmissionFailure {
    pub fn document(&self) -> InferenceDocument {
        match self {
            Self::Backend(_) => InferenceDocument::Backend,
            Self::Profile(_) => InferenceDocument::Profile,
        }
    }

    pub fn into_failure(self) -> OperationFailure {
        match self {
            Self::Backend(failure) | Self::Profile(failure) => failure,
        }
    }
}

impl gents_store::config_client::TransactionFailure for PlanAdmissionFailure {
    fn config_client_error(&self) -> Option<&gents_store::config_client::ConfigClientError> {
        match self {
            Self::Backend(failure) | Self::Profile(failure) => failure.config_client_error(),
        }
    }
}

async fn profile_write_warning_in_txn(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
    profile: &InferenceProfile,
    pending: &[InferenceBackend],
) -> Result<Option<String>, OperationFailure> {
    let backend = match pending
        .iter()
        .find(|backend| backend.node_did == node_did && backend.backend_id == profile.backend_id)
        .cloned()
    {
        Some(backend) => Some(backend),
        None => load_inference_backend_in_txn(txn, node_did, &profile.backend_id).await?,
    };
    let Some(backend) = backend else {
        return Ok(None);
    };
    let observation = crate::backends::registry::lookup_backend_observation_in_txn(
        txn,
        node_did,
        &profile.backend_id,
    )
    .await?;
    Ok(crate::resolved::profile_reasoning_effort_warning(
        &backend,
        profile,
        observation.as_ref(),
    ))
}

async fn admit_planned_document(
    txn: &ConfigApplyTxn<'_>,
    document: InferenceDocument,
    value: &Value,
    pending: &[InferenceBackend],
    planned_backend_ids: &[(String, String)],
) -> Result<(Map<String, Value>, Vec<String>), OperationFailure> {
    let (node_did, write) = whole_document_write(document, value, WriteMode::Put)?;
    let planned = merge_in_txn(txn, &node_did, &write)
        .await?
        .admit_beside_in_txn(txn, pending, planned_backend_ids)
        .await?;
    Ok((planned.merged.candidate, planned.warnings))
}

/// Every backend and profile a bulk plan writes passes this handler's rules
/// for the actor that signs `txn`, and is replaced in the plan by the
/// candidate the handler admitted. The plan still applies and validates as
/// one; a profile may select a backend the same plan writes. Returns any
/// non-fatal warnings produced for admitted profiles.
pub async fn admit_plan_in_txn(
    txn: &ConfigApplyTxn<'_>,
    plan: &mut DesiredStateApplyPlan,
) -> Result<Vec<String>, PlanAdmissionFailure> {
    let mut planned_backend_ids: Vec<(String, String)> = plan
        .documents()
        .iter()
        .filter(|entry| entry.collection == target(InferenceDocument::Backend).collection())
        .filter_map(|entry| {
            let node_did = entry.add.get("node_did")?.as_str()?;
            let backend_id = entry.add.get("backend_id")?.as_str()?;
            Some((node_did.to_owned(), backend_id.to_owned()))
        })
        .collect();
    planned_backend_ids.extend(
        plan.removals()
            .iter()
            .filter(|(collection, _, _)| {
                *collection == target(InferenceDocument::Backend).collection()
            })
            .map(|(_, node_did, id)| (node_did.clone(), id.clone())),
    );
    let mut pending = Vec::new();
    let mut warnings = Vec::new();
    for kind in [InferenceDocument::Backend, InferenceDocument::Profile] {
        let wrap = |failure: OperationFailure| match kind {
            InferenceDocument::Backend => PlanAdmissionFailure::Backend(failure),
            InferenceDocument::Profile => PlanAdmissionFailure::Profile(failure),
        };
        for index in 0..plan.documents().len() {
            let entry = &plan.documents()[index];
            if entry.collection != target(kind).collection() {
                continue;
            }
            let value = entry.add.clone();
            let (admitted, doc_warnings) =
                admit_planned_document(txn, kind, &value, &pending, &planned_backend_ids)
                    .await
                    .map_err(wrap)?;
            warnings.extend(doc_warnings);
            if kind == InferenceDocument::Backend {
                pending.push(
                    serde_json::from_value(Value::Object(admitted.clone()))
                        .context("InferenceBackend document is not valid")
                        .map_err(invalid)
                        .map_err(wrap)?,
                );
            }
            plan.replace_admitted(index, Value::Object(admitted))
                .map_err(|error| wrap(error.into()))?;
        }
    }
    Ok(warnings)
}

async fn ensure_unique_backend_name_in_txn(
    txn: &ConfigApplyTxn<'_>,
    candidate: &InferenceBackend,
    stored_name: Option<&str>,
    pending: &[InferenceBackend],
    planned_backend_ids: &[(String, String)],
) -> Result<(), OperationFailure> {
    let candidate_name = candidate.name.trim();
    if candidate_name.is_empty() {
        return Ok(());
    }
    if let Some(existing) = pending.iter().find(|other| {
        other.node_did == candidate.node_did
            && other.backend_id != candidate.backend_id
            && other.name.trim().eq_ignore_ascii_case(candidate_name)
    }) {
        return Err(InferenceOperationError::DuplicateBackendName {
            name: candidate_name.to_owned(),
            existing_backend_id: existing.backend_id.clone(),
        }
        .into());
    }
    if stored_name.is_some_and(|name| name.trim().eq_ignore_ascii_case(candidate_name)) {
        return Ok(());
    }
    let stored = list_inference_backends_in_txn(txn, &candidate.node_did).await?;
    if let Some(existing) = stored.into_iter().find(|other| {
        other.backend_id != candidate.backend_id
            && !planned_backend_ids.iter().any(|(node_did, backend_id)| {
                node_did == &other.node_did && backend_id == &other.backend_id
            })
            && !pending.iter().any(|planned| {
                planned.node_did == other.node_did && planned.backend_id == other.backend_id
            })
            && other.name.trim().eq_ignore_ascii_case(candidate_name)
    }) {
        return Err(InferenceOperationError::DuplicateBackendName {
            name: candidate_name.to_owned(),
            existing_backend_id: existing.backend_id,
        }
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_documents::test_support::SignedHome;
    use gents_protocol::operations::inference::InferenceRefusal;
    use gents_store::node_extension::Extensions;

    fn backend_doc(node_did: &str, id: &str, name: &str, endpoint: &str) -> Value {
        json!({
            "node_did": node_did,
            "backend_id": id,
            "name": name,
            "provider_kind": "OpenAiCompatible",
            "endpoint": endpoint,
            "auth": {"kind": "unauthenticated"},
        })
    }

    #[nuclei::test]
    async fn duplicate_backend_name_is_refused_while_same_id_update_succeeds() {
        let home = SignedHome::start("dup-backend-name", Extensions::none()).await;
        let node_did = home.store.node_identity.did().to_owned();
        let (_, first_write) = DocumentWrite::from_document(
            InferenceDocument::Backend,
            &backend_doc(&node_did, "alpha", "OpenCode Go", "https://opencode.ai/v1"),
            WriteMode::Create,
        )
        .unwrap();
        write(&home.user_access, &node_did, &first_write)
            .await
            .unwrap();

        let (_, dup_write) = DocumentWrite::from_document(
            InferenceDocument::Backend,
            &backend_doc(
                &node_did,
                "beta",
                "  opencode go  ",
                "https://other.example/v1",
            ),
            WriteMode::Create,
        )
        .unwrap();
        let error = write(&home.user_access, &node_did, &dup_write)
            .await
            .expect_err("duplicate backend name must be refused");
        assert_eq!(
            error.refusal(),
            Some(InferenceRefusal::DuplicateBackendName)
        );
        assert!(
            matches!(
                error,
                InferenceOperationError::DuplicateBackendName {
                    ref name,
                    ref existing_backend_id,
                } if name == "opencode go" && existing_backend_id == "alpha"
            ),
            "unexpected error: {error}"
        );

        let (_, self_update) = DocumentWrite::from_document(
            InferenceDocument::Backend,
            &backend_doc(
                &node_did,
                "alpha",
                "OpenCode Go",
                "https://opencode.ai/go/v1",
            ),
            WriteMode::Update,
        )
        .unwrap();
        write(&home.user_access, &node_did, &self_update)
            .await
            .expect("updating the same backend id with its own name is allowed");

        let (_, second_distinct) = DocumentWrite::from_document(
            InferenceDocument::Backend,
            &backend_doc(&node_did, "beta", "Workstation", "http://127.0.0.1:8000/v1"),
            WriteMode::Create,
        )
        .unwrap();
        write(&home.user_access, &node_did, &second_distinct)
            .await
            .expect("distinct name succeeds");

        let rename_to_duplicate = DocumentWrite {
            document: InferenceDocument::Backend,
            id: "beta".into(),
            mode: WriteMode::Update,
            patch: vec![("name".into(), Some(json!("OPENCode Go")))],
        };
        let error = write(&home.user_access, &node_did, &rename_to_duplicate)
            .await
            .expect_err("renaming to another backend's name must be refused");
        assert_eq!(
            error.refusal(),
            Some(InferenceRefusal::DuplicateBackendName)
        );
    }

    #[nuclei::test]
    async fn bulk_plan_refuses_two_backends_with_the_same_name() {
        let home = SignedHome::start("dup-backend-plan", Extensions::none()).await;
        let node_did = home.store.node_identity.did().to_owned();
        let first = backend_doc(&node_did, "first", "Local Box", "http://127.0.0.1:8000/v1");
        let second = backend_doc(&node_did, "second", "local box", "http://127.0.0.1:8001/v1");
        let plan = DesiredStateApplyPlan::new(vec![
            DesiredStateApplyDocument {
                collection: gents_store::collection::Collection::InferenceBackend,
                add: first.clone(),
                update: first,
            },
            DesiredStateApplyDocument {
                collection: gents_store::collection::Collection::InferenceBackend,
                add: second.clone(),
                update: second,
            },
        ])
        .unwrap();
        let result = home
            .user_access
            .transact_write("test.duplicate_backend_plan", |txn| {
                let mut plan = plan.clone();
                Box::pin(async move {
                    admit_plan_in_txn(txn, &mut plan)
                        .await
                        .map_err(PlanAdmissionFailure::into_failure)
                })
            })
            .await;
        assert!(
            matches!(
                result,
                Err(OperationFailure::Operation(
                    InferenceOperationError::DuplicateBackendName { .. }
                ))
            ),
            "expected duplicate backend name refusal, got {result:?}"
        );
    }

    #[nuclei::test]
    async fn backend_name_uniqueness_matches_lean_model() {
        use gents_lean_vocab::families::inference_operations_backend_name_admitted as family;

        #[derive(Debug, Clone, Copy, serde::Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum BackendNameMatch {
            Empty,
            Unique,
            SameBackendId,
            UnchangedNameOnUpdate,
            AnotherBackendInPlan,
            AnotherStoredBackend,
            StoredBackendReplacedByPlan,
            StoredBackendRemovedByPlan,
        }

        let cases = nuclei::task::spawn_blocking(family::cases::<BackendNameMatch>).await;
        let home = SignedHome::start("backend-name-lean", Extensions::none()).await;
        let node_did = home.store.node_identity.did().to_owned();
        let (_, seed) = DocumentWrite::from_document(
            InferenceDocument::Backend,
            &backend_doc(&node_did, "alpha", "Alpha Box", "http://127.0.0.1:8000/v1"),
            WriteMode::Create,
        )
        .unwrap();
        write(&home.user_access, &node_did, &seed).await.unwrap();

        struct BackendNameCaseSetup {
            candidate: InferenceBackend,
            stored_name: Option<&'static str>,
            pending: Vec<InferenceBackend>,
            planned_ids: Vec<(String, String)>,
        }

        for case in cases {
            let setup = match case.input.backend_name_match {
                BackendNameMatch::Empty => BackendNameCaseSetup {
                    candidate: serde_json::from_value(backend_doc(
                        &node_did,
                        "beta",
                        "   ",
                        "http://127.0.0.1:8001/v1",
                    ))
                    .unwrap(),
                    stored_name: None,
                    pending: Vec::new(),
                    planned_ids: Vec::new(),
                },
                BackendNameMatch::Unique => BackendNameCaseSetup {
                    candidate: serde_json::from_value(backend_doc(
                        &node_did,
                        "beta",
                        "Beta Box",
                        "http://127.0.0.1:8001/v1",
                    ))
                    .unwrap(),
                    stored_name: None,
                    pending: Vec::new(),
                    planned_ids: Vec::new(),
                },
                BackendNameMatch::SameBackendId => BackendNameCaseSetup {
                    candidate: serde_json::from_value(backend_doc(
                        &node_did,
                        "alpha",
                        "  alpha box ",
                        "http://127.0.0.1:8000/v1",
                    ))
                    .unwrap(),
                    stored_name: Some("Old Name"),
                    pending: Vec::new(),
                    planned_ids: Vec::new(),
                },
                BackendNameMatch::UnchangedNameOnUpdate => BackendNameCaseSetup {
                    candidate: serde_json::from_value(backend_doc(
                        &node_did,
                        "beta",
                        "Alpha Box",
                        "http://127.0.0.1:8001/v1",
                    ))
                    .unwrap(),
                    stored_name: Some("Alpha Box"),
                    pending: Vec::new(),
                    planned_ids: Vec::new(),
                },
                BackendNameMatch::AnotherBackendInPlan => BackendNameCaseSetup {
                    candidate: serde_json::from_value(backend_doc(
                        &node_did,
                        "gamma",
                        "BETA BOX",
                        "http://127.0.0.1:8002/v1",
                    ))
                    .unwrap(),
                    stored_name: None,
                    pending: vec![serde_json::from_value(backend_doc(
                        &node_did,
                        "beta",
                        "Beta Box",
                        "http://127.0.0.1:8001/v1",
                    ))
                    .unwrap()],
                    planned_ids: vec![
                        (node_did.clone(), "beta".to_owned()),
                        (node_did.clone(), "gamma".to_owned()),
                    ],
                },
                BackendNameMatch::AnotherStoredBackend => BackendNameCaseSetup {
                    candidate: serde_json::from_value(backend_doc(
                        &node_did,
                        "beta",
                        "alpha box",
                        "http://127.0.0.1:8001/v1",
                    ))
                    .unwrap(),
                    stored_name: Some("Old Beta"),
                    pending: Vec::new(),
                    planned_ids: Vec::new(),
                },
                BackendNameMatch::StoredBackendReplacedByPlan => BackendNameCaseSetup {
                    candidate: serde_json::from_value(backend_doc(
                        &node_did,
                        "beta",
                        "Alpha Box",
                        "http://127.0.0.1:8001/v1",
                    ))
                    .unwrap(),
                    stored_name: None,
                    pending: Vec::new(),
                    planned_ids: vec![
                        (node_did.clone(), "beta".to_owned()),
                        (node_did.clone(), "alpha".to_owned()),
                    ],
                },
                BackendNameMatch::StoredBackendRemovedByPlan => BackendNameCaseSetup {
                    candidate: serde_json::from_value(backend_doc(
                        &node_did,
                        "workstation",
                        "Alpha Box",
                        "http://127.0.0.1:8001/v1",
                    ))
                    .unwrap(),
                    stored_name: None,
                    pending: Vec::new(),
                    planned_ids: vec![
                        (node_did.clone(), "workstation".to_owned()),
                        (node_did.clone(), "alpha".to_owned()),
                    ],
                },
            };
            let admitted = home
                .user_access
                .transact_readonly("test.backend_name_lean", |txn| {
                    let candidate = setup.candidate.clone();
                    let stored_name = setup.stored_name;
                    let pending = setup.pending.clone();
                    let planned_ids = setup.planned_ids.clone();
                    Box::pin(async move {
                        Ok::<bool, anyhow::Error>(
                            ensure_unique_backend_name_in_txn(
                                txn,
                                &candidate,
                                stored_name,
                                &pending,
                                &planned_ids,
                            )
                            .await
                            .is_ok(),
                        )
                    })
                })
                .await
                .unwrap();
            case.check(admitted);
        }

        // Order-independent bulk swap: beta claims alpha's stored name before alpha is renamed.
        let beta_claims_alpha =
            backend_doc(&node_did, "beta", "Alpha Box", "http://127.0.0.1:8001/v1");
        let alpha_renames = backend_doc(
            &node_did,
            "alpha",
            "Renamed Alpha",
            "http://127.0.0.1:8000/v1",
        );
        let swap_plan = DesiredStateApplyPlan::new(vec![
            DesiredStateApplyDocument {
                collection: gents_store::collection::Collection::InferenceBackend,
                add: beta_claims_alpha.clone(),
                update: beta_claims_alpha,
            },
            DesiredStateApplyDocument {
                collection: gents_store::collection::Collection::InferenceBackend,
                add: alpha_renames.clone(),
                update: alpha_renames,
            },
        ])
        .unwrap();
        home.user_access
            .transact_write("test.swap_backend_names", |txn| {
                let mut plan = swap_plan.clone();
                Box::pin(async move {
                    admit_plan_in_txn(txn, &mut plan)
                        .await
                        .map(|_| ())
                        .map_err(PlanAdmissionFailure::into_failure)
                })
            })
            .await
            .expect("bulk plan swapping names must not depend on document order");

        let replacement = backend_doc(
            &node_did,
            "workstation",
            "Alpha Box",
            "http://127.0.0.1:8002/v1",
        );
        let replace_plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
            collection: gents_store::collection::Collection::InferenceBackend,
            add: replacement.clone(),
            update: replacement,
        }])
        .unwrap()
        .with_removals(vec![(
            gents_store::collection::Collection::InferenceBackend,
            node_did.clone(),
            "alpha".to_owned(),
        )])
        .unwrap();
        home.user_access
            .transact_write("test.remove_and_readd_backend_name", |txn| {
                let mut plan = replace_plan.clone();
                Box::pin(async move {
                    admit_plan_in_txn(txn, &mut plan)
                        .await
                        .map(|_| ())
                        .map_err(PlanAdmissionFailure::into_failure)
                })
            })
            .await
            .expect("bulk plan removing a backend and reusing its name must succeed");
    }

    #[nuclei::test]
    async fn profile_write_receipt_warns_when_reasoning_effort_is_outside_discovered_set() {
        use gents_documents::inference_defaults::ReasoningEffort;
        use gents_documents::AdvertisedModel;

        let home = SignedHome::start("profile-effort-warning", Extensions::none()).await;
        let node_did = home.store.node_identity.did().to_owned();
        let (_, backend_write) = DocumentWrite::from_document(
            InferenceDocument::Backend,
            &backend_doc(
                &node_did,
                "opencode",
                "OpenCode Go",
                "https://opencode.ai/v1",
            ),
            WriteMode::Create,
        )
        .unwrap();
        write(&home.user_access, &node_did, &backend_write)
            .await
            .unwrap();
        let backend: InferenceBackend = serde_json::from_value(backend_doc(
            &node_did,
            "opencode",
            "OpenCode Go",
            "https://opencode.ai/v1",
        ))
        .unwrap();
        let catalog = gents_documents::BackendModelCatalog {
            node_did: None,
            observed_at: "2026-01-01T00:00:00Z".to_owned(),
            models: vec![AdvertisedModel {
                model_name: "glm-5.4".to_owned(),
                display_name: None,
                context_window: None,
                max_context_window: None,
                max_output_tokens: None,
                reasoning_efforts: Some(vec![
                    ReasoningEffort::Low,
                    ReasoningEffort::High,
                    ReasoningEffort::Max,
                ]),
            }],
        };
        home.user_access
            .transact_write("test.record_catalog", |txn| {
                let backend = &backend;
                let catalog = catalog.clone();
                Box::pin(async move {
                    crate::backends::registry::record_model_catalog_in_txn(txn, backend, catalog)
                        .await
                })
            })
            .await
            .unwrap();

        let (_, invalid_effort_write) = DocumentWrite::from_document(
            InferenceDocument::Profile,
            &json!({
                "node_did": node_did,
                "profile_id": "opencode-coder",
                "backend_id": "opencode",
                "model_name": "glm-5.4",
                "reasoning_effort": "medium",
            }),
            WriteMode::Create,
        )
        .unwrap();
        let receipt = write(&home.user_access, &node_did, &invalid_effort_write)
            .await
            .expect("OpenAI-compatible profile save should succeed with warning");
        assert_eq!(
            receipt.warnings,
            vec![
                "profile opencode-coder: reasoning_effort 'medium' isn't accepted by glm-5.4; it accepts low, high or max"
            ]
        );

        let (_, valid_effort_write) = DocumentWrite::from_document(
            InferenceDocument::Profile,
            &json!({
                "node_did": node_did,
                "profile_id": "opencode-coder",
                "backend_id": "opencode",
                "model_name": "glm-5.4",
                "reasoning_effort": "high",
            }),
            WriteMode::Update,
        )
        .unwrap();
        let receipt = write(&home.user_access, &node_did, &valid_effort_write)
            .await
            .unwrap();
        assert!(receipt.warnings.is_empty(), "{:?}", receipt.warnings);
    }
}
