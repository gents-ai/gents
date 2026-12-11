//! Builds of a source workspace: the decisions of Lean `Pack.SourceBuild` and
//! the plugin build that snapshots, compiles, seals, checks and runs cases.
//! The compiler and the case runner are owned above this crate and reached
//! through [`SourceCompiler`] and [`SourceCaseRunner`].

mod build;
mod decision;
mod snapshot;
#[cfg(test)]
mod tests;

pub use build::{
    build_plugin_workspace, open_sealed, CaseResult, CompileFailure, PluginBuild,
    PluginBuildRequest, SealedArchive, SealedPlugin, SourceBuildError, SourceCase,
    SourceCaseRunner, SourceCompiler,
};
pub use decision::{
    build_verdict, case_summary, cases_required, checks_ok, host_compiler, CaseOutcome,
    CaseSummary, CheckResult, Target, Verdict,
};
pub use snapshot::{snapshot, SourceSnapshot};
