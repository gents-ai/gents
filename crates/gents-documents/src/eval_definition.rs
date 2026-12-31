use std::collections::{BTreeMap, BTreeSet};

use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Serialize};

pub const LLM_JUDGE_CHECK: &str = "llm_judge";

/// Allowed `EvalSubjectFixture.documents` collection keys and each collection's
/// identity field name.
pub const SUBJECT_FIXTURE_DOCUMENT_IDS: &[(&str, &str)] = &[
    ("agents", "agent_slot"),
    ("contexts", "context_id"),
    ("tools", "tools_id"),
    ("skills", "skill_id"),
    ("datastore_tool_surfaces", "surface_id"),
    ("agent_targets", "target_id"),
];

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub enum EvalSplit {
    Train,
    Validation,
    HeldOut,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub enum EvalTier {
    Development,
    Acceptance,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub enum EvalReducer {
    #[default]
    WeightedMean,
    All,
    LastStage,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub enum EvalSubjectKind {
    Agent,
}

#[cfg(feature = "typescript")]
pub(crate) struct TsUnknown;

#[cfg(feature = "typescript")]
impl ts_rs::TS for TsUnknown {
    type WithoutGenerics = Self;

    fn name() -> String {
        "unknown".to_owned()
    }

    fn inline() -> String {
        "unknown".to_owned()
    }

    fn inline_flattened() -> String {
        "unknown".to_owned()
    }

    fn decl() -> String {
        "unknown".to_owned()
    }

    fn decl_concrete() -> String {
        "unknown".to_owned()
    }
}

/// What a suite layers on the Engineer `gents init --engineer` makes; it only adds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalSubjectFixture {
    pub name: String,
    pub why: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[cfg_attr(
        feature = "typescript",
        ts(as = "Option<BTreeMap<String, Vec<TsUnknown>>>", optional = nullable)
    )]
    pub documents: BTreeMap<String, Vec<serde_json::Value>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[cfg_attr(
        feature = "typescript",
        ts(as = "Option<BTreeMap<String, TsUnknown>>", optional = nullable)
    )]
    pub engineer: BTreeMap<String, serde_json::Value>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub slot_agents: Vec<String>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub assets: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalSubject {
    pub kind: EvalSubjectKind,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub inference_slots: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "typescript", ts(as = "Option<bool>", optional = nullable))]
    pub host_bash: bool,
    /// Core packs (`gents/script`, ...) each trial installs on the subject
    /// before its first stage, left as `gents init` leaves them on the
    /// Engineer, from the archives the running build carries.
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub core_packs: Vec<String>,
    /// Core packs of `core_packs` each trial then turns on for the subject
    /// as `gents config pack starter --enable` turns one on: a fixture for a
    /// pack init installs but leaves off.
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub enabled_core_packs: Vec<String>,
    /// Inline subject fixtures layered on the Engineer so installed eval suite
    /// packs run self-contained without external `suite.json` paths.
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(
        feature = "typescript",
        ts(as = "Option<Vec<EvalSubjectFixture>>", optional = nullable)
    )]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub subject_fixtures: Vec<EvalSubjectFixture>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalFixtureDocument {
    pub collection: String,
    /// `$trial` values bind to the trial's DID at install; keys and other
    /// strings stay literal.
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub document: serde_json::Value,
    /// Agent slots granted native read access to this session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    pub session_readers: Vec<String>,
    /// Create this session as its selected Agent instead of the evaluator.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "typescript", ts(as = "Option<bool>", optional = nullable))]
    pub session_agent_owned: bool,
    /// Publish this request as its client, then expire it before trial execution.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "typescript", ts(as = "Option<bool>", optional = nullable))]
    pub expired_client_request: bool,
    /// The 0-based cluster node that holds this document; absent, every node
    /// does. A stage seed is written on its stage's node and takes none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub node: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalFixtureFile {
    /// Trial-workspace-relative; may not leave it.
    pub path: String,
    pub contents: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalFixtures {
    /// Pack-asset digests to materialize in the trial workspace.
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub assets: Vec<String>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(
        feature = "typescript",
        ts(as = "Option<Vec<EvalFixtureDocument>>", optional = nullable)
    )]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub documents: Vec<EvalFixtureDocument>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(
        feature = "typescript",
        ts(as = "Option<Vec<EvalFixtureFile>>", optional = nullable)
    )]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub files: Vec<EvalFixtureFile>,
    /// App-collection SDL to install in the trial before its documents.
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub schemas: Vec<String>,
    /// Authored SDL for signing stage seeds; the trial does not install it.
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub seed_schemas: Vec<String>,
}

