//! A serialized [`TrialSpec`] never carries checks, tiers, splits or other
//! cases; the one field that names a case is [`TrialSpec::script_key`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::BoxFuture;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use nuclei::sync::CancellationToken;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::runner::cluster::NodeTarget;
use crate::runner::embedded::observe::{InferenceCallEvidence, MessageEvidence, ToolCallEvidence};
use crate::runner::progress::StageProgress;
use crate::runner::scripted::ScriptKey;
use crate::{Anchor, OutcomeKind, ProviderReason, SubjectUsage, TrialUsage};
use gents_documents::{EvalCapture, EvalFixtureDocument};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Isolation {
    Embedded,
    /// Embedded trials in a process its launcher declared to run inside a
    /// container (`--allow-host-bash`). The runner cannot verify the claim;
    /// the container, not the runner, is the boundary of the host bash a
    /// subject opting in may then hold.
    Contained,
    Process,
}

/// Thread-safe slot where an executor snapshots completed stage evidence
/// (including scope and pooled provenance) before post-stage I/O or cluster
/// shutdown, so forced teardown drop never loses decided subject failures or
/// pooled provenance.
#[derive(Clone, Default)]
pub struct PartialEvidenceSlot(std::sync::Arc<std::sync::Mutex<Option<TrialEvidence>>>);

impl PartialEq for PartialEvidenceSlot {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for PartialEvidenceSlot {}

impl std::fmt::Debug for PartialEvidenceSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PartialEvidenceSlot")
    }
}

impl PartialEvidenceSlot {
    pub fn store(&self, evidence: TrialEvidence) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(evidence);
    }

    pub fn push_stage(&self, stage: StageEvidence) {
        let mut guard = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(evidence) = guard.as_mut() {
            evidence.stages.push(stage);
            evidence.anchor = Anchor {
                terminal_states: evidence
                    .stages
                    .iter()
                    .filter_map(|s| s.terminal_state)
                    .collect(),
                requests: evidence
                    .stages
                    .iter()
                    .filter(|s| s.request_id.is_some())
                    .count() as u32,
                inference_calls: evidence
                    .stages
                    .iter()
                    .map(|s| s.inference_calls.len() as u32)
                    .sum(),
            };
            evidence.evidence_digest =
                TrialEvidence::digest(&evidence.stages, &evidence.usage, &evidence.anchor);
        }
    }

    pub fn take(&self) -> Option<TrialEvidence> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialSpec {
    pub trial_id: String,
    pub pack_dir: PathBuf,
    pub pack_digest: String,
    pub agent_slot: String,
    pub evaluator_did: String,
    pub inference: InferenceBinding,
    pub fixtures: TrialFixtures,
    #[serde(default)]
    pub host_bash: bool,
    /// Core packs installed on the subject before its first stage.
    #[serde(default)]
    pub core_packs: Vec<String>,
    /// Core packs of `core_packs` then turned on as an explicit enable does.
    #[serde(default)]
    pub enabled_core_packs: Vec<String>,
    /// The inference slots the definition's subject names; a plugin model
    /// slot among them is bound to the trial's profile.
    #[serde(default)]
    pub inference_slots: Vec<String>,
    pub stages: Vec<StageSpec>,
    /// How many peered nodes the trial's case runs on.
    #[serde(default = "single_node")]
    pub node_count: usize,
    pub trial_dir: PathBuf,
    #[serde(skip)]
    pub oauth_broker_file: Option<PathBuf>,
    pub script_key: Option<ScriptKey>,
    #[serde(skip)]
    pub progress: StageProgress,
    #[serde(skip)]
    pub review: super::review::StageReview,
    #[serde(skip)]
    pub partial_evidence: PartialEvidenceSlot,
}

