use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use gents_documents::{EvalCapture, EvalCase, EvalDefinition, EvalFixtureDocument, EvalFixtures};
use gents_store::schema::catalog::is_runtime_collection;
use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::runner::executor::{Capture, FixtureDocument, TrialSpec};

/// One shared namespace key that cannot be used simultaneously by two trials
/// on the same server generation.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConflictKey {
    /// Non-runtime DefraDB collection or view name. Views share the DefraDB
    /// collection namespace with base collections, so both map here.
    AppCollection { name: String },
    /// Node-global identifier (e.g., `InferenceBackend` or `ToolServiceRegistry`).
    NodeGlobal { namespace: String, name: String },
}

/// Static conflict and policy-protection surface extracted from a frozen case
/// or trial spec without rewriting any collection or prompt names.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictSurface {
    pub app_collections: BTreeSet<String>,
    /// View name to optional source collection dependency. Both names are also
    /// inserted into [`Self::app_collections`].
    pub views: BTreeMap<String, Option<String>>,
    pub node_globals: BTreeSet<(String, String)>,
    /// App collections provably bound to a DefraDB `@policy` directive (in SDL
    /// or `schema_matches` policy expectations).
    pub policy_protected_collections: BTreeSet<String>,
    /// App collections explicitly seen without `@policy` or with `forbid_policy`.
    pub unprotected_collections: BTreeSet<String>,
}

impl ConflictSurface {
    pub fn record_app_collection(&mut self, name: &str) {
        let trimmed = name.trim();
        if !trimmed.is_empty() && !trimmed.starts_with('$') && !is_runtime_collection(trimmed) {
            self.app_collections.insert(trimmed.to_owned());
        }
    }

    pub fn record_view(&mut self, view_name: &str, source_collection: Option<&str>) {
        let view = view_name.trim();
        if view.is_empty() || view.starts_with('$') || is_runtime_collection(view) {
            return;
        }
        self.app_collections.insert(view.to_owned());
        let source = source_collection
            .map(str::trim)
            .filter(|name| {
                !name.is_empty() && !name.starts_with('$') && !is_runtime_collection(name)
            })
            .map(str::to_owned);
        if let Some(source_name) = &source {
            self.app_collections.insert(source_name.clone());
        }
        self.views
            .entry(view.to_owned())
            .and_modify(|existing| {
                if existing.is_none() {
                    *existing = source.clone();
                }
            })
            .or_insert(source);
    }

    pub fn record_node_global(&mut self, kind: &str, name: &str) {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            self.node_globals
                .insert((kind.to_owned(), trimmed.to_owned()));
        }
    }

    pub fn keys(&self) -> BTreeSet<ConflictKey> {
        let mut keys = BTreeSet::new();
        for name in &self.app_collections {
            keys.insert(ConflictKey::AppCollection { name: name.clone() });
        }
        for (namespace, name) in &self.node_globals {
            keys.insert(ConflictKey::NodeGlobal {
                namespace: namespace.clone(),
                name: name.clone(),
            });
        }
        keys
    }

    pub fn conflicts_with(&self, other: &Self) -> bool {
        !self.app_collections.is_disjoint(&other.app_collections)
            || !self.node_globals.is_disjoint(&other.node_globals)
    }
}

/// One attempt scheduled by the deterministic conflict-graph wave allocator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaveAttempt {
    pub attempt_id: String,
    pub case_id: String,
    pub conflicts: ConflictSurface,
    pub core_packs: Vec<String>,
    pub enabled_core_packs: Vec<String>,
    /// Server-level compatibility key covering shared server parameters beyond
    /// `core_packs`/`enabled_core_packs` (such as canonical shared
    /// `InferenceBackend` config). Attempts with different keys never share a
    /// wave server generation.
    pub compatibility_key: String,
    /// Estimated number of concurrent agents this trial activates on its shared
    /// wave server (subject pack agents + static fixture `Agent` documents).
    /// Values of `0` are normalized to `1` by the wave allocator.
    pub agent_weight: usize,
}

impl Default for WaveAttempt {
    fn default() -> Self {
        Self {
            attempt_id: String::new(),
            case_id: String::new(),
            conflicts: ConflictSurface::default(),
            core_packs: Vec::new(),
            enabled_core_packs: Vec::new(),
            compatibility_key: String::new(),
            agent_weight: 1,
        }
    }
}

/// Per-wave packing density caps combining co-tenant count and total static
/// agent weight across co-tenants sharing one server generation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WaveDensityBudget {
    /// Optional cap on co-tenant count per wave (values of `0` clamp to `1`).
    pub max_tenants: Option<usize>,
    /// Optional cap on total `agent_weight` summed across co-tenants in a wave
    /// (values of `0` clamp to `1`). A single attempt whose `agent_weight`
    /// exceeds `max_agents` is still scheduled alone in its own 1-tenant wave.
    pub max_agents: Option<usize>,
}

/// One conflict-free wave of attempts eligible to share a single server generation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wave {
    pub wave_index: usize,
    pub wave_id: String,
    pub attempt_ids: Vec<String>,
    pub reserved_keys: BTreeSet<ConflictKey>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub core_packs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enabled_core_packs: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub compatibility_key: String,
}

/// Computes a deterministic, secret-free server compatibility key for a shared
/// node-level `InferenceBackend` document (ignoring `node_did`, which the wave
/// provisioner rebinds to the wave node's DID, and ignoring JSON key order).
pub fn canonical_backend_compatibility_key(backend: &Value) -> String {
    let mut normalized = backend.clone();
    if let Some(obj) = normalized.as_object_mut() {
        obj.remove("node_did");
    }
    let canonical = canonical_json(normalized);
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    format!(
        "backend:sha256:{}",
        gents_protocol::digest::sha256_hex(bytes)
    )
}

