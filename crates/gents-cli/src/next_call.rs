use gents_protocol::operations::NextCall;

/// The CLI command line for the call an operation names. `target` is the
/// document the refused call addressed, when the caller knows it; it fills
/// the argument a preview or inspection takes.
pub(crate) fn command(next: NextCall, target: Option<&str>) -> String {
    match next {
        NextCall::VerbHelp {
            resource: "context",
            ..
        }
        | NextCall::ResourceHelp {
            resource: "context",
        } => "gents config agent --help".to_owned(),
        NextCall::VerbHelp {
            resource: "event-source",
            ..
        }
        | NextCall::ResourceHelp {
            resource: "event-source",
        } => "gents utils data query --help".to_owned(),
        NextCall::VerbHelp {
            resource: "mcp-service" | "trigger" | "schedule",
            verb: "delete",
        } => format!(
            "{} --help",
            prefix(match next {
                NextCall::VerbHelp { resource, .. } => resource,
                _ => unreachable!(),
            })
        ),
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
        NextCall::Verb {
            resource: "goal",
            verb: "start",
        } => format!(
            "gents automation goal start --session {} --objective <OBJECTIVE>",
            target.unwrap_or("<SESSION_ID>")
        ),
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
        ("backend", "discover") => "discover-models",
        ("tools" | "agent" | "backend" | "profile", "update") => "set",
        ("backend" | "profile", "create") => "set",
        ("workspace-root", "publish") => "set",
        ("backend" | "profile" | "workspace-root", "remove") => "rm",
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

fn query_collection(collection: &str, id_field: &str, target: Option<&str>) -> String {
    match target {
        Some(id) => {
            let filter = serde_json::json!({ id_field: { "_eq": id } }).to_string();
            let quoted = shlex::try_quote(&filter).unwrap_or(filter.as_str().into());
            format!(
                "gents utils data query find --collection {collection} --field {id_field} --filter {quoted}"
            )
        }
        None => format!("gents utils data query find --collection {collection} --field {id_field}"),
    }
}

fn inspect(resource: &str, target: Option<&str>) -> String {
    let placeholder = match resource {
        "node" => return "gents status".to_owned(),
        "p2p" => return "gents runtime p2p status".to_owned(),
        "pack" => return "gents config pack --help".to_owned(),
        "context" => return query_collection("AgentContext", "context_id", target),
        "event-source" => return query_collection("EventSource", "event_source_id", target),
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
        "context" => query_collection("AgentContext", "context_id", None),
        "event-source" => query_collection("EventSource", "event_source_id", None),
        "skill" => {
            "gents config skill list --graphql <GRAPHQL_URL> --node-did <NODE_DID>".to_owned()
        }
        "p2p-template" => "gents runtime p2p templates list".to_owned(),
        resource => format!("{} list", prefix(resource)),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use clap::{error::ErrorKind, Parser as _};
    use serde_json::Value;

    use super::*;
    use crate::cli::Cli;

    fn assert_command_parses(next: NextCall, target: Option<&str>) -> String {
        let rendered = command(next, target);
        let argv = shlex::split(&rendered)
            .unwrap_or_else(|| panic!("next_call rendered malformed shell words `{rendered}`"));
        match Cli::try_parse_from(&argv) {
            Ok(_) => rendered,
            Err(error) if error.kind() == ErrorKind::DisplayHelp => rendered,
            Err(error) => panic!(
                "next_call rendered unparseable CLI command `{rendered}` for {next:?} (target={target:?}): {error}"
            ),
        }
    }

    fn is_next_call_output(output: &Value) -> bool {
        let direct = output.get("struct").and_then(Value::as_str) == Some("NextCall");
        let optional = output
            .get("option")
            .and_then(|inner| inner.get("struct"))
            .and_then(Value::as_str)
            == Some("NextCall");
        direct || optional
    }

    fn decode_next_call(kind: &str, resource: &str, verb: Option<&str>) -> NextCall {
        let resource: &'static str = Box::leak(resource.to_owned().into_boxed_str());
        let verb = || -> &'static str {
            let value = verb.unwrap_or_else(|| {
                panic!("NextCall kind `{kind}` for resource `{resource}` missing verb")
            });
            Box::leak(value.to_owned().into_boxed_str())
        };
        match kind {
            "verb_help" => NextCall::VerbHelp {
                resource,
                verb: verb(),
            },
            "resource_help" => NextCall::ResourceHelp { resource },
            "inspect" => NextCall::Inspect { resource },
            "list" => NextCall::List { resource },
            "preview" => NextCall::Preview {
                resource,
                verb: verb(),
            },
            "verb" => NextCall::Verb {
                resource,
                verb: verb(),
            },
            other => panic!("unknown Lean NextCall kind `{other}`"),
        }
    }

    #[test]
    fn every_lean_operation_recovery_next_call_renders_a_parseable_grouped_command() {
        let snapshot: Value =
            gents_lean_contract::load_contract_snapshot().expect("load Lean contract snapshot");
        let families = snapshot["families"]
            .as_object()
            .expect("snapshot families object");

        let mut unique: BTreeSet<(String, String, Option<String>)> = BTreeSet::new();
        let mut recovery_families = 0usize;
        for (name, family) in families {
            if !name.starts_with("operation_recovery_") || !is_next_call_output(&family["output"]) {
                continue;
            }
            recovery_families += 1;
            let cases = family["cases"]
                .as_array()
                .unwrap_or_else(|| panic!("family {name} has no cases array"));
            for case in cases {
                let expected = &case["expected"];
                if expected.is_null() {
                    continue;
                }
                let kind = expected["kind"]
                    .as_str()
                    .unwrap_or_else(|| panic!("family {name} expected missing kind: {expected}"))
                    .to_owned();
                let resource = expected["resource"]
                    .as_str()
                    .unwrap_or_else(|| {
                        panic!("family {name} expected missing resource: {expected}")
                    })
                    .to_owned();
                let verb = expected["verb"].as_str().map(str::to_owned);
                unique.insert((kind, resource, verb));
            }
        }
        assert!(
            recovery_families >= 10,
            "expected operation_recovery_* NextCall families in Lean snapshot, found {recovery_families}"
        );
        assert!(
            !unique.is_empty(),
            "expected NextCall outputs from operation_recovery_* families"
        );

        for (kind, resource, verb) in &unique {
            let next = decode_next_call(kind, resource, verb.as_deref());
            assert_command_parses(next, None);
            assert_command_parses(next, Some("sample-id"));
        }

        // Direct CLI-only NextCall variants (install_repair, backend discover-models,
        // context/event-source/collection/mcp-service).
        for (next, target) in [
            (
                NextCall::VerbHelp {
                    resource: "server",
                    verb: "run",
                },
                None,
            ),
            (
                NextCall::VerbHelp {
                    resource: "service",
                    verb: "update-status",
                },
                None,
            ),
            (
                NextCall::Verb {
                    resource: "node",
                    verb: "status",
                },
                None,
            ),
            (
                NextCall::VerbHelp {
                    resource: "backend",
                    verb: "discover",
                },
                None,
            ),
            (
                NextCall::VerbHelp {
                    resource: "backend",
                    verb: "discover-models",
                },
                None,
            ),
            (
                NextCall::VerbHelp {
                    resource: "backend",
                    verb: "remove",
                },
                None,
            ),
            (
                NextCall::VerbHelp {
                    resource: "profile",
                    verb: "remove",
                },
                None,
            ),
            (
                NextCall::Verb {
                    resource: "goal",
                    verb: "start",
                },
                Some("session-42"),
            ),
            (
                NextCall::Inspect {
                    resource: "event-source",
                },
                Some("src-1"),
            ),
            (
                NextCall::List {
                    resource: "event-source",
                },
                None,
            ),
            (
                NextCall::ResourceHelp {
                    resource: "event-source",
                },
                None,
            ),
            (
                NextCall::VerbHelp {
                    resource: "event-source",
                    verb: "delete",
                },
                None,
            ),
            (
                NextCall::Inspect {
                    resource: "context",
                },
                Some("ctx-1"),
            ),
            (
                NextCall::ResourceHelp {
                    resource: "context",
                },
                None,
            ),
            (
                NextCall::VerbHelp {
                    resource: "context",
                    verb: "delete",
                },
                None,
            ),
            (
                NextCall::Preview {
                    resource: "skill",
                    verb: "import",
                },
                Some("./skills"),
            ),
        ] {
            assert_command_parses(next, target);
        }

        assert_eq!(
            command(
                NextCall::Verb {
                    resource: "goal",
                    verb: "start",
                },
                Some("session-42"),
            ),
            "gents automation goal start --session session-42 --objective <OBJECTIVE>"
        );
        assert_eq!(
            command(
                NextCall::VerbHelp {
                    resource: "backend",
                    verb: "discover",
                },
                None,
            ),
            "gents config backend discover-models --help"
        );
        assert_eq!(
            command(
                NextCall::VerbHelp {
                    resource: "backend",
                    verb: "remove",
                },
                None,
            ),
            "gents config backend rm --help"
        );
        assert_eq!(
            command(
                NextCall::VerbHelp {
                    resource: "profile",
                    verb: "remove",
                },
                None,
            ),
            "gents config profile rm --help"
        );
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
    }
}
