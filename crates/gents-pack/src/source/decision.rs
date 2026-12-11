//! What a build that ran amounts to (Lean `Pack.SourceBuild`). The runtime
//! computes the verdict from what it ran; nothing a compiler prints is read.

use gents_documents::source_workspace::{LensMode, SourceKind, SourceSpec};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseOutcome {
    Passed,
    Failed,
    Errored,
    TimedOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseSummary {
    None,
    AllPassed,
    SomeFailed,
    Restricted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    CompileFailed,
    ChecksFailed,
    NoCases,
    CasesFailed,
    Restricted,
    Verified,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CompileFailed => "compile_failed",
            Self::ChecksFailed => "checks_failed",
            Self::NoCases => "no_cases",
            Self::CasesFailed => "cases_failed",
            Self::Restricted => "restricted",
            Self::Verified => "verified",
        }
    }
}

/// One check of a sealed build, as its receipt records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResult {
    pub name: String,
    pub advisory: bool,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// What a build compiles: a kind, and for a lens whether it is a preset, a
/// module its author supplies, or Rust.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Plugin,
    LensPreset,
    LensModule,
    LensRust,
    Page,
    View,
}

/// What building `spec` compiles.
pub fn target_of(spec: &SourceSpec) -> Target {
    match spec {
        SourceSpec::Plugin(_) => Target::Plugin,
        SourceSpec::Lens(lens) => match lens.mode {
            LensMode::Preset => Target::LensPreset,
            LensMode::Module => Target::LensModule,
            LensMode::Rust => Target::LensRust,
        },
        SourceSpec::Page(_) => Target::Page,
        SourceSpec::View(_) => Target::View,
    }
}

/// Whether building the target runs a program other than Gents on the host,
/// which is what pack authority admits.
pub fn host_compiler(target: Target) -> bool {
    match target {
        Target::Plugin | Target::LensRust => true,
        Target::LensPreset | Target::LensModule | Target::Page | Target::View => false,
    }
}

pub fn cases_required(kind: SourceKind) -> bool {
    match kind {
        SourceKind::Plugin | SourceKind::Lens | SourceKind::View => true,
        SourceKind::Page => false,
    }
}

pub fn case_summary(outcomes: &[CaseOutcome], single_case_only: bool) -> CaseSummary {
    if outcomes
        .iter()
        .any(|outcome| *outcome != CaseOutcome::Passed)
    {
        CaseSummary::SomeFailed
    } else if single_case_only {
        CaseSummary::Restricted
    } else if outcomes.is_empty() {
        CaseSummary::None
    } else {
        CaseSummary::AllPassed
    }
}

pub fn checks_ok(checks: &[CheckResult]) -> bool {
    checks.iter().all(|check| check.advisory || check.passed)
}

pub fn build_verdict(
    compiled: bool,
    checks_ok: bool,
    cases_required: bool,
    cases: CaseSummary,
) -> Verdict {
    if !compiled {
        return Verdict::CompileFailed;
    }
    if !checks_ok {
        return Verdict::ChecksFailed;
    }
    match cases {
        CaseSummary::SomeFailed => Verdict::CasesFailed,
        CaseSummary::Restricted => Verdict::Restricted,
        CaseSummary::AllPassed => Verdict::Verified,
        CaseSummary::None if cases_required => Verdict::NoCases,
        CaseSummary::None => Verdict::Verified,
    }
}