fn canonical_json(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().collect();
            entries.sort_by(|(left, _), (right, _)| left.cmp(right));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key, canonical_json(value)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonical_json).collect()),
        other => other,
    }
}

/// Normalizes `(core_packs, enabled_core_packs)` to canonical starter coordinates
/// (preserving unknown spellings verbatim) in deterministic sorted order.
pub fn canonical_core_pack_profile(
    core_packs: &[String],
    enabled_core_packs: &[String],
) -> (Vec<String>, Vec<String>) {
    let bundle = gents_pack::pack::core_packs::StarterBundle::embedded();
    let normalize = |items: &[String]| -> Vec<String> {
        items
            .iter()
            .map(|coord| {
                bundle
                    .by_coordinate(coord)
                    .map(|pack| pack.coordinate.to_owned())
                    .unwrap_or_else(|| coord.trim().to_owned())
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    (normalize(core_packs), normalize(enabled_core_packs))
}

/// Complete conflict-free wave partition of a set of pooled attempts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WavePlan {
    pub waves: Vec<Wave>,
    pub wave_count: usize,
}

/// Partition `attempts` into deterministic conflict-free waves using
/// largest-degree-first greedy graph coloring (ties broken by heavier
/// `agent_weight`, then canonical `attempt_id`).
pub fn allocate_waves(attempts: &[WaveAttempt]) -> WavePlan {
    allocate_waves_with_budget(attempts, WaveDensityBudget::default())
}

/// Variant of [`allocate_waves`] that also caps each wave at `max_wave_size`
/// attempts when `Some(cap)` is given (a cap of `0` is clamped to `1`).
pub fn allocate_waves_with_cap(attempts: &[WaveAttempt], max_wave_size: Option<usize>) -> WavePlan {
    allocate_waves_with_budget(
        attempts,
        WaveDensityBudget {
            max_tenants: max_wave_size,
            max_agents: None,
        },
    )
}

/// Variant of [`allocate_waves`] enforcing both an optional co-tenant count cap
/// (`budget.max_tenants`) and an optional per-wave summed `agent_weight` cap
/// (`budget.max_agents`).
///
/// Attempts are partitioned deterministically by canonical
/// `(core_packs, enabled_core_packs, compatibility_key)` first so waves with
/// incompatible server-level profiles never mix on the same server generation.
/// A single attempt whose `agent_weight` exceeds `budget.max_agents` is still
/// scheduled alone in its own 1-tenant wave so no attempt is ever unschedulable.
pub fn allocate_waves_with_budget(attempts: &[WaveAttempt], budget: WaveDensityBudget) -> WavePlan {
    if attempts.is_empty() {
        return WavePlan::default();
    }
    let tenant_cap = budget.max_tenants.map(|limit| limit.max(1));
    let agent_cap = budget.max_agents.map(|limit| limit.max(1));

    type WaveProfileKey<'a> = (Vec<String>, Vec<String>, &'a str);
    let mut groups: BTreeMap<WaveProfileKey<'_>, Vec<&WaveAttempt>> = BTreeMap::new();
    for attempt in attempts {
        let (core_packs, enabled_core_packs) =
            canonical_core_pack_profile(&attempt.core_packs, &attempt.enabled_core_packs);
        groups
            .entry((
                core_packs,
                enabled_core_packs,
                attempt.compatibility_key.as_str(),
            ))
            .or_default()
            .push(attempt);
    }

    let mut waves: Vec<Wave> = Vec::new();
    let mut wave_agents: Vec<usize> = Vec::new();
    for ((core_packs, enabled_core_packs, compatibility_key), group) in groups {
        let attempt_keys: Vec<BTreeSet<ConflictKey>> = group
            .iter()
            .map(|attempt| attempt.conflicts.keys())
            .collect();
        let weights: Vec<usize> = group
            .iter()
            .map(|attempt| attempt.agent_weight.max(1))
            .collect();

        let mut inverted: RapidHashMap<&ConflictKey, Vec<usize>> = RapidHashMap::new();
        for (index, keys) in attempt_keys.iter().enumerate() {
            for key in keys {
                inverted.entry(key).or_default().push(index);
            }
        }

        let mut degrees = vec![0usize; group.len()];
        for (index, keys) in attempt_keys.iter().enumerate() {
            let mut neighbors: RapidHashSet<usize> = RapidHashSet::new();
            for key in keys {
                if let Some(sharers) = inverted.get(key) {
                    for &other in sharers {
                        if other != index {
                            neighbors.insert(other);
                        }
                    }
                }
            }
            degrees[index] = neighbors.len();
        }

        let mut order: Vec<usize> = (0..group.len()).collect();
        order.sort_by(|&left, &right| {
            (
                Reverse(degrees[left]),
                Reverse(weights[left]),
                group[left].attempt_id.as_str(),
            )
                .cmp(&(
                    Reverse(degrees[right]),
                    Reverse(weights[right]),
                    group[right].attempt_id.as_str(),
                ))
        });

        let group_start = waves.len();
        for index in order {
            let keys = &attempt_keys[index];
            let weight = weights[index];
            let attempt_id = &group[index].attempt_id;
            let chosen = waves[group_start..]
                .iter_mut()
                .zip(wave_agents[group_start..].iter_mut())
                .find(|(wave, used_agents)| {
                    tenant_cap.is_none_or(|limit| wave.attempt_ids.len() < limit)
                        && agent_cap.is_none_or(|limit| {
                            used_agents
                                .checked_add(weight)
                                .is_some_and(|total| total <= limit)
                        })
                        && wave.reserved_keys.is_disjoint(keys)
                });
            if let Some((wave, used_agents)) = chosen {
                wave.attempt_ids.push(attempt_id.clone());
                wave.reserved_keys.extend(keys.iter().cloned());
                *used_agents = used_agents.saturating_add(weight);
            } else {
                let wave_index = waves.len();
                waves.push(Wave {
                    wave_index,
                    wave_id: format!("wave-{wave_index:03}"),
                    attempt_ids: vec![attempt_id.clone()],
                    reserved_keys: keys.clone(),
                    core_packs: core_packs.clone(),
                    enabled_core_packs: enabled_core_packs.clone(),
                    compatibility_key: compatibility_key.to_owned(),
                });
                wave_agents.push(weight);
            }
        }
    }

    for wave in &mut waves {
        wave.attempt_ids.sort();
    }
    let wave_count = waves.len();
    WavePlan { waves, wave_count }
}

/// Computes the static agent weight for a case:
/// - `subject_agent_count` is the total number of agents declared by the
///   subject pack (including its base Engineer; `0` defaults to `1`).
/// - Distinct fixture `Agent` documents declared on the definition, case, or
///   stage seeds are added on top (excluding `gents:agent-slot:` references to
///   already-counted subject pack agents).
/// - The result is at least the highest `Agent` row minimum reported by
///   [`crate::runner::goal::case_goal`] (assumed to include the base agent).
pub fn estimate_case_agent_weight(
    definition: &EvalDefinition,
    case: &EvalCase,
    subject_agent_count: usize,
    fallback_captures: &[Capture],
) -> usize {
    let base_agents = subject_agent_count.max(1);
    let mut named_fixture_agents: RapidHashSet<(&str, &str)> = RapidHashSet::new();
    let mut unnamed_fixture_agents = 0usize;

    let docs = [definition.fixtures.as_ref(), case.fixtures.as_ref()]
        .into_iter()
        .flatten()
        .flat_map(|fixtures| fixtures.documents.iter())
        .chain(case.stages.iter().filter_map(|stage| stage.seed.as_ref()));

    for doc in docs {
        if doc.collection != "Agent" {
            continue;
        }
        let key = ["agent_did", "id"].into_iter().find_map(|field| {
            doc.document
                .get(field)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(|id| (field, id))
        });
        match key {
            Some(("agent_did", id))
                if id.starts_with(gents_pack::pack::AGENT_SLOT_REFERENCE_PREFIX) => {}
            Some(key) => {
                named_fixture_agents.insert(key);
            }
            None => {
                unnamed_fixture_agents = unnamed_fixture_agents.saturating_add(1);
            }
        }
    }

    let static_agents = base_agents
        .saturating_add(named_fixture_agents.len())
        .saturating_add(unnamed_fixture_agents);
    let goal_agents = crate::runner::goal::case_goal(case, fallback_captures)
        .into_iter()
        .filter(|entry| entry.collection == "Agent")
        .filter_map(|entry| usize::try_from(entry.min).ok())
        .max()
        .unwrap_or(0);
    static_agents.max(goal_agents).max(1)
}

/// Extracts static app collections, views (with source dependencies),
/// node-global identifiers, and `@policy` protection status from a frozen
/// definition + case + optional pack SDLs.
pub fn extract_conflict_surface(
    definition: &EvalDefinition,
    case: &EvalCase,
    pack_schemas: &[String],
) -> ConflictSurface {
    let mut surface = ConflictSurface::default();
    let known = runtime_collection_ids();

    for sdl in pack_schemas {
        inspect_sdl(sdl, &known, &mut surface);
    }
    for fixtures in [definition.fixtures.as_ref(), case.fixtures.as_ref()]
        .into_iter()
        .flatten()
    {
        inspect_eval_fixtures(fixtures, &known, &mut surface);
    }
    for stage in &case.stages {
        if let Some(seed) = &stage.seed {
            inspect_fixture_document(&seed.collection, &seed.document, &mut surface);
        }
        for capture in &stage.capture {
            match capture {
                EvalCapture::Schema { collections, .. } => {
                    for collection in collections {
                        surface.record_app_collection(collection);
                    }
                }
                EvalCapture::Documents { collection, .. } => {
                    surface.record_app_collection(collection);
                }
                EvalCapture::Runs {
                    source_collection: Some(collection),
                    ..
                } => {
                    surface.record_app_collection(collection);
                }
                EvalCapture::File { .. } | EvalCapture::Runs { .. } => {}
            }
        }
        for check in &stage.checks {
            if check.check == "schema_matches" {
                inspect_schema_matches_params(&check.params, &known, &mut surface);
            }
        }
    }
    for collection in case.goal.keys() {
        surface.record_app_collection(collection);
    }
    surface
}

/// Extracts static conflict surface directly from a materialized [`TrialSpec`].
pub fn extract_conflict_surface_from_spec(
    spec: &TrialSpec,
    pack_schemas: &[String],
) -> ConflictSurface {
    let mut surface = ConflictSurface::default();
    let known = runtime_collection_ids();

    for sdl in pack_schemas
        .iter()
        .chain(&spec.fixtures.schemas)
        .chain(&spec.fixtures.seed_schemas)
    {
        inspect_sdl(sdl, &known, &mut surface);
    }
    for doc in &spec.fixtures.documents {
        inspect_spec_document(doc, &mut surface);
    }
    for stage in &spec.stages {
        if let Some(seed) = &stage.seed {
            inspect_spec_document(seed, &mut surface);
        }
        for capture in &stage.captures {
            match capture {
                Capture::Schema { collections, .. } => {
                    for collection in collections {
                        surface.record_app_collection(collection);
                    }
                }
                Capture::Documents { collection, .. } => {
                    surface.record_app_collection(collection);
                }
                Capture::Runs {
                    source_collection: Some(collection),
                    ..
                } => {
                    surface.record_app_collection(collection);
                }
                Capture::File { .. } | Capture::Runs { .. } => {}
            }
        }
    }
    surface
}

fn inspect_eval_fixtures(
    fixtures: &EvalFixtures,
    known: &RapidHashMap<String, String>,
    surface: &mut ConflictSurface,
) {
    for sdl in fixtures.schemas.iter().chain(&fixtures.seed_schemas) {
        inspect_sdl(sdl, known, surface);
    }
    for doc in &fixtures.documents {
        inspect_eval_document(doc, surface);
    }
}

fn inspect_eval_document(doc: &EvalFixtureDocument, surface: &mut ConflictSurface) {
    inspect_fixture_document(&doc.collection, &doc.document, surface);
}

fn inspect_spec_document(doc: &FixtureDocument, surface: &mut ConflictSurface) {
    inspect_fixture_document(&doc.collection, &doc.document, surface);
}

fn inspect_fixture_document(collection: &str, document: &Value, surface: &mut ConflictSurface) {
    surface.record_app_collection(collection);
    match collection {
        "EventSource" => {
            if let Some(source) = document.get("source_collection").and_then(Value::as_str) {
                surface.record_app_collection(source);
            }
        }
        "DatastoreToolSurface" => {
            if let Some(single) = document.get("collection").and_then(Value::as_str) {
                surface.record_app_collection(single);
            }
            if let Some(list) = document.get("collections").and_then(Value::as_array) {
                for entry in list.iter().filter_map(Value::as_str) {
                    surface.record_app_collection(entry);
                }
            }
        }
        "Tools" => {
            if let Some(datastore) = document.get("datastore").and_then(Value::as_object) {
                for key in ["defra_query_collections", "write_collections"] {
                    if let Some(list) = datastore.get(key).and_then(Value::as_array) {
                        for entry in list.iter().filter_map(Value::as_str) {
                            surface.record_app_collection(entry);
                        }
                    }
                }
            }
        }
        "InferenceBackend" | "InferenceBackendMetadata" => {
            if let Some(id) = document.get("backend_id").and_then(Value::as_str) {
                surface.record_node_global("inference_backend", id);
            }
        }
        "ToolServiceRegistry" => {
            if let Some(id) = document
                .get("service_id")
                .or_else(|| document.get("name"))
                .and_then(Value::as_str)
            {
                surface.record_node_global("tool_service_registry", id);
            }
        }
        "PackInstallation" => {
            if let Some(coord) = document
                .get("coordinate")
                .or_else(|| document.get("pack_name"))
                .and_then(Value::as_str)
            {
                surface.record_node_global("pack_installation", coord);
            }
        }
        _ => {}
    }
}

fn inspect_schema_matches_params(
    params: &Value,
    known: &RapidHashMap<String, String>,
    surface: &mut ConflictSurface,
) {
    let mut explicitly_policied = BTreeSet::new();
    if let Some(policies) = params.get("policy").and_then(Value::as_object) {
        for name in policies.keys() {
            surface.record_app_collection(name);
            if !is_runtime_collection(name) {
                explicitly_policied.insert(name.clone());
                surface.policy_protected_collections.insert(name.clone());
            }
        }
    }
    if let Some(sdl) = params.get("sdl").and_then(Value::as_str) {
        let mut parsed_surface = ConflictSurface::default();
        inspect_sdl(sdl, known, &mut parsed_surface);
        for name in parsed_surface.app_collections {
            surface.record_app_collection(&name);
        }
        for (view, source) in parsed_surface.views {
            surface.record_view(&view, source.as_deref());
        }
        for name in parsed_surface.policy_protected_collections {
            surface.policy_protected_collections.insert(name);
        }
        for name in parsed_surface.unprotected_collections {
            if !explicitly_policied.contains(&name) {
                surface.unprotected_collections.insert(name);
            }
        }
    }
    if let Some(views) = params.get("view").and_then(Value::as_object) {
        for (view_name, spec) in views {
            let source = spec.get("source_collection").and_then(Value::as_str);
            surface.record_view(view_name, source);
            if spec.get("forbid_policy").and_then(Value::as_bool) == Some(true)
                && !is_runtime_collection(view_name)
            {
                surface.unprotected_collections.insert(view_name.clone());
            }
        }
    }
    if let Some(migrations) = params.get("migration").and_then(Value::as_object) {
        for name in migrations.keys() {
            surface.record_app_collection(name);
        }
    }
}

fn runtime_collection_ids() -> RapidHashMap<String, String> {
    query::parse_sdl(&gents_protocol::schemas::ALL.join("\n"))
        .unwrap_or_default()
        .into_iter()
        .map(|schema| (schema.name.clone(), schema.collection_id))
        .collect()
}

fn inspect_sdl(sdl: &str, known: &RapidHashMap<String, String>, surface: &mut ConflictSurface) {
    if let Ok(collections) = query::parse_sdl_with_known_collections(sdl, known.clone()) {
        for col in collections {
            if is_runtime_collection(&col.name) {
                continue;
            }
            let has_policy = col.policy.is_some() || col.policy_cid.is_some();
            if has_policy {
                surface
                    .policy_protected_collections
                    .insert(col.name.clone());
            } else {
                surface.unprotected_collections.insert(col.name.clone());
            }
            if let Some(source) = col.query.as_ref().or(col.downsample_source.as_ref()) {
                let source_name = serde_json::to_value(source).ok().and_then(|value| {
                    value
                        .get("Query")
                        .and_then(|q| q.get("Name"))
                        .and_then(Value::as_str)
                        .or_else(|| {
                            value
                                .get("QuerySource")
                                .and_then(|s| s.get("Name").or(Some(s)))
                                .and_then(Value::as_str)
                        })
                        .map(str::to_owned)
                });
                surface.record_view(&col.name, source_name.as_deref());
            } else {
                surface.record_app_collection(&col.name);
            }
            for field in &col.fields {
                if field.kind.is_relation() {
                    let target = field.kind.graphql_type_name();
                    let target = target.trim_matches(|ch| matches!(ch, '[' | ']' | '!'));
                    if !target.is_empty() && target != col.name {
                        surface.record_app_collection(target);
                    }
                }
            }
        }
        return;
    }

    // Fallback for view/directive SDL syntax not handled by `parse_sdl`: scan
    // top-level `type <Name>` declarations so no collection name is missed.
    for line in sdl.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("type ") else {
            continue;
        };
        let name: String = rest
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
            .collect();
        if name.is_empty() || is_runtime_collection(&name) {
            continue;
        }
        surface.record_app_collection(&name);
        if trimmed.contains("@policy") {
            surface.policy_protected_collections.insert(name);
        } else {
            surface.unprotected_collections.insert(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn definition_with_cases(cases: Vec<Value>) -> EvalDefinition {
        serde_json::from_value(json!({
            "definition_id": "wave-test-def",
            "node_did": "did:key:owner",
            "comparability_version": 1,
            "subject": { "kind": "agent", "inference_slots": ["primary"] },
            "cases": cases
        }))
        .unwrap()
    }

    fn simple_case(
        case_id: &str,
        schema_sdl: Option<&str>,
        captures: Value,
        checks: Value,
    ) -> Value {
        let mut case = json!({
            "case_id": case_id,
            "split": "train",
            "stages": [{
                "stage_id": "s1",
                "prompt": format!("Work on {case_id}"),
                "capture": captures,
                "checks": checks
            }]
        });
        if let Some(sdl) = schema_sdl {
            case["fixtures"] = json!({ "schemas": [sdl] });
        }
        case
    }

    #[test]
    fn allocator_is_deterministic_across_input_permutations() {
        let make = |id: &str, cols: &[&str]| {
            let mut conflicts = ConflictSurface::default();
            for col in cols {
                conflicts.record_app_collection(col);
            }
            WaveAttempt {
                attempt_id: id.to_owned(),
                case_id: id.to_owned(),
                conflicts,
                ..Default::default()
            }
        };

        let forward = vec![
            make("a", &["Order", "Invoice"]),
            make("b", &["Order", "Customer"]),
            make("c", &["Invoice", "Shipment"]),
            make("d", &["Customer", "Shipment"]),
            make("e", &["Ticket"]),
            make("f", &[]),
        ];
        let mut reversed = forward.clone();
        reversed.reverse();
        let rotated = vec![
            forward[3].clone(),
            forward[5].clone(),
            forward[0].clone(),
            forward[4].clone(),
            forward[2].clone(),
            forward[1].clone(),
        ];

        let plan_fwd = allocate_waves(&forward);
        let plan_rev = allocate_waves(&reversed);
        let plan_rot = allocate_waves(&rotated);

        assert_eq!(plan_fwd, plan_rev);
        assert_eq!(plan_fwd, plan_rot);
        assert_eq!(plan_fwd.wave_count, 2);

        // Verify full coverage and pairwise disjointness inside every wave.
        let mut seen = BTreeSet::new();
        for wave in &plan_fwd.waves {
            let mut used_keys = BTreeSet::new();
            for id in &wave.attempt_ids {
                assert!(seen.insert(id.clone()), "duplicate attempt {id}");
                let attempt = forward.iter().find(|a| &a.attempt_id == id).unwrap();
                for key in attempt.conflicts.keys() {
                    assert!(
                        used_keys.insert(key.clone()),
                        "conflicting key {key:?} in wave {}",
                        wave.wave_id
                    );
                }
            }
        }
        assert_eq!(seen.len(), forward.len());
    }

    #[test]
    fn repetitions_of_same_case_separate_into_distinct_waves() {
        let mut surface = ConflictSurface::default();
        surface.record_app_collection("Order");

        let attempts = vec![
            WaveAttempt {
                attempt_id: "case-1#t0".to_owned(),
                case_id: "case-1".to_owned(),
                conflicts: surface.clone(),
                ..Default::default()
            },
            WaveAttempt {
                attempt_id: "case-1#t1".to_owned(),
                case_id: "case-1".to_owned(),
                conflicts: surface.clone(),
                ..Default::default()
            },
            WaveAttempt {
                attempt_id: "case-1#t2".to_owned(),
                case_id: "case-1".to_owned(),
                conflicts: surface,
                ..Default::default()
            },
        ];

        let plan = allocate_waves(&attempts);
        assert_eq!(plan.wave_count, 3);
        assert_eq!(plan.waves.len(), 3);
        for wave in &plan.waves {
            assert_eq!(wave.attempt_ids.len(), 1);
        }
    }

    #[test]
    fn view_dependency_creates_conflict_with_source_collection() {
        let def = definition_with_cases(vec![
            simple_case(
                "orders-case",
                Some("type Order { total: Int }"),
                json!([]),
                json!([{
                    "check": "final_message_matches",
                    "tier": "acceptance",
                    "params": { "contains": ["ok"] }
                }]),
            ),
            simple_case(
                "summary-view-case",
                None,
                json!([{ "kind": "schema", "name": "schema", "collections": ["OrderSummary"] }]),
                json!([{
                    "check": "schema_matches",
                    "tier": "acceptance",
                    "params": {
                        "name": "schema",
                        "sdl": "type OrderSummary { total: Int }",
                        "view": {
                            "OrderSummary": {
                                "materialized": false,
                                "source_collection": "Order"
                            }
                        }
                    }
                }]),
            ),
        ]);

        let s0 = extract_conflict_surface(&def, &def.cases[0], &[]);
        let s1 = extract_conflict_surface(&def, &def.cases[1], &[]);

        assert!(s0.app_collections.contains("Order"));
        assert!(s1.app_collections.contains("OrderSummary"));
        assert!(
            s1.app_collections.contains("Order"),
            "view dependency on Order must enter conflict surface: {s1:?}"
        );
        assert_eq!(
            s1.views.get("OrderSummary"),
            Some(&Some("Order".to_owned()))
        );
        assert!(s0.conflicts_with(&s1));

        let plan = allocate_waves(&[
            WaveAttempt {
                attempt_id: "orders-case#0".to_owned(),
                case_id: "orders-case".to_owned(),
                conflicts: s0,
                ..Default::default()
            },
            WaveAttempt {
                attempt_id: "summary-view-case#0".to_owned(),
                case_id: "summary-view-case".to_owned(),
                conflicts: s1,
                ..Default::default()
            },
        ]);
        assert_eq!(plan.wave_count, 2);
    }

    #[test]
    fn zero_collection_cases_share_one_wave_and_respect_wave_cap() {
        let attempts: Vec<WaveAttempt> = (0..5)
            .map(|i| WaveAttempt {
                attempt_id: format!("pure-{i}"),
                case_id: format!("pure-{i}"),
                conflicts: ConflictSurface::default(),
                ..Default::default()
            })
            .collect();

        let uncapped = allocate_waves(&attempts);
        assert_eq!(uncapped.wave_count, 1);
        assert_eq!(uncapped.waves[0].attempt_ids.len(), 5);

        let capped = allocate_waves_with_cap(&attempts, Some(2));
        assert_eq!(capped.wave_count, 3);
        assert_eq!(capped.waves[0].attempt_ids.len(), 2);
        assert_eq!(capped.waves[1].attempt_ids.len(), 2);
        assert_eq!(capped.waves[2].attempt_ids.len(), 1);
    }

    #[test]
    fn runtime_collections_are_excluded_from_app_collection_conflicts() {
        let def = definition_with_cases(vec![simple_case(
            "config-only",
            None,
            json!([{
                "kind": "documents",
                "name": "agents",
                "collection": "Agent",
                "filter": {},
                "fields": ["agent_did"]
            }]),
            json!([{
                "check": "captured_rows_count",
                "tier": "acceptance",
                "params": { "name": "agents", "min": 1 }
            }]),
        )]);
        let surface = extract_conflict_surface(&def, &def.cases[0], &[]);
        assert!(
            surface.app_collections.is_empty(),
            "runtime collection Agent must not cause app-collection conflicts: {surface:?}"
        );
    }

    #[test]
    fn distinct_core_pack_profiles_partition_into_separate_deterministic_waves() {
        let make = |id: &str, core: &[&str], enabled: &[&str]| WaveAttempt {
            attempt_id: id.to_owned(),
            case_id: id.to_owned(),
            conflicts: ConflictSurface::default(),
            core_packs: core.iter().map(|s| (*s).to_owned()).collect(),
            enabled_core_packs: enabled.iter().map(|s| (*s).to_owned()).collect(),
            compatibility_key: String::new(),
            agent_weight: 1,
        };

        let attempts = vec![
            make("a1", &["gents/script", "gents/pack_builder"], &[]),
            make("b1", &["gents/pack_builder"], &[]),
            make("a2", &["pack_builder", "script"], &[]),
            make("c1", &["gents/script"], &[]),
            make("c2", &["gents/script"], &["gents/script"]),
        ];
        let mut reversed = attempts.clone();
        reversed.reverse();

        let fwd = allocate_waves(&attempts);
        let rev = allocate_waves(&reversed);
        assert_eq!(fwd, rev);
        assert_eq!(fwd.wave_count, 4);
        let shared = fwd
            .waves
            .iter()
            .find(|w| w.attempt_ids.contains(&"a1".to_owned()))
            .unwrap();
        assert_eq!(shared.attempt_ids, vec!["a1", "a2"]);
        assert_eq!(
            shared.core_packs,
            vec!["gents/pack_builder", "gents/script"]
        );
        assert!(shared.enabled_core_packs.is_empty());
        let c1_wave = fwd
            .waves
            .iter()
            .find(|w| w.attempt_ids.contains(&"c1".to_owned()))
            .unwrap();
        let c2_wave = fwd
            .waves
            .iter()
            .find(|w| w.attempt_ids.contains(&"c2".to_owned()))
            .unwrap();
        assert_ne!(
            c1_wave.wave_id, c2_wave.wave_id,
            "identical core_packs with differing enabled_core_packs must separate into distinct waves"
        );
    }

    #[test]
    fn cross_suite_packing_combines_compatible_suites_separates_incompatible_profiles_and_splits_repeats(
    ) {
        let backend_a_node1 = json!({
            "node_did": "did:key:node-1",
            "backend_id": "vllm",
            "endpoint": "http://127.0.0.1:8000/v1",
            "provider_kind": "OpenAiCompatible"
        });
        let backend_a_node2_reordered = json!({
            "provider_kind": "OpenAiCompatible",
            "endpoint": "http://127.0.0.1:8000/v1",
            "backend_id": "vllm",
            "node_did": "did:key:node-2"
        });
        let backend_b_same_id_diff_endpoint = json!({
            "node_did": "did:key:node-1",
            "backend_id": "vllm",
            "endpoint": "http://127.0.0.1:9000/v1",
            "provider_kind": "OpenAiCompatible"
        });

        let key_a1 = canonical_backend_compatibility_key(&backend_a_node1);
        let key_a2 = canonical_backend_compatibility_key(&backend_a_node2_reordered);
        let key_b = canonical_backend_compatibility_key(&backend_b_same_id_diff_endpoint);
        assert_eq!(
            key_a1, key_a2,
            "node_did and JSON key ordering must not split compatible backends"
        );
        assert_ne!(
            key_a1, key_b,
            "distinct InferenceBackend configs with the same backend_id must have distinct keys"
        );

        let mut order_surface = ConflictSurface::default();
        order_surface.record_app_collection("Order");
        let mut invoice_surface = ConflictSurface::default();
        invoice_surface.record_app_collection("Invoice");

        let attempts = vec![
            // Suite 1 repeat 0 and repeat 1 both touch Order -> must split into 2 waves.
            WaveAttempt {
                attempt_id: "suite1-order#0".to_owned(),
                case_id: "order".to_owned(),
                conflicts: order_surface.clone(),
                compatibility_key: key_a1.clone(),
                ..Default::default()
            },
            WaveAttempt {
                attempt_id: "suite1-order#1".to_owned(),
                case_id: "order".to_owned(),
                conflicts: order_surface,
                compatibility_key: key_a1.clone(),
                ..Default::default()
            },
            // Suite 2 touches disjoint Invoice on compatible backend -> packs with suite1 wave!
            WaveAttempt {
                attempt_id: "suite2-invoice#0".to_owned(),
                case_id: "invoice".to_owned(),
                conflicts: invoice_surface,
                compatibility_key: key_a2.clone(),
                ..Default::default()
            },
            // Suite 3 is zero-collection on compatible backend -> packs with suite1 wave!
            WaveAttempt {
                attempt_id: "suite3-policy#0".to_owned(),
                case_id: "policy".to_owned(),
                conflicts: ConflictSurface::default(),
                compatibility_key: key_a2,
                ..Default::default()
            },
            // Suite 4 uses incompatible backend config -> must land in its own wave!
            WaveAttempt {
                attempt_id: "suite4-other-backend#0".to_owned(),
                case_id: "other".to_owned(),
                conflicts: ConflictSurface::default(),
                compatibility_key: key_b.clone(),
                ..Default::default()
            },
        ];

        let plan = allocate_waves_with_cap(&attempts, Some(32));
        assert_eq!(plan.wave_count, 3, "{plan:#?}");

        let wave_of = |id: &str| {
            plan.waves
                .iter()
                .find(|w| w.attempt_ids.iter().any(|a| a == id))
                .unwrap()
        };
        assert_ne!(
            wave_of("suite1-order#0").wave_id,
            wave_of("suite1-order#1").wave_id,
            "same-case repeats with conflicting app collection must separate"
        );
        assert_eq!(
            wave_of("suite2-invoice#0").wave_id,
            wave_of("suite1-order#0").wave_id,
            "disjoint suites on compatible server profiles must pack into the same wave"
        );
        assert_eq!(
            wave_of("suite3-policy#0").wave_id,
            wave_of("suite1-order#0").wave_id,
            "zero-collection suite must pack with other compatible suites"
        );
        let other_wave = wave_of("suite4-other-backend#0");
        assert_eq!(other_wave.attempt_ids, vec!["suite4-other-backend#0"]);
        assert_eq!(other_wave.compatibility_key, key_b);
    }

    #[test]
    fn agent_weighted_budget_caps_single_and_multi_agent_waves_and_isolates_oversized_attempts() {
        let budget = WaveDensityBudget {
            max_tenants: Some(8),
            max_agents: Some(16),
        };

        let single_agent: Vec<WaveAttempt> = (0..17)
            .map(|i| WaveAttempt {
                attempt_id: format!("single-{i:02}"),
                case_id: format!("single-{i:02}"),
                agent_weight: if i == 0 { 0 } else { 1 },
                ..Default::default()
            })
            .collect();
        let single_plan = allocate_waves_with_budget(&single_agent, budget);
        assert_eq!(single_plan.wave_count, 3, "{single_plan:#?}");
        let single_sizes: Vec<usize> = single_plan
            .waves
            .iter()
            .map(|wave| wave.attempt_ids.len())
            .collect();
        assert_eq!(single_sizes, vec![8, 8, 1]);

        let heavy: Vec<WaveAttempt> = (0..10)
            .map(|i| WaveAttempt {
                attempt_id: format!("heavy-{i:02}"),
                case_id: format!("heavy-{i:02}"),
                agent_weight: 4,
                ..Default::default()
            })
            .collect();
        let heavy_plan = allocate_waves_with_budget(&heavy, budget);
        assert_eq!(heavy_plan.wave_count, 3, "{heavy_plan:#?}");
        let heavy_sizes: Vec<usize> = heavy_plan
            .waves
            .iter()
            .map(|wave| wave.attempt_ids.len())
            .collect();
        assert_eq!(heavy_sizes, vec![4, 4, 2]);
        for wave in &heavy_plan.waves {
            let summed_agents: usize = wave
                .attempt_ids
                .iter()
                .map(|id| {
                    heavy
                        .iter()
                        .find(|attempt| &attempt.attempt_id == id)
                        .unwrap()
                        .agent_weight
                })
                .sum();
            assert!(
                summed_agents <= 16,
                "wave {} exceeded agent budget: {summed_agents}",
                wave.wave_id
            );
        }

        let mixed = vec![
            WaveAttempt {
                attempt_id: "mega-20".to_owned(),
                case_id: "mega".to_owned(),
                agent_weight: 20,
                ..Default::default()
            },
            WaveAttempt {
                attempt_id: "light-a".to_owned(),
                case_id: "light-a".to_owned(),
                agent_weight: 1,
                ..Default::default()
            },
            WaveAttempt {
                attempt_id: "light-b".to_owned(),
                case_id: "light-b".to_owned(),
                agent_weight: 1,
                ..Default::default()
            },
            WaveAttempt {
                attempt_id: "tri-a".to_owned(),
                case_id: "tri-a".to_owned(),
                agent_weight: 3,
                ..Default::default()
            },
            WaveAttempt {
                attempt_id: "tri-b".to_owned(),
                case_id: "tri-b".to_owned(),
                agent_weight: 3,
                ..Default::default()
            },
        ];
        let mut reversed = mixed.clone();
        reversed.reverse();
        let rotated = vec![
            mixed[2].clone(),
            mixed[4].clone(),
            mixed[0].clone(),
            mixed[3].clone(),
            mixed[1].clone(),
        ];

        let plan_fwd = allocate_waves_with_budget(&mixed, budget);
        let plan_rev = allocate_waves_with_budget(&reversed, budget);
        let plan_rot = allocate_waves_with_budget(&rotated, budget);
        assert_eq!(plan_fwd, plan_rev);
        assert_eq!(plan_fwd, plan_rot);
        assert_eq!(plan_fwd.wave_count, 2, "{plan_fwd:#?}");
        let mega_wave = plan_fwd
            .waves
            .iter()
            .find(|wave| wave.attempt_ids.contains(&"mega-20".to_owned()))
            .unwrap();
        assert_eq!(mega_wave.attempt_ids, vec!["mega-20"]);
        let sibling_wave = plan_fwd
            .waves
            .iter()
            .find(|wave| wave.attempt_ids.contains(&"light-a".to_owned()))
            .unwrap();
        assert_eq!(
            sibling_wave.attempt_ids,
            vec!["light-a", "light-b", "tri-a", "tri-b"]
        );

        let overflow_guard = allocate_waves_with_budget(
            &[
                WaveAttempt {
                    attempt_id: "max-a".to_owned(),
                    case_id: "max-a".to_owned(),
                    agent_weight: usize::MAX,
                    ..Default::default()
                },
                WaveAttempt {
                    attempt_id: "max-b".to_owned(),
                    case_id: "max-b".to_owned(),
                    agent_weight: 1,
                    ..Default::default()
                },
            ],
            WaveDensityBudget {
                max_tenants: Some(8),
                max_agents: Some(usize::MAX),
            },
        );
        assert_eq!(overflow_guard.wave_count, 2);
    }

    #[test]
    fn estimate_case_agent_weight_counts_subject_fixture_and_goal_agents() {
        let mut def = definition_with_cases(vec![
            simple_case("plain", None, json!([]), json!([])),
            json!({
                "case_id": "multi-fixture",
                "split": "train",
                "fixtures": {
                    "documents": [
                        {"collection": "Agent", "document": {"agent_did": "did:key:worker-a"}},
                        {"collection": "Agent", "document": {"agent_did": "did:key:worker-b"}},
                        {"collection": "Agent", "document": {"agent_did": "did:key:worker-a"}},
                        {"collection": "Agent", "document": {"agent_did": "gents:agent-slot:engineer"}},
                        {"collection": "Agent", "document": {"agent_did": null, "id": "fallback-worker"}},
                        {"collection": "Agent", "document": {"agent_did": null, "id": "fallback-worker"}},
                        {"collection": "Agent", "document": {"name": "unnamed-worker"}},
                        {"collection": "Trigger", "document": {"trigger_id": "t1"}}
                    ]
                },
                "stages": [{
                    "stage_id": "s1",
                    "prompt": "triage",
                    "capture": [],
                    "checks": []
                }]
            }),
            json!({
                "case_id": "goal-multi",
                "split": "train",
                "goal": {"Agent": 4},
                "stages": [{
                    "stage_id": "s1",
                    "prompt": "create agents",
                    "capture": [],
                    "checks": []
                }]
            }),
            simple_case(
                "captured-rows-multi",
                None,
                json!([{
                    "kind": "documents",
                    "name": "agents",
                    "collection": "Agent",
                    "filter": {},
                    "fields": ["agent_did"]
                }]),
                json!([{
                    "check": "captured_rows_count",
                    "tier": "acceptance",
                    "params": { "name": "agents", "min": 5 }
                }]),
            ),
        ]);
        def.fixtures = Some(
            serde_json::from_value(json!({
                "documents": [
                    {"collection": "Agent", "document": {"agent_did": "did:key:worker-a"}}
                ]
            }))
            .unwrap(),
        );

        assert_eq!(estimate_case_agent_weight(&def, &def.cases[0], 0, &[]), 2);
        assert_eq!(estimate_case_agent_weight(&def, &def.cases[0], 3, &[]), 4);
        assert_eq!(estimate_case_agent_weight(&def, &def.cases[1], 1, &[]), 5);
        assert_eq!(estimate_case_agent_weight(&def, &def.cases[2], 1, &[]), 4);
        assert_eq!(estimate_case_agent_weight(&def, &def.cases[3], 1, &[]), 5);
    }
}