fn default_weight() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalCheckRef {
    /// Builtin check registry name.
    pub check: String,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub params: serde_json::Value,
    pub tier: EvalTier,
    #[serde(default = "default_weight")]
    pub weight: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(tag = "kind", rename_all = "snake_case"))]
pub enum EvalCapture {
    Schema {
        name: String,
        collections: Vec<String>,
        /// The 0-based cluster node read; absent, the stage's node.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "typescript", ts(optional = nullable))]
        node: Option<u32>,
    },
    Documents {
        name: String,
        collection: String,
        #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
        filter: serde_json::Value,
        /// Empty reads every field.
        #[serde(default)]
        fields: Vec<String>,
        /// Adds `_signer` to each row: the DIDs behind the document's
        /// versions (`created`, `latest`, `writers`, `unsigned`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[cfg_attr(feature = "typescript", ts(as = "Option<bool>", optional = nullable))]
        signer: bool,
        /// Keeps only the rows this DID signed every version of. A DID, a
        /// `gents:agent-slot:` reference, `$evaluator` or a `$capture`
        /// reference.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "typescript", ts(type = "unknown", optional = nullable))]
        signed_by: Option<serde_json::Value>,
        /// The 0-based cluster node read; absent, the stage's node.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "typescript", ts(optional = nullable))]
        node: Option<u32>,
    },
    File {
        name: String,
        glob: String,
    },
    /// One row per trigger-fired request that came into being while the
    /// stage ran, whoever started it, with its session, state, final assistant
    /// message and tool results. Each selector given narrows the runs.
    Runs {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "typescript", ts(optional = nullable))]
        trigger_id: Option<String>,
        /// The collection the firing trigger watches.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "typescript", ts(optional = nullable))]
        source_collection: Option<String>,
        /// Only runs the stage's own seed document caused.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[cfg_attr(feature = "typescript", ts(as = "Option<bool>", optional = nullable))]
        of_seed: bool,
        /// The 0-based cluster node read; absent, the stage's node.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "typescript", ts(optional = nullable))]
        node: Option<u32>,
    },
}

impl EvalCapture {
    pub fn name(&self) -> &str {
        match self {
            Self::Documents { name, .. }
            | Self::File { name, .. }
            | Self::Schema { name, .. }
            | Self::Runs { name, .. } => name,
        }
    }

    /// The cluster node a capture names; a file capture reads the workspace
    /// every node shares and names none.
    pub fn node(&self) -> Option<u32> {
        match self {
            Self::Documents { node, .. } | Self::Schema { node, .. } | Self::Runs { node, .. } => {
                *node
            }
            Self::File { .. } => None,
        }
    }
}

const EVAL_STAGE_SCHEMA_JSON: &str = include_str!("../schemas/eval_stage.schema.json");
const EVAL_CAPTURE_SCHEMA_JSON: &str = include_str!("../schemas/eval_capture.schema.json");

#[cfg(feature = "schema-gen")]
pub fn live_prebaked_schemas() -> BTreeMap<String, serde_json::Value> {
    BTreeMap::from([
        (
            "eval_stage.schema.json".to_owned(),
            schemars::schema_for!(EvalStage).to_value(),
        ),
        (
            "eval_capture.schema.json".to_owned(),
            schemars::schema_for!(EvalCapture).to_value(),
        ),
    ])
}

/// The JSON Schema of one `EvalStage` field, as a case author writes it.
pub fn eval_stage_field_schema(field: &str) -> Option<serde_json::Value> {
    let schema: serde_json::Value = serde_json::from_str(EVAL_STAGE_SCHEMA_JSON)
        .expect("pre-baked eval_stage.schema.json is valid JSON");
    schema.get("properties")?.get(field).cloned()
}

