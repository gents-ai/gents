use std::fmt::Write as _;
use std::path::PathBuf;

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Area {
    Suite,
    Matrix,
    Definition,
    CorePacks,
    Subject,
    Rule,
    Continuation,
    Enabled,
    Vector,
    StagedFixture,
}

impl Area {
    fn label(self) -> &'static str {
        match self {
            Self::Suite => "suite",
            Self::Matrix => "matrix",
            Self::Definition => "definition",
            Self::CorePacks => "core packs",
            Self::Subject => "subject",
            Self::Rule => "rule",
            Self::Continuation => "continuation",
            Self::Enabled => "enabled",
            Self::Vector => "vector",
            Self::StagedFixture => "staged fixture",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Problem {
    pub area: Area,
    /// The authoring rule of the suites' `AGENTS.md` a `Rule` problem breaks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<u8>,
    /// Relative to the suites directory.
    pub at: String,
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SuiteSummary {
    pub id: String,
    pub path: String,
    pub cases: usize,
    pub vectored_cases: usize,
    pub vectors: usize,
    pub staged_packs: usize,
}

/// A staged pack file the production loader refuses and its case grades the
/// repair of, so the refusal is the case's premise rather than drift.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct RepairTarget {
    pub at: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifySuitesReport {
    pub suites_dir: PathBuf,
    pub suites: Vec<SuiteSummary>,
    pub repair_targets: Vec<RepairTarget>,
    pub problems: Vec<Problem>,
}

impl VerifySuitesReport {
    pub fn passed(&self) -> bool {
        self.problems.is_empty()
    }

    pub fn render(&self) -> String {
        let mut text = String::new();
        for suite in &self.suites {
            let _ = writeln!(
                text,
                "{}  {} cases, {} with vectors ({} vectors), {} staged packs",
                suite.id, suite.cases, suite.vectored_cases, suite.vectors, suite.staged_packs
            );
        }
        for target in &self.repair_targets {
            let _ = writeln!(text, "repair target  {}: {}", target.at, target.detail);
        }
        for problem in &self.problems {
            let area = match problem.rule {
                Some(rule) => format!("rule {rule}"),
                None => problem.area.label().to_owned(),
            };
            let _ = writeln!(text, "FAIL [{area}] {}: {}", problem.at, problem.detail);
        }
        let total =
            |count: fn(&SuiteSummary) -> usize| self.suites.iter().map(count).sum::<usize>();
        let _ = writeln!(
            text,
            "{}: {} suites, {} cases, {} vectors, {} staged packs, {} repair targets, {} problems",
            if self.passed() { "ok" } else { "FAILED" },
            self.suites.len(),
            total(|suite| suite.cases),
            total(|suite| suite.vectors),
            total(|suite| suite.staged_packs),
            self.repair_targets.len(),
            self.problems.len()
        );
        text
    }
}
