use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::Value;

use crate::runner::embedded::observe::ToolCallEvidence;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VectorFile {
    pub(super) case_id: String,
    pub(super) vectors: Vec<Vector>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Vector {
    pub(super) name: String,
    pub(super) kind: Kind,
    #[serde(default)]
    pub(super) base: Option<String>,
    #[serde(default)]
    pub(super) fails: BTreeSet<String>,
    pub(super) stages: BTreeMap<String, StageVector>,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    NoOp,
    Canary,
    Valid,
}

impl Kind {
    pub(super) const ALL: [(Self, &'static str); 3] = [
        (Self::NoOp, "no_op"),
        (Self::Canary, "canary"),
        (Self::Valid, "valid"),
    ];
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct ViewVector {
    #[serde(default)]
    pub(super) materialized: bool,
    pub(super) source_collection: String,
    #[serde(default)]
    pub(super) transform: Option<String>,
    #[serde(default)]
    pub(super) policy: Option<schema::PolicyDescription>,
}

#[derive(Deserialize, Clone, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct MigrationVector {
    #[serde(default)]
    pub(super) source_collection_id: Option<String>,
    #[serde(default)]
    pub(super) transform: Option<String>,
}

#[derive(Deserialize, Clone, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct StageVector {
    #[serde(default)]
    pub(super) documents: BTreeMap<String, Vec<Value>>,
    #[serde(default)]
    pub(super) files: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    pub(super) schema: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub(super) policies: BTreeMap<String, BTreeMap<String, schema::PolicyDescription>>,
    #[serde(default)]
    pub(super) views: BTreeMap<String, BTreeMap<String, ViewVector>>,
    #[serde(default)]
    pub(super) migrations: BTreeMap<String, BTreeMap<String, MigrationVector>>,
    #[serde(default)]
    pub(super) absent: BTreeSet<String>,
    #[serde(default)]
    pub(super) final_message: Option<String>,
    #[serde(default)]
    pub(super) tool_calls: Option<Vec<ToolCallEvidence>>,
    #[serde(default)]
    pub(super) prods: Option<u32>,
}

impl StageVector {
    pub(super) fn captures(&self) -> impl Iterator<Item = &String> {
        self.documents
            .keys()
            .chain(self.files.keys())
            .chain(self.schema.keys())
            .chain(&self.absent)
    }

    pub(super) fn sections(&self, capture: &str) -> Vec<&'static str> {
        [
            ("documents", self.documents.contains_key(capture)),
            ("files", self.files.contains_key(capture)),
            ("schema", self.schema.contains_key(capture)),
            ("absent", self.absent.contains(capture)),
        ]
        .into_iter()
        .filter_map(|(section, given)| given.then_some(section))
        .collect()
    }

    fn overlay(&mut self, over: &StageVector) {
        for name in over.captures() {
            self.documents.remove(name);
            self.files.remove(name);
            self.schema.remove(name);
            if !over.schema.contains_key(name) {
                self.policies.remove(name);
                self.views.remove(name);
                self.migrations.remove(name);
            }
            self.absent.remove(name);
        }
        self.documents.extend(over.documents.clone());
        self.files.extend(over.files.clone());
        self.schema.extend(over.schema.clone());
        self.policies.extend(over.policies.clone());
        self.views.extend(over.views.clone());
        self.migrations.extend(over.migrations.clone());
        self.absent.extend(over.absent.iter().cloned());
        if let Some(message) = &over.final_message {
            self.final_message = Some(message.clone());
        }
        if let Some(calls) = &over.tool_calls {
            self.tool_calls = Some(calls.clone());
        }
        self.prods = over.prods.or(self.prods);
    }
}

impl VectorFile {
    pub(super) fn naming_problems(&self) -> Vec<String> {
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut problems = Vec::new();
        for vector in &self.vectors {
            if let Some(base) = vector.base.as_deref().filter(|base| !seen.contains(base)) {
                problems.push(format!(
                    "{}: base {base:?} names no earlier vector",
                    vector.name
                ));
            }
            if !seen.insert(vector.name.as_str()) {
                problems.push(format!("{}: two vectors share this name", vector.name));
            }
        }
        problems
    }

    /// The stages of the vector at `index` over its chain of bases; sound once `naming_problems` is empty.
    pub(super) fn resolve(&self, index: usize) -> BTreeMap<String, StageVector> {
        let vector = &self.vectors[index];
        let mut stages = vector
            .base
            .as_deref()
            .and_then(|base| {
                self.vectors[..index]
                    .iter()
                    .position(|earlier| earlier.name == base)
            })
            .map_or_else(BTreeMap::new, |base| self.resolve(base));
        for (stage_id, given) in &vector.stages {
            stages.entry(stage_id.clone()).or_default().overlay(given);
        }
        stages
    }
}