/// The JSON Schema of one `EvalCapture` kind, as a case author writes it.
pub fn eval_capture_kind_schema(kind: &str) -> Option<serde_json::Value> {
    let schema: serde_json::Value = serde_json::from_str(EVAL_CAPTURE_SCHEMA_JSON)
        .expect("pre-baked eval_capture.schema.json is valid JSON");
    schema
        .get("oneOf")?
        .as_array()?
        .iter()
        .find(|variant| {
            variant
                .pointer("/properties/kind/const")
                .or_else(|| variant.pointer("/properties/kind/enum/0"))
                .and_then(serde_json::Value::as_str)
                == Some(kind)
        })
        .cloned()
}

fn expected(value: &bool) -> bool {
    *value
}

fn fire_expected() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalStage {
    pub stage_id: String,
    #[serde(default)]
    pub prompt: String,
    /// A document written instead of a prompt.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub seed: Option<EvalFixtureDocument>,
    /// For a seed stage: whether the automation under test must fire for the
    /// seed. `false` passes once the trial home is quiet with nothing fired
    /// for it, and fails if anything fires.
    #[serde(default = "fire_expected", skip_serializing_if = "expected")]
    #[cfg_attr(feature = "typescript", ts(as = "Option<bool>", optional = nullable))]
    pub expect_fire: bool,
    /// Opt-in wall-clock bound: when it expires the runner interrupts the
    /// request and the stage is graded `deadline`. Absent, the stage waits for
    /// the request's own terminal state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub deadline_secs: Option<u64>,
    /// Keep observing after the request ends, until the trial home is quiet;
    /// evidence then covers every later request of the session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "typescript", ts(as = "Option<bool>", optional = nullable))]
    pub settle: bool,
    /// The 0-based cluster node the stage runs on; absent, node 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub node: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub continuation: Option<EvalContinuation>,
    /// Append previous stage check feedback to this prompt.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "typescript", ts(as = "Option<bool>", optional = nullable))]
    pub review_previous: bool,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(
        feature = "typescript",
        ts(as = "Option<Vec<EvalCheckRef>>", optional = nullable)
    )]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub checks: Vec<EvalCheckRef>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(
        feature = "typescript",
        ts(as = "Option<Vec<EvalCapture>>", optional = nullable)
    )]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub capture: Vec<EvalCapture>,
}

/// Once a settling stage's home is quiet, sends `prompt` as a new user turn
/// and settles again, until the capture named `until` holds a row or `max`
/// prods have been sent. The number sent is stage evidence, never a failure.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalContinuation {
    pub prompt: String,
    pub max: u32,
    pub until: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalCase {
    pub case_id: String,
    pub split: EvalSplit,
    #[serde(default)]
    pub reducer: EvalReducer,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub fixtures: Option<EvalFixtures>,
    /// How many peered nodes the case runs on, 2 to 8; absent, one node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(range(min = 2, max = 8)))]
    pub nodes: Option<u32>,
    pub stages: Vec<EvalStage>,
    /// Per-collection row counts for a trial watcher; never graded.
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    #[cfg_attr(
        feature = "typescript",
        ts(as = "Option<BTreeMap<String, u64>>", optional = nullable)
    )]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub goal: BTreeMap<String, u64>,
}

/// A pack-carried eval definition; identity is `(definition_id,
/// comparability_version, desired_state_document_digest)`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct EvalDefinition {
    pub definition_id: String,
    pub node_did: String,
    /// Bumped on semantic change; runs never compare across values.
    pub comparability_version: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub title: Option<String>,
    pub subject: EvalSubject,
    /// Fixtures shared by every case; a case may add its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub fixtures: Option<EvalFixtures>,
    pub cases: Vec<EvalCase>,
    /// Written by the mutation owner; never part of the identity digest.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub updated_at: Option<String>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub tags: Vec<String>,
}

