//! What the Node attests: every receipt is written by the Node's own key and
//! told from any other row of the collection by its registered owner.

use super::*;
use chrono::SecondsFormat;
use gents_documents::source_workspace::{
    attested_receipts, create_receipt, AttestedReceipts, SourceReceiptDocument, StoredReceipt,
};
use gents_protocol::file_changes::content_hash;
use gents_protocol::operations::pack::PackSource;

/// One of the Node's own receipts as a model reads it.
pub(super) fn summary(row: &StoredReceipt) -> Value {
    let receipt = &row.document;
    json!({
        "receipt_id": receipt.receipt_id,
        "phase": receipt.phase,
        "outcome": receipt.outcome,
        "source_digest": receipt.source_digest,
        "archive_digest": receipt.archive_digest,
        "artifact_digest": receipt.artifact_digest,
        "installed_ref": receipt.installed_ref,
        "created_at": receipt.created_at,
    })
}

/// A new attempt of `phase`.
pub(super) fn new_attempt(phase: &str) -> String {
    format!("{phase}:{}", uuid::Uuid::new_v4())
}

/// What one receipt says beyond the fields every receipt carries.
pub(super) struct Attestation<'a> {
    pub(super) workspace: &'a StoredWorkspace,
    pub(super) phase: &'static str,
    pub(super) outcome: &'a str,
    pub(super) source_digest: &'a str,
    pub(super) inputs: Value,
    pub(super) toolchain: Value,
    pub(super) cases: Value,
    pub(super) checks: Value,
    pub(super) archive_digest: Option<&'a str>,
    pub(super) artifact_digest: Option<&'a str>,
    pub(super) artifact_bytes: Option<u64>,
    pub(super) build_receipt_id: Option<&'a str>,
    pub(super) installed_ref: Option<String>,
    /// The attempt the receipt records; `None` names a new one.
    pub(super) attempt_id: Option<String>,
    /// Orders the Node's receipts of the workspace (Lean
    /// `SourceInstall.selectReceipt`).
    pub(super) sequence: u64,
}

impl ConfigCommandTool {
    /// The workspace's receipt rows as the Node reads them: its own decoded
    /// oldest first, every other row only counted by owner.
    pub(super) async fn source_receipt_rows(
        &self,
        workspace_doc_id: &str,
    ) -> Result<AttestedReceipts> {
        let (access, node) = self.source_node()?;
        Ok(access
            .transact_readonly("source.receipts", |txn| {
                let node = &node;
                Box::pin(async move { attested_receipts(txn, node, workspace_doc_id, None).await })
            })
            .await?)
    }

    /// Writes, as the Node, the install receipt of every attempt the node's
    /// record of `coordinate` says published a build of `workspace` and
    /// that has none yet. The attempt was named and committed with the
    /// publication, so a receipt lost after the commit is written from the
    /// record here (Lean `SourceInstall.Target`).
    pub(super) async fn source_reconcile_installs(
        &self,
        workspace: &StoredWorkspace,
        coordinate: &str,
    ) -> Result<Vec<StoredReceipt>> {
        let (access, node) = self.source_node()?;
        let owner = self.node_did.as_str();
        let (sources, receipts) = access
            .transact_readonly("source.installs", |txn| {
                let node = &node;
                Box::pin(async move {
                    let sources =
                        gents_pack::pack::recorded_sources(txn, owner, coordinate).await?;
                    let receipts = attested_receipts(txn, node, &workspace.doc_id, None).await?;
                    Ok::<_, anyhow::Error>((sources, receipts.own))
                })
            })
            .await?;
        let mut written = Vec::new();
        for source in sources.into_iter().rev() {
            let PackSource::Workspace {
                workspace: published_from,
                build_receipt,
                attempt,
            } = source
            else {
                continue;
            };
            let recorded = |receipt: &&StoredReceipt| {
                receipt.document.phase == "install" && receipt.document.attempt_id == attempt
            };
            if published_from != workspace.doc_id
                || receipts.iter().any(|receipt| recorded(&receipt))
                || written.iter().any(|receipt| recorded(&receipt))
            {
                continue;
            }
            let Some(build) = receipts.iter().find(|receipt| {
                receipt.doc_id == build_receipt && receipt.document.phase == "build"
            }) else {
                continue;
            };
            let build = &build.document;
            let installed_ref = build
                .artifact_digest
                .as_ref()
                .map(|digest| format!("{coordinate}@{digest}"));
            written.push(
                self.source_attest(Attestation {
                    workspace,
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
                    installed_ref,
                    attempt_id: Some(attempt.clone()),
                    sequence: build.sequence,
                })
                .await?,
            );
        }
        Ok(written)
    }

