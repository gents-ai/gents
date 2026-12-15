pub(crate) use gents_client_ops::next_call::command;

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use clap::{error::ErrorKind, Parser as _};
    use serde_json::Value;

    use gents_protocol::operations::NextCall;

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