impl EvalDefinition {
    pub fn validate(&self) -> Result<()> {
        let id = &self.definition_id;
        ensure!(
            !id.trim().is_empty(),
            "eval definition requires a definition_id"
        );
        ensure!(
            self.comparability_version >= 1,
            "eval definition {id} comparability_version must be at least 1"
        );
        ensure!(
            !self.cases.is_empty(),
            "eval definition {id} requires at least one case"
        );
        validate_fixture_files(self.fixtures.as_ref(), &format!("eval definition {id}"))?;
        let mut core_packs = BTreeSet::new();
        for pack in &self.subject.core_packs {
            ensure!(
                !pack.trim().is_empty() && core_packs.insert(pack),
                "eval definition {id} subject core_packs must name distinct packs; {pack:?} is empty or repeated"
            );
        }
        let mut enabled = BTreeSet::new();
        for pack in &self.subject.enabled_core_packs {
            ensure!(
                core_packs.contains(pack) && enabled.insert(pack),
                "eval definition {id} subject enabled_core_packs must name distinct packs of its core_packs; {pack:?} is not one or is repeated"
            );
        }
        let mut fixture_names = BTreeSet::new();
        for fixture in &self.subject.subject_fixtures {
            ensure!(
                !fixture.name.trim().is_empty() && !fixture.why.trim().is_empty(),
                "eval definition {id} subject fixture {:?} needs a non-empty name and why",
                fixture.name
            );
            ensure!(
                fixture_names.insert(fixture.name.as_str()),
                "eval definition {id} has duplicate subject fixture {:?}",
                fixture.name
            );
            for key in fixture.documents.keys() {
                ensure!(
                    SUBJECT_FIXTURE_DOCUMENT_IDS
                        .iter()
                        .any(|(allowed, _)| *allowed == key.as_str()),
                    "eval definition {id} subject fixture {:?} has unsupported documents key {key:?}; expected one of {:?}",
                    fixture.name,
                    SUBJECT_FIXTURE_DOCUMENT_IDS
                        .iter()
                        .map(|(allowed, _)| *allowed)
                        .collect::<Vec<_>>()
                );
            }
            for part in fixture.engineer.keys() {
                ensure!(
                    matches!(part.as_str(), "context" | "tools"),
                    "eval definition {id} subject fixture {:?} engineer key {part:?} must be \"context\" or \"tools\"",
                    fixture.name
                );
            }
            ensure!(
                fixture.assets.is_empty(),
                "eval definition {id} inline subject fixture {:?} cannot declare external assets; inline fixtures must be self-contained",
                fixture.name
            );
        }
        let mut case_ids = BTreeSet::new();
        for case in &self.cases {
            let case_id = &case.case_id;
            ensure!(
                !case_id.trim().is_empty(),
                "eval definition {id} has a case with no case_id"
            );
            ensure!(
                case_ids.insert(case_id),
                "eval definition {id} has duplicate case_id {case_id}"
            );
            validate_fixture_files(
                case.fixtures.as_ref(),
                &format!("eval definition {id} case {case_id}"),
            )?;
            ensure!(
                !case.stages.is_empty(),
                "eval definition {id} case {case_id} requires at least one stage"
            );
            if let Some(problem) = case.topology_problems(self.fixtures.as_ref()).first() {
                bail!("eval definition {id} case {case_id}: {problem}");
            }
            ensure!(
                case.goal
                    .keys()
                    .all(|collection| !collection.trim().is_empty()),
                "eval definition {id} case {case_id} has a goal with an empty collection name"
            );
            let mut stage_ids = BTreeSet::new();
            let mut acceptance = 0usize;
            for (stage_index, stage) in case.stages.iter().enumerate() {
                let stage_id = &stage.stage_id;
                ensure!(
                    !stage_id.trim().is_empty(),
                    "eval definition {id} case {case_id} has a stage with no stage_id"
                );
                ensure!(
                    stage_ids.insert(stage_id),
                    "eval definition {id} case {case_id} has duplicate stage_id {stage_id}"
                );
                ensure!(
                    stage.deadline_secs != Some(0),
                    "eval definition {id} case {case_id} stage {stage_id} deadline_secs must be positive"
                );
                ensure!(
                    stage.seed.is_some() != !stage.prompt.trim().is_empty(),
                    "eval definition {id} case {case_id} stage {stage_id} needs exactly one of seed or prompt"
                );
                ensure!(
                    !stage.review_previous || (stage_index > 0 && stage.seed.is_none()
                        && !case.stages[stage_index - 1].checks.is_empty()),
                    "eval definition {id} case {case_id} stage {stage_id} review_previous requires a prompt and a preceding checked stage"
                );
                if let Some(seed) = &stage.seed {
                    ensure!(
                        !seed.collection.trim().is_empty(),
                        "eval definition {id} case {case_id} stage {stage_id} seed collection must be named"
                    );
                }
                ensure!(
                    stage.expect_fire
                        || (stage.seed.is_some()
                            && !stage.settle
                            && stage.continuation.is_none()
                            && !stage.checks.is_empty()),
                    "eval definition {id} case {case_id} stage {stage_id} expect_fire false needs a seed and a check, and takes no settle or continuation"
                );
                if let Some(continuation) = &stage.continuation {
                    ensure!(
                        stage.settle,
                        "eval definition {id} case {case_id} stage {stage_id} continuation requires settle"
                    );
                    ensure!(
                        !continuation.prompt.trim().is_empty() && continuation.max >= 1,
                        "eval definition {id} case {case_id} stage {stage_id} continuation needs a prompt and a max of at least 1"
                    );
                    ensure!(
                        stage.capture.iter().any(|capture| matches!(
                            capture,
                            EvalCapture::Documents { name, signed_by: None, .. } if name == &continuation.until
                        )),
                        "eval definition {id} case {case_id} stage {stage_id} continuation until {:?} must name a documents capture without signed_by",
                        continuation.until
                    );
                }
                let mut check_names = BTreeSet::new();
                for check in &stage.checks {
                    ensure!(
                        !check.check.trim().is_empty(),
                        "eval definition {id} case {case_id} stage {stage_id} has an empty check name"
                    );
                    ensure!(
                        check_names.insert(check.check.as_str()),
                        "eval definition {id} case {case_id} stage {stage_id} has duplicate check {}",
                        check.check
                    );
                    ensure!(
                        check.weight >= 1,
                        "eval definition {id} case {case_id} check {} weight must be at least 1",
                        check.check
                    );
                    if check.tier == EvalTier::Acceptance {
                        ensure!(
                            check.check != LLM_JUDGE_CHECK,
                            "eval definition {id} case {case_id}: {LLM_JUDGE_CHECK} is development-tier only"
                        );
                        acceptance += 1;
                    }
                }
                let mut capture_names = BTreeSet::new();
                for capture in &stage.capture {
                    let name = capture.name();
                    ensure!(
                        !name.trim().is_empty(),
                        "eval definition {id} case {case_id} stage {stage_id} has an empty capture name"
                    );
                    ensure!(
                        capture_names.insert(name),
                        "eval definition {id} case {case_id} stage {stage_id} has duplicate capture name {name}"
                    );
                    match capture {
                        EvalCapture::Schema { collections, .. } => {
                            ensure!(!collections.is_empty(), "schema capture {name} needs collection names");
                            let mut names = BTreeSet::new();
                            for collection in collections {
                                gents_store::graphql::validate_collection_identifier(collection)?;
                                ensure!(names.insert(collection), "schema capture {name} repeats {collection}");
                            }
                        },
                        EvalCapture::Documents { collection, .. } => ensure!(
                            !collection.trim().is_empty(),
                            "eval definition {id} case {case_id} stage {stage_id} capture {name} has an empty collection"
                        ),
                        EvalCapture::File { glob, .. } => ensure!(
                            !glob.trim().is_empty(),
                            "eval definition {id} case {case_id} stage {stage_id} capture {name} has an empty glob"
                        ),
                        EvalCapture::Runs {
                            trigger_id,
                            source_collection,
                            of_seed,
                            ..
                        } => {
                            ensure!(
                                trigger_id.as_deref().is_none_or(|trigger| !trigger.trim().is_empty()),
                                "eval definition {id} case {case_id} stage {stage_id} capture {name} has an empty trigger_id"
                            );
                            if let Some(collection) = source_collection {
                                gents_store::graphql::validate_collection_identifier(collection)?;
                            }
                            ensure!(
                                !of_seed || stage.seed.is_some(),
                                "eval definition {id} case {case_id} stage {stage_id} capture {name} of_seed needs a seed stage"
                            );
                        }
                    }
                }
            }
            ensure!(
                acceptance > 0,
                "eval definition {id} case {case_id} requires at least one acceptance-tier check"
            );
        }
        Ok(())
    }
}

