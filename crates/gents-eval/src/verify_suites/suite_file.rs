use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SUITE_FILE: &str = "suite.json";

/// Suites' cells, checks and fixtures name the Engineer by these ids.
pub const ENGINEER_SLOT: &str = "engineer";
pub const ENGINEER_CONTEXT_ID: &str = "engineer-context";
pub const ENGINEER_TOOLS_ID: &str = "engineer-tools";

/// A suite's registration beside its definition's `pack_config.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteFile {
    pub id: String,
    pub title: String,
    pub coverage: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subject_fixtures: Vec<SubjectFixture>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    /// How many of the suite's cases have no grader vector file; it only shrinks.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unvectored_cases: usize,
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

/// A suite id names a directory of a run, so it is one plain path component: `[A-Za-z0-9][A-Za-z0-9._-]*`.
pub fn is_suite_id(id: &str) -> bool {
    let plain = |character: char| character.is_ascii_alphanumeric();
    id.starts_with(plain)
        && id
            .chars()
            .all(|character| plain(character) || matches!(character, '.' | '_' | '-'))
}

/// What a suite layers on the Engineer `gents init --engineer` makes; it only adds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubjectFixture {
    pub name: String,
    pub why: String,
    #[serde(default)]
    pub documents: BTreeMap<String, Vec<Value>>,
    #[serde(default)]
    pub engineer: BTreeMap<String, Value>,
    #[serde(default)]
    pub slot_agents: Vec<String>,
    #[serde(default)]
    pub assets: Vec<String>,
}

impl SuiteFile {
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if !is_suite_id(&self.id) {
            problems.push(format!(
                "id {:?} is not a plain name: a letter or digit, then letters, digits, '.', '_' or '-'",
                self.id
            ));
        }
        let mut names = BTreeSet::new();
        for fixture in &self.subject_fixtures {
            if fixture.name.trim().is_empty() || fixture.why.trim().is_empty() {
                problems.push(format!(
                    "subject fixture {:?} needs a name and a why",
                    fixture.name
                ));
            }
            if !names.insert(fixture.name.as_str()) {
                problems.push(format!("two subject fixtures are named {:?}", fixture.name));
            }
        }
        problems
    }
}
