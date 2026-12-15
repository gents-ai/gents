//! Builds of a source workspace: the decisions of Lean `Pack.SourceBuild` and
//! the build of each kind, which snapshots, compiles, seals, checks and runs
//! cases. The plugin compiler and case runner are owned above this crate and
//! reached through [`SourceCompiler`] and [`SourceCaseRunner`].

mod build;
mod decision;
pub mod lens;
pub mod page;
mod snapshot;
#[cfg(test)]
mod tests;
pub mod view;

pub use build::{
    build_plugin_workspace, open_sealed, CaseResult, CompileFailure, PluginBuildRequest,
    SealedArchive, SealedPlugin, SourceBuild, SourceBuildError, SourceCase, SourceCaseRunner,
    SourceCompiler,
};
pub use decision::{
    build_verdict, case_summary, cases_required, checks_ok, host_compiler, plugin_target_of,
    target_of, CaseOutcome, CaseSummary, CheckResult, Target, Verdict,
};
pub use snapshot::{snapshot, SourceSnapshot};
