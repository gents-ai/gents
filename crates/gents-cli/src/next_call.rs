use gents_protocol::operations::NextCall;

/// The CLI command line for the call an operation names. `target` is the
/// document the refused call addressed, when the caller knows it; it fills
/// the argument a preview or inspection takes.
pub(crate) fn command(next: NextCall, target: Option<&str>) -> String {
    match next {
        NextCall::VerbHelp {
            resource: "mcp-service",
            verb: "delete",
        } => format!("{} --help", prefix("mcp-service")),
        NextCall::VerbHelp { resource, verb } => {
            format!("{} {} --help", prefix(resource), spelling(resource, verb))
        }
        NextCall::ResourceHelp { resource } => format!("{} --help", prefix(resource)),
        NextCall::Inspect { resource } => inspect(resource, target),
        NextCall::List { resource } => list(resource),
        NextCall::Preview { resource, verb } => match preview(resource, verb, target) {
            Some(rendered) => rendered,
            None => command(NextCall::VerbHelp { resource, verb }, target),
        },
        NextCall::Verb {
            resource: "backend",
            verb: "accounts",
        } => "gents accounts list".to_owned(),
        NextCall::Verb { resource, verb } => {
            format!("{} {}", prefix(resource), spelling(resource, verb))
        }
    }
}

fn prefix(resource: &str) -> String {
    match resource {
        "service" => "gents runtime service".to_owned(),
        "runtime" | "server" => "gents runtime".to_owned(),
        "node" => "gents".to_owned(),
        "request" => "gents utils debug request".to_owned(),
        "session" => "gents sessions".to_owned(),
        "mailbox" => "gents automation mailbox".to_owned(),
        "task" => "gents automation task".to_owned(),
        "goal" => "gents automation goal".to_owned(),
        "mcp-service" => "gents config mcp".to_owned(),
        "collection" => "gents utils data schema".to_owned(),
        resource => format!("gents config {resource}"),
    }
}

fn spelling<'a>(resource: &str, verb: &'a str) -> &'a str {
    match (resource, verb) {
        ("server", "run") => "server",
        ("skill", "update") => "add",
        ("collection", "update") => "apply",
        ("tools" | "agent" | "backend" | "profile", "update") => "set",
        ("backend" | "profile", "create") => "set",
        ("workspace-root", "publish") => "set",
        ("workspace-root", "remove") => "rm",
        ("request" | "session" | "mailbox" | "task" | "goal", verb) => verb,
        (_, "delete") => "rm",
        (_, verb) => verb,
    }
}

fn preview(resource: &str, verb: &str, target: Option<&str>) -> Option<String> {
    match (resource, verb) {
        ("pack", "install") => Some(format!(
            "gents config pack install {} --preview",
            target.unwrap_or("<ID>")
        )),
        ("pack", "wire") => Some(format!(
            "gents config pack wire {} --agent <AGENT_DID> --preview",
            target.unwrap_or("<ID>")
        )),
        ("skill", "import") => Some(format!(
            "gents config skill import --graphql <GRAPHQL_URL> --node-did <NODE_DID> {} --dry-run",
            target.unwrap_or("<PATH>")
        )),
        _ => None,
    }
}

fn inspect(resource: &str, target: Option<&str>) -> String {
    let placeholder = match resource {
        "node" => return "gents status".to_owned(),
        "p2p" => return "gents runtime p2p status".to_owned(),
        "pack" => return "gents config pack --help".to_owned(),
        "collection" => {
            return format!(
                "gents utils data query fields --collection {}",
                target.unwrap_or("<COLLECTION>")
            )
        }
        "skill" => {
            return format!(
                "gents config skill show --graphql <GRAPHQL_URL> --skill-id {}",
                target.unwrap_or("<SKILL_ID>")
            )
        }
        "request" => "<REQUEST_ID>",
        "session" => "<SESSION_ID>",
        "agent" => "<AGENT_DID>",
        "mailbox" => "<DOC_ID>",
        "task" => "<TASK_ID>",
        "goal" => {
            return format!(
                "gents automation goal show --session {}",
                target.unwrap_or("<SESSION_ID>")
            )
        }
        _ => "<ID>",
    };
    format!(
        "{} show {}",
        prefix(resource),
        target.unwrap_or(placeholder)
    )
}

fn list(resource: &str) -> String {
    match resource {
        "request" | "session" => "gents sessions list".to_owned(),
        "context" => {
            "gents utils data query find --collection AgentContext --field context_id".to_owned()
        }
        "skill" => {
            "gents config skill list --graphql <GRAPHQL_URL> --node-did <NODE_DID>".to_owned()
        }
        "p2p-template" => "gents runtime p2p templates list".to_owned(),
        resource => format!("{} list", prefix(resource)),
    }
}

#[cfg(test)]
mod tests {
    use clap::{error::ErrorKind, Parser as _};

    use super::*;
    use crate::cli::Cli;

    fn assert_command_parses(next: NextCall, target: Option<&str>) -> String {
        let rendered = command(next, target);
        let argv: Vec<&str> = rendered.split_whitespace().collect();
        match Cli::try_parse_from(&argv) {
            Ok(_) => rendered,
            Err(error) if error.kind() == ErrorKind::DisplayHelp => rendered,
            Err(error) => panic!(
                "next_call rendered unparseable CLI command `{rendered}` for {next:?}: {error}"
            ),
        }
    }