impl TrialSpec {
    #[cfg(test)]
    pub(crate) fn empty_for_tests(trial_id: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let evaluator = gents_store::identity::KeyIdentity::load_or_create(
            directory.path().join("evaluator.key"),
            None,
        )
        .unwrap();
        Self {
            trial_id: trial_id.to_string(),
            pack_dir: PathBuf::new(),
            pack_digest: String::new(),
            agent_slot: String::new(),
            evaluator_did: gents_store::identity::NodeIdentity::did(&evaluator).to_owned(),
            inference: InferenceBinding {
                profile: Value::Null,
                backend: Value::Null,
                sampling: None,
                execution: None,
                retry_policy: None,
                seed: 0,
            },
            fixtures: TrialFixtures::default(),
            host_bash: false,
            core_packs: Vec::new(),
            enabled_core_packs: Vec::new(),
            inference_slots: Vec::new(),
            stages: Vec::new(),
            node_count: 1,
            trial_dir: PathBuf::new(),
            oauth_broker_file: None,
            script_key: None,
            progress: StageProgress::default(),
            review: Default::default(),
            partial_evidence: PartialEvidenceSlot::default(),
        }
    }
}

/// Copied verbatim so a later edit cannot change what a finished trial meant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InferenceBinding {
    pub profile: Value,
    pub backend: Value,
    pub sampling: Option<Value>,
    pub execution: Option<Value>,
    pub retry_policy: Option<Value>,
    pub seed: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialFixtures {
    pub schemas: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seed_schemas: Vec<String>,
    pub documents: Vec<FixtureDocument>,
    pub files: Vec<FixtureFile>,
}

