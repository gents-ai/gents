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
    pub command_allowed_argv_prefixes: Vec<String>,
    pub command_forbidden_argv_prefixes: Vec<String>,
    pub read_only_command_allowlist: Vec<String>,
    pub enable_self_config: bool,
    pub write_tools: Vec<String>,
}

pub fn preset_fields(name: &str) -> Option<PresetFields> {
    match name {
        PRESET_READONLY => Some(PresetFields {
            enable_file_tools: true,
            file_tools_mode: "ReadOnly".to_string(),
            enable_bash: true,
            bash_mode: "ReadOnly".to_string(),
            command_allowed_argv_prefixes: Vec::new(),
            command_forbidden_argv_prefixes: Vec::new(),
            read_only_command_allowlist: Vec::new(),
            enable_self_config: false,
            write_tools: Vec::new(),
        }),
        PRESET_WRITE => Some(PresetFields {
            enable_file_tools: true,
            file_tools_mode: "ReadWrite".to_string(),
            enable_bash: true,
            bash_mode: "Unrestricted".to_string(),
            command_allowed_argv_prefixes: Vec::new(),
            command_forbidden_argv_prefixes: Vec::new(),
            read_only_command_allowlist: Vec::new(),
            enable_self_config: false,
            write_tools: Vec::new(),
        }),
        _ => None,
    }
}

pub fn preset_name(fields: &PresetFields) -> Option<&'static str> {
    builtin_preset_names()
        .iter()
        .copied()
        .find(|name| preset_fields(name).as_ref() == Some(fields))
}

pub fn classify_tools(
    tools: &gents_documents::Tools,
    merged: &gents_documents::MergedSurfaceTools,
) -> anyhow::Result<Option<&'static str>> {
    use gents_documents::{BashMode, FileToolMode};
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
            .chain(
                merged
                    .update_tools
                    .iter()
                    .map(|tool| tool.tool_name.clone()),
            )
            .chain(
                merged
                    .delete_tools
                    .iter()
                    .map(|tool| tool.tool_name.clone()),
            )
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_classifier_includes_expanded_datastore_writes_and_updates() {
        let tools: gents_documents::Tools = serde_json::from_value(serde_json::json!({
            "node_did":"owner", "tools_id":"tools", "host":{
                "files":{"mode":"ReadWrite"}, "bash":{"mode":"Unrestricted"}
            }
        }))
        .unwrap();
        let mut merged = gents_documents::MergedSurfaceTools::default();
        assert_eq!(classify_tools(&tools, &merged).unwrap(), Some(PRESET_WRITE));
        merged.write_tools.push(gents_documents::WriteToolDecl {
            tool_name: "record_finding".into(),
            collection: "Finding".into(),
            description: "Record a finding".into(),
            fields: vec![],
            output_obligation: None,
            key_fields: None,
        });
        assert_eq!(classify_tools(&tools, &merged).unwrap(), None);

        let readonly_tools: gents_documents::Tools = serde_json::from_value(serde_json::json!({
            "node_did":"owner", "tools_id":"readonly-tools"
        }))
        .unwrap();
        let mut update_only = gents_documents::MergedSurfaceTools::default();
        update_only
            .update_tools
            .push(gents_documents::UpdateToolDecl {
                tool_name: "approve_ticket".into(),
                collection: "Ticket".into(),
                description: "Approve a ticket".into(),
                fields: vec![gents_documents::WriteToolField {
                    name: "status".into(),
                    required: false,
                    fill: Some(gents_documents::WriteToolFieldFill::Literal(
                        serde_json::json!("approved"),
                    )),
                }],
                key_fields: None,
                output_obligation: None,
            });
        assert_eq!(classify_tools(&readonly_tools, &update_only).unwrap(), None);
    }
}
