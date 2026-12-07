use std::path::Path;

use serde::{Deserialize, Serialize};

/// Lean `Tools.ExternalImport.PathClass`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathClass {
    Secret,
    EphemeralTmp,
    Sidechain,
    Normal,
}

/// Lean `Tools.ExternalImport.EnvEntryKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvEntryKind {
    Skill,
    WorkspaceRootExisting,
    WorkspaceRootMissing,
    McpHttp,
    McpStdio,
    AgentConfig,
}

/// Lean `Tools.ExternalImport.AdmissionDecision`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdmissionDecision {
    Admit,
    SkipEphemeral,
    SkipSidechain,
    SkipEmpty,
    SkipAgentOptIn,
    SkipMissingRoot,
    SkipUnsupportedStdioMcp,
    DenySecret,
}

const SECRET_FILE_NAMES: &[&str] = &[
    ".credentials.json",
    "credentials.json",
    "auth.json",
    "auth.json.lock",
    "auth.lock",
    "google_accounts.json",
    ".env",
    "oauth_creds.json",
    "token.json",
];

const SECRET_DIR_NAMES: &[&str] = &["mcp-oauth-locks", "credentials", "secrets", "keys"];

const SECRET_EXTENSIONS: &[&str] = &["key", "pem", "p12", "pfx"];

pub fn is_secret_path(path: &Path) -> bool {
    for component in path.components() {
        let name = component.as_os_str().to_string_lossy().to_ascii_lowercase();
        if SECRET_FILE_NAMES.contains(&name.as_str()) || SECRET_DIR_NAMES.contains(&name.as_str()) {
            return true;
        }
        if name.starts_with(".env.") || name.contains("credential") {
            return true;
        }
    }
    if let Some(ext) = path.extension().and_then(|value| value.to_str()) {
        if SECRET_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) {
            return true;
        }
    }
    false
}

pub fn is_ephemeral_project_path(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.starts_with("/tmp/")
        || lower == "/tmp"
        || lower.starts_with("/private/tmp/")
        || lower == "/private/tmp"
        || lower.contains("-private-tmp-")
        || lower.contains("-tmp-")
        || lower.contains("worktree")
        || lower.contains("scratchpad")
        || lower.contains("/.tmp/")
}

pub fn classify_session_path(
    rel_path: &Path,
    project_path: Option<&str>,
    is_sidechain: bool,
) -> PathClass {
    if is_secret_path(rel_path) {
        return PathClass::Secret;
    }
    let rel_str = rel_path.to_string_lossy();
    if is_sidechain || rel_str.contains("/subagents/") || rel_str.starts_with("subagents/") {
        return PathClass::Sidechain;
    }
    if is_ephemeral_project_path(&rel_str) || project_path.is_some_and(is_ephemeral_project_path) {
        return PathClass::EphemeralTmp;
    }
    PathClass::Normal
}

/// Lean `Tools.ExternalImport.decideSessionAdmission`.
pub fn decide_session_admission(
    path_class: PathClass,
    has_turns: bool,
    include_tmp: bool,
    include_sidechains: bool,
    include_empty: bool,
) -> AdmissionDecision {
    match path_class {
        PathClass::Secret => AdmissionDecision::DenySecret,
        PathClass::EphemeralTmp => {
            if !include_tmp {
                AdmissionDecision::SkipEphemeral
            } else if !has_turns && !include_empty {
                AdmissionDecision::SkipEmpty
            } else {
                AdmissionDecision::Admit
            }
        }
        PathClass::Sidechain => {
            if !include_sidechains {
                AdmissionDecision::SkipSidechain
            } else if !has_turns && !include_empty {
                AdmissionDecision::SkipEmpty
            } else {
                AdmissionDecision::Admit
            }
        }
        PathClass::Normal => {
            if !has_turns && !include_empty {
                AdmissionDecision::SkipEmpty
            } else {
                AdmissionDecision::Admit
            }
        }
    }
}

/// Lean `Tools.ExternalImport.decideEnvAdmission`.
pub fn decide_env_admission(
    path_class: PathClass,
    kind: EnvEntryKind,
    include_agents: bool,
    include_missing_roots: bool,
) -> AdmissionDecision {
    match path_class {
        PathClass::Secret => AdmissionDecision::DenySecret,
        PathClass::EphemeralTmp => match kind {
            EnvEntryKind::McpStdio => AdmissionDecision::SkipUnsupportedStdioMcp,
            _ => AdmissionDecision::SkipEphemeral,
        },
        PathClass::Sidechain => AdmissionDecision::SkipSidechain,
        PathClass::Normal => match kind {
            EnvEntryKind::Skill => AdmissionDecision::Admit,
            EnvEntryKind::WorkspaceRootExisting => AdmissionDecision::Admit,
            EnvEntryKind::WorkspaceRootMissing => {
                if include_missing_roots {
                    AdmissionDecision::Admit
                } else {
                    AdmissionDecision::SkipMissingRoot
                }
            }
            EnvEntryKind::McpHttp => AdmissionDecision::Admit,
            EnvEntryKind::McpStdio => AdmissionDecision::SkipUnsupportedStdioMcp,
            EnvEntryKind::AgentConfig => {
                if include_agents {
                    AdmissionDecision::Admit
                } else {
                    AdmissionDecision::SkipAgentOptIn
                }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_admission_matches_lean_model() {
        use gents_lean_vocab::families::tools_external_import_decide_session_admission as fam;
        fam::replay(|input: &fam::Input<PathClass>| {
            decide_session_admission(
                input.path_class,
                input.has_turns,
                input.include_tmp,
                input.include_sidechains,
                input.include_empty,
            )
        });
    }

    #[test]
    fn env_admission_matches_lean_model() {
        use gents_lean_vocab::families::tools_external_import_decide_env_admission as fam;
        fam::replay(|input: &fam::Input<EnvEntryKind, PathClass>| {
            decide_env_admission(
                input.path_class,
                input.kind,
                input.include_agents,
                input.include_missing_roots,
            )
        });
    }

    #[test]
    fn secret_paths_are_classified_before_anything_else() {
        assert_eq!(
            classify_session_path(Path::new(".credentials.json"), None, false),
            PathClass::Secret
        );
        assert_eq!(
            classify_session_path(Path::new("auth.json"), None, false),
            PathClass::Secret
        );
        assert_eq!(
            classify_session_path(Path::new("mcp-oauth-locks/foo"), None, false),
            PathClass::Secret
        );
        assert_eq!(
            classify_session_path(
                Path::new("projects/-private-tmp-claude-501/abc.jsonl"),
                None,
                false
            ),
            PathClass::EphemeralTmp
        );
        assert_eq!(
            classify_session_path(
                Path::new("projects/repo/abc/subagents/def.jsonl"),
                None,
                false
            ),
            PathClass::Sidechain
        );
    }
}