    #[test]
    fn every_operation_next_call_renders_a_parseable_grouped_command() {
        let cases: &[NextCall] = &[
            NextCall::VerbHelp {
                resource: "server",
                verb: "run",
            },
            NextCall::VerbHelp {
                resource: "service",
                verb: "update-status",
            },
            NextCall::Verb {
                resource: "node",
                verb: "status",
            },
            NextCall::Inspect { resource: "node" },
            NextCall::Inspect { resource: "p2p" },
            NextCall::List {
                resource: "p2p-template",
            },
            NextCall::VerbHelp {
                resource: "mcp-service",
                verb: "register",
            },
            NextCall::VerbHelp {
                resource: "mcp-service",
                verb: "delete",
            },
            NextCall::ResourceHelp {
                resource: "mcp-service",
            },
            NextCall::Inspect {
                resource: "mcp-service",
            },
            NextCall::List {
                resource: "mcp-service",
            },
            NextCall::Verb {
                resource: "backend",
                verb: "accounts",
            },
            NextCall::ResourceHelp {
                resource: "backend",
            },
            NextCall::VerbHelp {
                resource: "backend",
                verb: "create",
            },
            NextCall::VerbHelp {
                resource: "backend",
                verb: "update",
            },
            NextCall::List {
                resource: "backend",
            },
            NextCall::Inspect {
                resource: "backend",
            },
            NextCall::VerbHelp {
                resource: "profile",
                verb: "create",
            },
            NextCall::VerbHelp {
                resource: "profile",
                verb: "update",
            },
            NextCall::List {
                resource: "profile",
            },
            NextCall::Inspect {
                resource: "profile",
            },
            NextCall::List {
                resource: "context",
            },
            NextCall::ResourceHelp { resource: "agent" },
            NextCall::VerbHelp {
                resource: "agent",
                verb: "create",
            },
            NextCall::VerbHelp {
                resource: "agent",
                verb: "update",
            },
            NextCall::List { resource: "agent" },
            NextCall::Inspect { resource: "agent" },
            NextCall::VerbHelp {
                resource: "tools",
                verb: "update",
            },
            NextCall::VerbHelp {
                resource: "tools",
                verb: "delete",
            },
            NextCall::Inspect { resource: "tools" },
            NextCall::List { resource: "tools" },
            NextCall::VerbHelp {
                resource: "skill",
                verb: "import",
            },
            NextCall::VerbHelp {
                resource: "skill",
                verb: "update",
            },
            NextCall::VerbHelp {
                resource: "skill",
                verb: "delete",
            },
            NextCall::Inspect { resource: "skill" },
            NextCall::List { resource: "skill" },
            NextCall::VerbHelp {
                resource: "workspace-root",
                verb: "publish",
            },
            NextCall::VerbHelp {
                resource: "workspace-root",
                verb: "remove",
            },
            NextCall::VerbHelp {
                resource: "workspace-root",
                verb: "grant-reader",
            },
            NextCall::VerbHelp {
                resource: "workspace-root",
                verb: "revoke-reader",
            },
            NextCall::List {
                resource: "workspace-root",
            },
            NextCall::Inspect {
                resource: "workspace-root",
            },
            NextCall::List { resource: "pack" },
            NextCall::Inspect { resource: "pack" },
            NextCall::VerbHelp {
                resource: "pack",
                verb: "install",
            },
            NextCall::VerbHelp {
                resource: "pack",
                verb: "update",
            },
            NextCall::VerbHelp {
                resource: "pack",
                verb: "remove",
            },
            NextCall::VerbHelp {
                resource: "pack",
                verb: "wire",
            },
            NextCall::Preview {
                resource: "pack",
                verb: "install",
            },
            NextCall::Preview {
                resource: "pack",
                verb: "wire",
            },
            NextCall::Preview {
                resource: "skill",
                verb: "import",
            },
            NextCall::List { resource: "task" },
            NextCall::Inspect { resource: "task" },
            NextCall::VerbHelp {
                resource: "task",
                verb: "run",
            },
            NextCall::List {
                resource: "trigger",
            },
            NextCall::List {
                resource: "schedule",
            },
            NextCall::List {
                resource: "mailbox",
            },
            NextCall::Inspect {
                resource: "mailbox",
            },
            NextCall::VerbHelp {
                resource: "mailbox",
                verb: "reply",
            },
            NextCall::ResourceHelp {
                resource: "mailbox",
            },
            NextCall::List {
                resource: "session",
            },
            NextCall::Inspect {
                resource: "session",
            },
            NextCall::VerbHelp {
                resource: "session",
                verb: "fork",
            },
            NextCall::List {
                resource: "request",
            },
            NextCall::Inspect {
                resource: "request",
            },
            NextCall::VerbHelp {
                resource: "request",
                verb: "submit",
            },
            NextCall::Inspect { resource: "goal" },
            NextCall::VerbHelp {
                resource: "goal",
                verb: "start",
            },
            NextCall::VerbHelp {
                resource: "goal",
                verb: "set",
            },
            NextCall::VerbHelp {
                resource: "goal",
                verb: "policy",
            },
            NextCall::VerbHelp {
                resource: "goal",
                verb: "resume-request",
            },
            NextCall::VerbHelp {
                resource: "collection",
                verb: "update",
            },
            NextCall::Inspect {
                resource: "collection",
            },
        ];

        for next in cases {
            assert_command_parses(*next, None);
        }

        assert_eq!(
            command(
                NextCall::VerbHelp {
                    resource: "mcp-service",
                    verb: "register",
                },
                None,
            ),
            "gents config mcp register --help"
        );
        assert_eq!(
            command(
                NextCall::List {
                    resource: "context",
                },
                None,
            ),
            "gents utils data query find --collection AgentContext --field context_id"
        );
        assert_eq!(
            command(
                NextCall::VerbHelp {
                    resource: "collection",
                    verb: "update",
                },
                None,
            ),
            "gents utils data schema apply --help"
        );
        assert_eq!(
            command(
                NextCall::Inspect {
                    resource: "collection",
                },
                Some("Notes"),
            ),
            "gents utils data query fields --collection Notes"
        );
    }
}
