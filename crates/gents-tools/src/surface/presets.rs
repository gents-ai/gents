use crate::native::CommandExecutionMode;
use gents_documents::{BashMode, BashTools, FileToolMode};
use gents_session::workspace::sandbox::workspace_write_sandbox_enforced;

pub const PRESET_READONLY: &str = "readonly";
pub const PRESET_WRITE: &str = "write";

pub fn builtin_preset_names() -> &'static [&'static str] {
    &[PRESET_READONLY, PRESET_WRITE]
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PresetFields {
    pub enable_file_tools: bool,
    pub file_tools_mode: String,
    pub enable_bash: bool,
    pub bash_mode: String,
    pub bash_execution_mode: Option<CommandExecutionMode>,
    pub command_allowed_argv_prefixes: Vec<String>,
    pub command_forbidden_argv_prefixes: Vec<String>,
    pub read_only_command_allowlist: Vec<String>,
    pub enable_self_config: bool,
    pub write_tools: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostPackage {
    ReadOnly,
    Write,
    Unrestricted,
}

impl HostPackage {
    fn bash(self, sandbox_enforced: bool) -> Option<BashTools> {
        let (mode, execution_mode, background_enabled) = match self {
            Self::ReadOnly => (BashMode::ReadOnly, None, false),
            Self::Write if sandbox_enforced => (
                BashMode::Unrestricted,
                Some(CommandExecutionMode::WorkspaceWrite),
                true,
            ),
            Self::Write => return None,
            Self::Unrestricted => (
                BashMode::Unrestricted,
                Some(CommandExecutionMode::Unrestricted),
                true,
            ),
        };
        Some(BashTools {
            mode,
            execution_mode,
            background_enabled,
            ..Default::default()
        })
    }

    pub fn file_mode(self) -> FileToolMode {
        match self {
            Self::ReadOnly => FileToolMode::ReadOnly,
            Self::Write | Self::Unrestricted => FileToolMode::ReadWrite,
        }
    }

    pub fn host_bash(self) -> Option<BashTools> {
        self.bash(workspace_write_sandbox_enforced())
    }
}

pub fn preset_package(name: &str) -> Option<HostPackage> {
    match name {
        PRESET_READONLY => Some(HostPackage::ReadOnly),
        PRESET_WRITE => Some(HostPackage::Write),
        _ => None,
    }
}

fn preset_fields(name: &str, sandbox_enforced: bool) -> Option<PresetFields> {
    let package = preset_package(name)?;
    let bash = package.bash(sandbox_enforced);
    let mode = bash.as_ref().map(|bash| bash.mode).unwrap_or_default();
    Some(PresetFields {
        enable_file_tools: true,
        file_tools_mode: format!("{:?}", package.file_mode()),
        enable_bash: mode != BashMode::Off,
        bash_mode: format!("{mode:?}"),
        bash_execution_mode: bash.and_then(|bash| bash.execution_mode),
        ..Default::default()
    })
}

pub fn preset_name(fields: &PresetFields) -> Option<&'static str> {
    builtin_preset_names().iter().copied().find(|name| {
        preset_fields(name, true).as_ref() == Some(fields)
            || preset_fields(name, false).as_ref() == Some(fields)
    })
}

pub fn classify_tools(
    tools: &gents_documents::Tools,
    merged: &gents_documents::MergedSurfaceTools,
) -> anyhow::Result<Option<&'static str>> {
    let host = tools.host.as_ref();
    let files = host
        .and_then(|h| h.files.as_ref())
        .map(|f| f.mode)
        .unwrap_or_default();
    let bash = host.and_then(|h| h.bash.as_ref());
    let mode = bash.map(|b| b.mode).unwrap_or_default();
    let prefixes = |values: Option<&Vec<Vec<String>>>| -> anyhow::Result<Vec<String>> {
        values
            .into_iter()
            .flatten()
            .map(|v| serde_json::to_string(v).map_err(Into::into))
            .collect()
    };
    Ok(preset_name(&PresetFields {
        enable_file_tools: files != FileToolMode::Off,
        file_tools_mode: format!("{files:?}"),
        enable_bash: mode != BashMode::Off,
        bash_mode: format!("{mode:?}"),
        bash_execution_mode: bash.and_then(|bash| bash.execution_mode),
        command_allowed_argv_prefixes: prefixes(
            bash.and_then(|b| b.allowed_argv_prefixes.as_ref()),
        )?,
        command_forbidden_argv_prefixes: prefixes(
            bash.and_then(|b| b.forbidden_argv_prefixes.as_ref()),
        )?,
        read_only_command_allowlist: bash
            .and_then(|b| b.read_only_commands.clone())
            .unwrap_or_default(),
        enable_self_config: tools
            .self_config
            .as_ref()
            .and_then(|c| c.enable_self_config)
            .unwrap_or(false),
        write_tools: merged
            .write_tools
            .iter()
            .map(|tool| tool.tool_name.clone())
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_classifier_includes_expanded_datastore_writes() {
        let tools: gents_documents::Tools = serde_json::from_value(serde_json::json!({
            "node_did":"owner", "tools_id":"tools", "host":{
                "files":{"mode":"ReadWrite"}, "bash": HostPackage::Write.host_bash()
            }
        }))
        .unwrap();
        let mut merged = gents_documents::MergedSurfaceTools::default();
        assert_eq!(classify_tools(&tools, &merged).unwrap(), Some(PRESET_WRITE));
        merged.write_tools.push(gents_documents::WriteToolDecl {
            notification: None,
            tool_name: "record_finding".into(),
            collection: "Finding".into(),
            description: "Record a finding".into(),
            fields: vec![],
            output_obligation: None,
            key_fields: None,
        });
        assert_eq!(classify_tools(&tools, &merged).unwrap(), None);
    }

    #[test]
    fn unrestricted_bash_does_not_classify_as_write() {
        let tools: gents_documents::Tools = serde_json::from_value(serde_json::json!({
            "node_did": "owner", "tools_id": "tools", "host": {
                "files": {"mode": "ReadWrite"}, "bash": HostPackage::Unrestricted.host_bash()
            }
        }))
        .unwrap();
        let merged = gents_documents::MergedSurfaceTools::default();
        assert_eq!(classify_tools(&tools, &merged).unwrap(), None);
    }

    #[test]
    fn host_package_bash_matches_lean() {
        use gents_lean_vocab::families::tools_host_preset_bash as family;
        family::replay(|input: &family::Input<HostPackage>| {
            input
                .package
                .bash(input.workspace_write_sandbox_enforced)
                .map(|bash| family::Commands {
                    bash_mode: match bash.mode {
                        BashMode::Off => "off",
                        BashMode::ReadOnly => "read_only",
                        BashMode::Unrestricted => "unrestricted",
                    }
                    .to_owned(),
                    execution: bash.execution_mode,
                    background: bash.background_enabled,
                })
        });
    }
}