impl TrialFixtures {
    /// What the cluster node at `index` installs: the documents it holds, and
    /// on node 0 alone the files of the workspace every node shares.
    pub(crate) fn for_node(&self, index: usize) -> Self {
        Self {
            schemas: self.schemas.clone(),
            seed_schemas: self.seed_schemas.clone(),
            documents: self
                .documents
                .iter()
                .filter(|document| document.node.is_none_or(|node| node == index))
                .cloned()
                .collect(),
            files: if index == 0 {
                self.files.clone()
            } else {
                Vec::new()
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixtureDocument {
    pub collection: String,
    pub document: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_readers: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub session_agent_owned: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub expired_client_request: bool,
    /// The cluster node that holds the document; absent, every node does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<usize>,
}

impl From<&EvalFixtureDocument> for FixtureDocument {
    fn from(document: &EvalFixtureDocument) -> Self {
        Self {
            collection: document.collection.clone(),
            document: document.document.clone(),
            session_readers: document.session_readers.clone(),
            session_agent_owned: document.session_agent_owned,
            expired_client_request: document.expired_client_request,
            node: document.node.map(|index| index as usize),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixtureFile {
    pub path: String,
    pub contents: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageSpec {
    pub stage_id: String,
    pub prompt: String,
    /// Written instead of submitting `prompt`.
    pub seed: Option<FixtureDocument>,
    #[serde(default = "fire_expected")]
    pub expect_fire: bool,
    /// Absent, the stage waits for its request's own terminal state.
    #[serde(default)]
    pub deadline_secs: Option<u64>,
    #[serde(default)]
    pub settle: bool,
    #[serde(default)]
    pub continuation: Option<gents_documents::EvalContinuation>,
    #[serde(default)]
    pub review_previous: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeTarget>,
    pub captures: Vec<Capture>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Capture {
    Schema {
        name: String,
        collections: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<NodeTarget>,
    },
    Documents {
        name: String,
        collection: String,
        filter: Value,
        fields: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        signer: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signed_by: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<NodeTarget>,
    },
    File {
        name: String,
        glob: String,
        /// Paths whose text the stage's checks read; text is kept for these
        /// alone, so retained text is bounded by what the case names.
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        text_paths: BTreeSet<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<NodeTarget>,
    },
    Runs {
        name: String,
        trigger_id: Option<String>,
        source_collection: Option<String>,
        of_seed: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<NodeTarget>,
    },
}

impl Capture {
    pub fn node(&self) -> Option<NodeTarget> {
        match self {
            Self::Schema { node, .. }
            | Self::Documents { node, .. }
            | Self::File { node, .. }
            | Self::Runs { node, .. } => *node,
        }
    }

    pub fn on_node(mut self, target: NodeTarget) -> Self {
        match &mut self {
            Self::Schema { node, .. }
            | Self::Documents { node, .. }
            | Self::File { node, .. }
            | Self::Runs { node, .. } => *node = Some(target),
        }
        self
    }
}

fn fire_expected() -> bool {
    true
}

fn single_node() -> usize {
    1
}

impl From<&EvalCapture> for Capture {
    fn from(capture: &EvalCapture) -> Self {
        let node = capture
            .node()
            .map(|index| NodeTarget::Index(index as usize));
        match capture {
            EvalCapture::Schema {
                name, collections, ..
            } => Self::Schema {
                name: name.clone(),
                collections: collections.clone(),
                node,
            },
            EvalCapture::Documents {
                name,
                collection,
                filter,
                fields,
                signer,
                signed_by,
                ..
            } => Self::Documents {
                name: name.clone(),
                collection: collection.clone(),
                filter: filter.clone(),
                fields: fields.clone(),
                signer: *signer,
                signed_by: signed_by.clone(),
                node,
            },
            EvalCapture::File { name, glob } => Self::File {
                name: name.clone(),
                glob: glob.clone(),
                text_paths: BTreeSet::new(),
                node: None,
            },
            EvalCapture::Runs {
                name,
                trigger_id,
                source_collection,
                of_seed,
                ..
            } => Self::Runs {
                name: name.clone(),
                trigger_id: trigger_id.clone(),
                source_collection: source_collection.clone(),
                of_seed: *of_seed,
                node,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialLocator {
    pub trial_node_did: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peer_node_dids: Vec<String>,
    pub session_id: String,
    /// A locator only. Never identity.
    pub home_hint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageEvidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_agent: Option<super::subject_binding::SubjectAgent>,
    pub stage_id: String,
    pub request_id: Option<String>,
    pub terminal_state: Option<RequestLifecycleState>,
    pub failure_kind: Option<OutcomeKind>,
    /// What the runner saw that ended the stage, when the request's own
    /// record does not say: a trigger's recorded error, or a seed that fired
    /// nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_detail: Option<String>,
    /// Set when a pre-prompt fixture-seed stage drifted (`Eval.seedDriftOutcome`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub seed_drifted: bool,
    /// Set when this stage was ended by the trial's cancellation token rather
    /// than a subject or runtime failure of its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
    pub provider_reason: Option<ProviderReason>,
    pub messages: Vec<MessageEvidence>,
    pub tool_calls: Vec<ToolCallEvidence>,
    pub inference_calls: Vec<InferenceCallEvidence>,
    pub captures: BTreeMap<String, CaptureResult>,
    #[serde(default)]
    pub prods: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CaptureResult {
    Schema {
        collections: Vec<Value>,
    },
    Documents {
        rows: Vec<Value>,
    },
    Files {
        files: Vec<FileRef>,
        /// Recorded rather than dropped, so a check can tell an empty capture
        /// from files refused outside the trial's workspace; defaulted, so
        /// older evidence still reads.
        #[serde(default)]
        outside_workspace: Vec<String>,
        /// Matches that are not regular files (directories, dangling links),
        /// recorded so a check can tell an occupied path from an absent one.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        non_files: Vec<String>,
    },
}

/// Evidence is held in memory for grading, so a captured file's text is retained only up to this size.
pub const FILE_TEXT_LIMIT_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRef {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
    /// Read for a path the capture's `text_paths` names, absent otherwise.
    /// Never serialized: `sha256` already digests the bytes, so the evidence
    /// digest is the same whether or not text was kept.
    #[serde(skip)]
    pub text: Option<FileText>,
}

impl FileRef {
    pub fn new(path: String, bytes: Vec<u8>, keep_text: bool) -> Self {
        let size = bytes.len() as u64;
        let sha256 = gents_protocol::digest::sha256_hex(&bytes);
        let text = keep_text.then(|| {
            if size > FILE_TEXT_LIMIT_BYTES {
                FileText::OverLimit
            } else {
                String::from_utf8(bytes).map_or(FileText::NotUtf8, FileText::Kept)
            }
        });
        Self {
            path,
            sha256,
            bytes: size,
            text,
        }
    }

    pub fn from_reader<R>(
        path: String,
        mut reader: R,
        keep_text: bool,
        max_bytes: u64,
    ) -> anyhow::Result<Self>
    where
        R: std::io::Read,
    {
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut total: u64 = 0;
        let mut kept: Vec<u8> = Vec::new();
        let mut over_text_limit = false;
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            anyhow::ensure!(
                total <= max_bytes,
                "captured file {path:?} exceeds maximum capture size ({max_bytes} bytes)"
            );
            hasher.update(&buf[..n]);
            if keep_text && !over_text_limit {
                if kept.len() as u64 + n as u64 > FILE_TEXT_LIMIT_BYTES {
                    over_text_limit = true;
                    kept.clear();
                } else {
                    kept.extend_from_slice(&buf[..n]);
                }
            }
        }
        let sha256 = gents_protocol::digest::lower_hex(hasher.finalize());
        let text = keep_text.then(|| {
            if over_text_limit {
                FileText::OverLimit
            } else {
                String::from_utf8(kept).map_or(FileText::NotUtf8, FileText::Kept)
            }
        });
        Ok(Self {
            path,
            sha256,
            bytes: total,
            text,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileText {
    Kept(String),
    NotUtf8,
    OverLimit,
}

/// Persisted trial ownership roots written beside retained trial evidence so
/// `recollect` and transcript export evaluate the exact same scope as `run`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialScopeRecord {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_dids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trigger_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stage_request_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seed_doc_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialEvidence {
    pub locator: TrialLocator,
    pub stages: Vec<StageEvidence>,
    pub usage: TrialUsage,
    pub anchor: Anchor,
    pub evidence_digest: String,
    /// Outside the digest: its timings differ between trials whose evidence
    /// is the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_usage: Option<SubjectUsage>,
    /// Outside the digest: persisted scope roots for retained recollection and
    /// transcript export parity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial_scope: Option<TrialScopeRecord>,
    /// Outside the digest: server generation, wave membership, and honest
    /// isolation classification for pooled trials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pooled: Option<crate::runner::cluster::PooledProvenance>,
}

impl TrialEvidence {
    /// SHA-256 over canonical JSON of `(stages, usage, anchor)`.
    pub fn digest(stages: &[StageEvidence], usage: &TrialUsage, anchor: &Anchor) -> String {
        #[derive(Serialize)]
        struct DigestInput<'a> {
            stages: &'a [StageEvidence],
            usage: &'a TrialUsage,
            anchor: &'a Anchor,
        }

        // The fallbacks should be unreachable; a digest over nothing would make
        // unlike trials compare equal, so it is reported rather than absorbed.
        let value = serde_json::to_value(DigestInput {
            stages,
            usage,
            anchor,
        })
        .unwrap_or_else(|error| {
            tracing::error!(
                error = %format!("{error:#}"),
                "eval trial evidence did not serialize; its digest covers nothing"
            );
            Value::Null
        });
        let bytes = serde_json::to_vec(&canonical(value)).unwrap_or_else(|error| {
            tracing::error!(
                error = %format!("{error:#}"),
                "eval trial evidence digest input did not encode; its digest covers nothing"
            );
            Vec::new()
        });
        gents_protocol::digest::sha256_hex(bytes)
    }

    pub fn new(
        locator: TrialLocator,
        stages: Vec<StageEvidence>,
        usage: TrialUsage,
        anchor: Anchor,
    ) -> Self {
        let evidence_digest = Self::digest(&stages, &usage, &anchor);
        Self {
            locator,
            stages,
            usage,
            anchor,
            evidence_digest,
            subject_usage: None,
            trial_scope: None,
            pooled: None,
        }
    }

    pub fn infrastructure(locator: TrialLocator) -> Self {
        Self::new(
            locator,
            Vec::new(),
            TrialUsage::default(),
            Anchor {
                terminal_states: Vec::new(),
                requests: 0,
                inference_calls: 0,
            },
        )
    }
}

/// Sorts object keys so the digest does not depend on the order a home wrote a
/// row. `serde_json` keeps insertion order on any build that enables
/// `preserve_order`, so this sort must not be removed while that build may be
/// in use.
fn canonical(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().collect();
            entries.sort_by(|(left, _), (right, _)| left.cmp(right));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key, canonical(value)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonical).collect()),
        other => other,
    }
}

pub trait TrialExecutor: Send + Sync {
    fn isolation(&self) -> Isolation;

    fn wants_script_key(&self) -> bool {
        false
    }

    /// How many DefraDB nodes one trial occupies, used to budget in-process
    /// trial concurrency against `EMBEDDED_TRIAL_CEILING`.
    fn nodes_per_trial(&self) -> usize {
        1
    }

    /// Whether this executor supports pooled wave execution on a shared server.
    fn supports_pooled(&self) -> bool {
        false
    }

    /// Whether child trial processes run inside containers that cannot reach
    /// host loopback services such as the launcher-side OAuth broker.
    fn uses_containerized_children(&self) -> bool {
        false
    }

    /// Core pack archives carried for trial installation and freeze validation.
    fn core_pack_archives(&self) -> gents::core_packs::Archives<'_> {
        gents_core_packs::archives()
    }

    /// Boots one shared server generation for a conflict-free pooled wave,
    /// returning its unique `server_id`.
    fn begin_pooled_wave<'a>(
        &'a self,
        _spec: &'a crate::runner::cluster::PooledWaveSpec,
    ) -> BoxFuture<'a, anyhow::Result<String>> {
        Box::pin(async move {
            Err(crate::runner::cluster::ClusterError::PooledProvisionerUnavailable.into())
        })
    }

    /// Drains all tenants leased in `wave_id`, runs the after-wave cross-tenant
    /// isolation oracle when `run_oracle` is true, shuts down the shared server,
    /// and wipes its store cleanly before the next wave begins.
    fn finish_pooled_wave<'a>(
        &'a self,
        _wave_id: &'a str,
        _run_oracle: bool,
    ) -> BoxFuture<'a, anyhow::Result<crate::runner::cluster::WaveOracleReport>> {
        Box::pin(async move {
            Err(crate::runner::cluster::ClusterError::PooledProvisionerUnavailable.into())
        })
    }

    /// Synchronously detach and tear down an active pooled wave generation on
    /// future drop or panic so no child server or bookkeeping is stranded.
    fn abort_pooled_wave(&self, _wave_id: &str) {}

    /// Creates the trial's identity (and, for embedded, its home) so the
    /// `EvalTrial` row can be written before execution. Never returns `Err`: a
    /// failed provisioning returns a locator whose `trial_node_did` is
    /// `"did:unprovisioned"`, and [`Self::execute`] then returns
    /// [`TrialEvidence::infrastructure`].
    fn provision<'a>(&'a self, spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator>;

    /// Release a trial that was provisioned and will never run (the embedded
    /// executor holds a booted home between [`Self::provision`] and
    /// [`Self::execute`]); the default does nothing.
    fn discard<'a>(&'a self, _trial_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {})
    }

    /// Never returns `Err`. Observes `cancel`: on cancellation, interrupts the
    /// current request and returns what it has.
    fn execute<'a>(
        &'a self,
        spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence>;

    /// Reads captures back out of a home that already ran, when it still
    /// exists. Recollected evidence is capture evidence, not gradeable
    /// evidence: a finished home records which requests a session held, not
    /// which stage submitted them, so the stages this returns are named by
    /// their position in the session (`"0"`, `"1"`, …) and match no case's
    /// `stage_id`, and `interrupted_on_deadline` is unknowable afterwards.
    fn recollect<'a>(
        &'a self,
        at: &'a TrialLocator,
        captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>>;

    /// Whether the provider `spec` infers on answers at all, asked after an
    /// attempt that was not evidence and while the run waits out an outage.
    /// An executor without a provider of its own answers `true`.
    fn provider_answers<'a>(&'a self, _spec: &'a TrialSpec) -> BoxFuture<'a, bool> {
        Box::pin(async move { true })
    }
}

#[cfg(test)]
mod tests {
    use crate::runner::scripted::ScriptedExecutor;

    #[test]
    fn the_evidence_digest_ignores_the_locator_and_is_stable() {
        let a = ScriptedExecutor::passed_evidence(
            "did:a",
            "s1",
            "items",
            vec![serde_json::json!({"k": 1})],
        );
        let mut b = a.clone();
        b.locator.home_hint = Some("elsewhere".into());
        b.locator.trial_node_did = "did:b".into();
        assert_eq!(a.evidence_digest, b.evidence_digest);
        let c = ScriptedExecutor::passed_evidence(
            "did:a",
            "s1",
            "items",
            vec![serde_json::json!({"k": 2})],
        );
        assert_ne!(a.evidence_digest, c.evidence_digest);
    }

    #[test]
    fn a_file_capture_digests_the_same_whether_or_not_its_text_was_kept() {
        use super::{CaptureResult, FileRef, FileText, TrialEvidence};

        let digest = |sha256: &str, text: Option<FileText>, non_files: Vec<String>| {
            let mut evidence = ScriptedExecutor::passed_evidence("did:a", "s1", "items", vec![]);
            evidence.stages[0].captures.insert(
                "notes".into(),
                CaptureResult::Files {
                    files: vec![FileRef {
                        path: "notes.txt".into(),
                        sha256: sha256.into(),
                        bytes: 5,
                        text,
                    }],
                    outside_workspace: vec![],
                    non_files,
                },
            );
            TrialEvidence::digest(&evidence.stages, &evidence.usage, &evidence.anchor)
        };
        let bare = digest("aa", None, vec![]);
        assert_eq!(
            bare,
            digest("aa", Some(FileText::Kept("hello".into())), vec![])
        );
        assert_eq!(bare, digest("aa", Some(FileText::NotUtf8), vec![]));
        assert_ne!(bare, digest("bb", None, vec![]), "the bytes still count");
        assert_ne!(
            bare,
            digest("aa", None, vec!["logs".into()]),
            "an occupied path still counts"
        );
        assert_eq!(
            serde_json::to_value(FileRef {
                path: "notes.txt".into(),
                sha256: "aa".into(),
                bytes: 5,
                text: Some(FileText::Kept("hello".into())),
            })
            .unwrap(),
            serde_json::json!({"path": "notes.txt", "sha256": "aa", "bytes": 5}),
            "a file reference digests as it did before text was kept"
        );
    }

    #[test]
    fn the_evidence_digest_ignores_the_key_order_of_captured_rows() {
        let one = ScriptedExecutor::passed_evidence(
            "did:a",
            "s1",
            "items",
            vec![serde_json::json!({"a": 1, "b": {"y": 2, "x": 3}})],
        );
        let other = ScriptedExecutor::passed_evidence(
            "did:a",
            "s1",
            "items",
            vec![serde_json::json!({"b": {"x": 3, "y": 2}, "a": 1})],
        );
        assert_eq!(one.evidence_digest, other.evidence_digest);
    }
}