    /// Writes one receipt as the Node and returns it.
    pub(super) async fn source_attest(
        &self,
        attestation: Attestation<'_>,
    ) -> Result<StoredReceipt> {
        let node_doc = self.source_node_doc().await?;
        let workspace_doc = &attestation.workspace.doc_id;
        let receipt_id = content_hash(&serde_json::to_vec(&json!([
            self.node_did,
            workspace_doc,
            attestation.phase,
            attestation.source_digest,
            attestation.inputs,
            attestation.archive_digest,
            attestation.artifact_digest,
            attestation.toolchain,
            attestation.outcome,
            attestation.build_receipt_id,
        ]))?);
        let receipt = SourceReceiptDocument {
            node_doc_id: node_doc,
            workspace_doc_id: workspace_doc.clone(),
            receipt_id,
            attempt_id: attestation
                .attempt_id
                .unwrap_or_else(|| new_attempt(attestation.phase)),
            sequence: attestation.sequence,
            phase: attestation.phase.to_owned(),
            kind: attestation.workspace.document.kind,
            source_digest: attestation.source_digest.to_owned(),
            inputs: attestation.inputs,
            toolchain: attestation.toolchain,
            outcome: attestation.outcome.to_owned(),
            cases: attestation.cases,
            checks: attestation.checks,
            archive_digest: attestation.archive_digest.map(str::to_owned),
            artifact_digest: attestation.artifact_digest.map(str::to_owned),
            artifact_bytes: attestation.artifact_bytes,
            build_receipt_id: attestation.build_receipt_id.map(str::to_owned),
            installed_ref: attestation.installed_ref,
            requester_did: self.core.agent_did().to_owned(),
            caused_by_request_doc_id: self
                .envelope
                .runtime()
                .and_then(|runtime| runtime.request_id),
            caused_by_tool_call_doc_id: None,
            created_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        };
        let (access, _) = self.source_node()?;
        let doc_id = access
            .transact_write("source.attest", |txn| {
                let receipt = &receipt;
                Box::pin(async move { create_receipt(txn, receipt).await })
            })
            .await?;
        Ok(StoredReceipt {
            doc_id,
            document: receipt,
        })
    }

    /// The Node's record that a workspace was deleted; its receipts outlive
    /// it.
    pub(in crate::builtin::self_config::command) async fn source_retired(
        &self,
        workspace: &StoredWorkspace,
        source_digest: String,
    ) -> Result<String> {
        let newest = self
            .source_receipt_rows(&workspace.doc_id)
            .await?
            .own
            .iter()
            .map(|receipt| receipt.document.sequence)
            .max()
            .unwrap_or_default();
        Ok(self
            .source_attest(Attestation {
                workspace,
                phase: "retire",
                outcome: "source_deleted",
                source_digest: &source_digest,
                inputs: Value::Null,
                toolchain: Value::Null,
                cases: Value::Null,
                checks: Value::Null,
                archive_digest: None,
                artifact_digest: None,
                artifact_bytes: None,
                build_receipt_id: None,
                installed_ref: None,
                attempt_id: None,
                sequence: newest,
            })
            .await?
            .document
            .receipt_id)
    }

    pub(super) async fn source_receipts(&self, argv: &[String]) -> Result<String> {
        let parsed = ParsedArgs::parse_allowed(
            argv,
            &[],
            Some((
                &["phase", "limit"],
                "source receipts takes options phase (build, install or retire) and limit",
            )),
        )?;
        let [id] = parsed.positionals.as_slice() else {
            bail!("source receipts takes one workspace ID");
        };
        let phase = parsed.one("phase")?;
        anyhow::ensure!(
            phase.is_none_or(|phase| matches!(phase, "build" | "install" | "retire")),
            "options.phase is build, install or retire"
        );
        let limit = parse_limit(&parsed)?;
        let workspace = self.source_workspace(id).await?;
        let rows = self.source_receipt_rows(&workspace.doc_id).await?;
        let items: Vec<Value> = rows
            .own
            .iter()
            .rev()
            .filter(|row| phase.is_none_or(|phase| row.document.phase == phase))
            .take(limit)
            .map(summary)
            .collect();
        ordered! {
            "items": items,
            "untrusted_receipts": rows.others.len(),
            "note": "Newest first: this node's receipts. Rows another writer left are counted, not shown.",
            "next_call": json!({"argv":["source","get",id]}),
        }
        .pretty()
    }
}