fn validate_fixture_files(fixtures: Option<&EvalFixtures>, owner: &str) -> Result<()> {
    for file in fixtures.map_or(&[][..], |fixtures| &fixtures.files) {
        let path = &file.path;
        let path_ref = std::path::Path::new(path);
        ensure!(
            !path.is_empty()
                && path_ref.is_relative()
                && path_ref
                    .components()
                    .all(|component| matches!(component, std::path::Component::Normal(_))),
            "{owner} fixture file path {path:?} must be a relative path inside the trial workspace"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn definition() -> serde_json::Value {
        json!({
            "definition_id": "monitor-findings",
            "node_did": "did:key:owner",
            "comparability_version": 1,
            "subject": {"kind": "agent", "inference_slots": ["primary"]},
            "cases": [{
                "case_id": "disk-warning",
                "split": "validation",
                "stages": [{
                    "stage_id": "check",
                    "prompt": "Run the monitor.",
                    "checks": [
                        {"check": "tool_called", "params": {"tool": "defra_query"}, "tier": "acceptance"},
                        {"check": "llm_judge", "params": {"rubric": "clear"}, "tier": "development"}
                    ]
                }]
            }]
        })
    }

    fn parse(value: serde_json::Value) -> EvalDefinition {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_case_is_refused_when_it_names_a_node_it_does_not_run() {
        let refused = |edit: &dyn Fn(&mut serde_json::Value)| {
            let mut value = definition();
            edit(&mut value["cases"][0]);
            parse(value).validate().unwrap_err().to_string()
        };
        for (edit, problem) in [
            (
                (&|case: &mut serde_json::Value| case["nodes"] = json!(1)) as &dyn Fn(&mut _),
                "nodes is 1; a multi-node case declares 2 to 8 nodes",
            ),
            (
                &|case: &mut serde_json::Value| case["nodes"] = json!(9),
                "nodes is 9; a multi-node case declares 2 to 8 nodes",
            ),
            (
                &|case: &mut serde_json::Value| case["stages"][0]["node"] = json!(1),
                "stage check names node 1; the case runs 1 node(s)",
            ),
            (
                &|case: &mut serde_json::Value| {
                    case["nodes"] = json!(2);
                    case["stages"][0]["prompt"] = json!("Tell $node_2_did.");
                },
                "names node 2; the case runs 2 node(s)",
            ),
            (
                &|case: &mut serde_json::Value| {
                    case["nodes"] = json!(2);
                    case["stages"][0]["prompt"] = json!("");
                    case["stages"][0]["seed"] =
                        json!({"collection": "Note", "document": {}, "node": 1});
                },
                "a seed is written on its stage's node",
            ),
        ] {
            let refused = refused(edit);
            assert!(refused.contains(problem), "{problem}: {refused}");
        }
        let mut admitted = definition();
        admitted["cases"][0]["nodes"] = json!(2);
        admitted["cases"][0]["stages"][0]["node"] = json!(1);
        admitted["cases"][0]["stages"][0]["prompt"] = json!("Tell $node_0_did and $node_1_did.");
        parse(admitted).validate().unwrap();
    }

    /// `mint_recreate_identity` stamps a fresh `updated_at` so reinstalling a
    /// byte-identical pack gets a new docID; that nonce must never reach the
    /// identity digest.
    #[test]
    fn updated_at_is_carried_but_never_enters_the_identity_digest() {
        let digest = |updated_at: &str| {
            let mut value = definition();
            value["updated_at"] = updated_at.into();
            let parsed = parse(value);
            assert_eq!(parsed.updated_at.as_deref(), Some(updated_at));
            crate::desired_state_document_digest(&serde_json::to_value(&parsed).unwrap()).unwrap()
        };
        assert_eq!(
            digest("2026-01-01T00:00:00.000000000Z"),
            digest("2026-09-21T12:34:56.000000000Z")
        );
    }

    #[test]
    fn a_pack_config_carries_eval_definitions() {
        let pack: crate::PackConfig = serde_json::from_value(json!({
            "eval_definitions": [definition()]
        }))
        .unwrap();
        assert_eq!(pack.eval_definitions.len(), 1);
        let plan = crate::DesiredStateApplyPlan::from_pack_config(&pack).unwrap();
        assert!(plan
            .documents()
            .iter()
            .any(|document| document.collection
                == gents_store::collection::Collection::EvalDefinition));
    }

    #[test]
    fn a_documents_capture_opts_into_signers_and_older_captures_are_unchanged() {
        let older = json!({"kind": "documents", "name": "rows", "collection": "Part",
            "filter": {}, "fields": ["sku"]});
        let opted = json!({"kind": "documents", "name": "rows", "collection": "Part",
            "filter": {}, "fields": ["sku"], "signer": true,
            "signed_by": "gents:agent-slot:engineer"});
        for capture in [&older, &opted] {
            let parsed: EvalCapture = serde_json::from_value(capture.clone()).unwrap();
            assert_eq!(&serde_json::to_value(&parsed).unwrap(), capture);
        }

        let continued = |capture: &serde_json::Value| {
            let mut value = definition();
            let stage = &mut value["cases"][0]["stages"][0];
            stage["settle"] = json!(true);
            stage["continuation"] = json!({"prompt": "Go on.", "max": 1, "until": "rows"});
            stage["capture"] = json!([capture]);
            parse(value).validate()
        };
        continued(&older).unwrap();
        let refused = continued(&opted).unwrap_err().to_string();
        assert!(
            refused.contains("must name a documents capture without signed_by"),
            "{refused}"
        );
    }

    #[test]
    fn a_case_declares_its_nodes_and_what_each_stage_capture_and_fixture_targets() {
        let single = parse(definition());
        assert_eq!(
            (single.cases[0].nodes, single.cases[0].node_count()),
            (None, 1)
        );
        let written = serde_json::to_value(&single).unwrap();
        assert!(written["cases"][0].get("nodes").is_none());
        assert!(written["cases"][0]["stages"][0].get("node").is_none());

        let mut value = definition();
        let case = &mut value["cases"][0];
        case["nodes"] = json!(2);
        case["fixtures"] = json!({"documents": [
            {"collection": "Part", "document": {"sku": "a"}, "node": 1},
            {"collection": "Part", "document": {"sku": "b"}}
        ]});
        case["stages"][0]["node"] = json!(1);
        case["stages"][0]["capture"] = json!([
            {"kind": "documents", "name": "rows", "collection": "Part", "filter": {},
                "fields": [], "node": 0},
            {"kind": "schema", "name": "shape", "collections": ["Part"], "node": 1},
            {"kind": "runs", "name": "fired", "node": 1},
            {"kind": "file", "name": "notes", "glob": "*.md"}
        ]);
        let parsed = parse(value.clone());
        parsed.validate().unwrap();
        let case = &parsed.cases[0];
        assert_eq!((case.nodes, case.node_count()), (Some(2), 2));
        assert_eq!(case.stages[0].node, Some(1));
        assert_eq!(
            case.stages[0]
                .capture
                .iter()
                .map(EvalCapture::node)
                .collect::<Vec<_>>(),
            [Some(0), Some(1), Some(1), None]
        );
        let documents = &case.fixtures.as_ref().unwrap().documents;
        assert_eq!((documents[0].node, documents[1].node), (Some(1), None));
        assert_eq!(parse(serde_json::to_value(&parsed).unwrap()), parsed);

        let file_on_a_node = json!({"kind": "file", "name": "notes", "glob": "*.md", "node": 1});
        assert!(serde_json::from_value::<EvalCapture>(file_on_a_node).is_err());
    }

    #[test]
    fn committed_prebaked_schemas_match_live_schemars() {
        let dir = std::path::PathBuf::from(
            std::env::var_os("CARGO_MANIFEST_DIR").expect("runtime CARGO_MANIFEST_DIR"),
        )
        .join("schemas");
        let expected = live_prebaked_schemas();
        gents_protocol::prebaked_schema::assert_committed_schemas_match(&dir, &expected);
        assert_eq!(
            eval_stage_field_schema("expect_fire"),
            expected["eval_stage.schema.json"]
                .get("properties")
                .and_then(|p| p.get("expect_fire"))
                .cloned()
        );
        assert_eq!(
            eval_stage_field_schema("node"),
            expected["eval_stage.schema.json"]
                .get("properties")
                .and_then(|p| p.get("node"))
                .cloned()
        );
        for kind in ["documents", "schema", "runs"] {
            assert!(
                eval_capture_kind_schema(kind)
                    .is_some_and(|v| v.pointer("/properties/node").is_some()),
                "{kind}"
            );
        }
        assert!(eval_capture_kind_schema("file")
            .is_some_and(|v| v.pointer("/properties/node").is_none()));
        assert_eq!(
            eval_capture_kind_schema("documents").and_then(|v| v
                .pointer("/properties/kind/const")
                .or_else(|| v.pointer("/properties/kind/enum/0"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)),
            Some("documents".to_owned())
        );
    }
}
