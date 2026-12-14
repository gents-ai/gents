use super::*;
use gents_loop::tool_policy::{CommandPolicyDenial, DenialReason};

pub(super) fn command_denial_from_row(row: &AgentToolCallRow) -> Option<CommandDenialView> {
    let rule_id = normalize_optional(row.denial_reason.as_deref())?;
    let policy_network = normalize_optional(row.policy_network.as_deref());
    let (category, category_label, reason_line) =
        command_denial_presentation(&rule_id, policy_network.as_deref());
    let denied_command = normalize_optional(row.denied_command.as_deref())
        .or_else(|| first_token(row.denied_prefix.as_deref()))
        .or_else(|| first_token(row.denied_argv.as_deref()));
    let denied_argument = normalize_optional(row.denied_argument.as_deref());
    let denied_subcommand = normalize_optional(row.denied_subcommand.as_deref());
    let diagnostic = DenialReason::from_contract_fields(
        &rule_id,
        row.denied_prefix.clone(),
        row.denied_argv.clone(),
        denied_command.clone(),
        denied_argument.clone(),
        denied_subcommand.clone(),
    )
    .map(|reason| {
        CommandPolicyDenial {
            reason,
            policy_mode: normalize_optional(row.policy_mode.as_deref()).unwrap_or_default(),
            policy_network: policy_network.clone().unwrap_or_default(),
        }
        .diagnostic()
    })
    .unwrap_or_else(|| rule_id.clone());

    Some(CommandDenialView {
        category: category.to_string(),
        category_label: category_label.to_string(),
        rule_id,
        reason_line: reason_line.to_string(),
        denied_command,
        denied_argument,
        denied_subcommand,
        diagnostic,
    })
}

fn first_token(value: Option<&[String]>) -> Option<String> {
    value
        .and_then(|items| items.first().cloned())
        .and_then(|value| normalize_optional(Some(value.as_str())))
}

fn command_denial_presentation(
    rule_id: &str,
    policy_network: Option<&str>,
) -> (&'static str, &'static str, &'static str) {
    match rule_id {
        "forbiddenPrefix" => (
            "forbidden-prefix",
            "Forbidden prefix",
            "argv begins with a forbidden prefix configured on this agent.",
        ),
        "allowedPrefixRequired" => (
            "allowed-prefix-required",
            "Allowed prefix required",
            "Policy requires argv to match one of the configured allowed prefixes; this argv matches none.",
        ),
        "disabledNetworkUnenforceable" if policy_network == Some("loopback") => (
            "network-denied",
            "Network access denied",
            "Localhost-only (loopback) network mode requires workspace_write or artifact_write bash - failing closed.",
        ),
        "disabledNetworkUnenforceable" => (
            "network-denied",
            "Network access denied",
            "Network mode is disabled, but the unrestricted bash tool can't enforce it - failing closed.",
        ),
        "disabledNetworkCommand" => (
            "network-denied",
            "Network access denied",
            "This command is denied because the agent has network mode disabled.",
        ),
        "workspaceWriteSandboxUnavailable" => (
            "sandbox-violation",
            "Sandbox violation",
            "workspace_write needs an enforced sandbox before the command can run.",
        ),
        "readOnlyCommandNotAllowlisted"
        | "readOnlyArgumentNotAllowed"
        | "readOnlySubcommandRequired"
        | "readOnlySubcommandNotAllowlisted"
        | "readOnlyUrlRequired" => (
            "read-only-guard",
            "Read-only guard",
            "The read-only bash policy blocked this command.",
        ),
        _ => (
            "policy-config",
            "Policy configuration",
            "The command was denied by the configured command execution policy.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn denied_row(policy_mode: &str, policy_network: &str) -> AgentToolCallRow {
        serde_json::from_value(serde_json::json!({
            "tool_call_key": "call-loopback",
            "tool_name": "bash",
            "denial_reason": "disabledNetworkUnenforceable",
            "policy_mode": policy_mode,
            "policy_network": policy_network,
        }))
        .expect("tool call row")
    }

    #[test]
    fn loopback_denial_view_describes_loopback_restriction() {
        let view = command_denial_from_row(&denied_row("read_only", "loopback"))
            .expect("command denial view");
        assert_eq!(view.rule_id, "disabledNetworkUnenforceable");
        assert_eq!(view.category, "network-denied");
        assert!(
            view.reason_line.contains("loopback")
                && view.reason_line.contains("workspace_write")
                && view.reason_line.contains("artifact_write"),
            "{}",
            view.reason_line
        );
        assert!(
            !view.reason_line.contains("Network mode is disabled"),
            "{}",
            view.reason_line
        );
        assert_eq!(
            view.diagnostic,
            "loopback requires workspace_write or artifact_write bash"
        );
    }

    #[test]
    fn disabled_network_denial_view_keeps_disabled_network_reason() {
        let view = command_denial_from_row(&denied_row("unrestricted", "disabled"))
            .expect("command denial view");
        assert!(
            view.reason_line.contains("Network mode is disabled"),
            "{}",
            view.reason_line
        );
        assert_eq!(
            view.diagnostic,
            "command_network_mode=disabled cannot be enforced for unrestricted bash"
        );
    }
}
