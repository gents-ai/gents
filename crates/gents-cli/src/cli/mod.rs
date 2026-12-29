pub(crate) mod args;
pub(crate) mod output_format {
    pub(crate) use gents_client_ops::args::{
        JsonOutputFormat, TableJsonNdjsonOutputFormat, TableJsonOutputFormat,
        TextJsonNdjsonOutputFormat, TextJsonOutputFormat,
    };
}
pub(crate) use args::*;

use clap::{error::ErrorKind, CommandFactory, Parser};
use std::ffi::OsString;

pub(crate) fn parse_cli(arguments: impl IntoIterator<Item = OsString>) -> Result<Cli, clap::Error> {
    let arguments: Vec<_> = arguments.into_iter().collect();
    Cli::try_parse_from(&arguments).map_err(|error| {
        command_suggestion(&arguments).map_or(error, |message| {
            Cli::command().error(ErrorKind::InvalidSubcommand, message)
        })
    })
}

fn command_suggestion(arguments: &[OsString]) -> Option<String> {
    let [_, word, subcommand, ..] = arguments else {
        return None;
    };
    let word = word.to_str()?;
    let subcommand = subcommand.to_str()?;
    let (group, resource) = match word {
        "agent" | "agents" => ("config", Some("agent")),
        "backend" | "backends" => ("config", Some("backend")),
        "session" => ("sessions", None),
        _ => return None,
    };
    let root = Cli::command();
    let command = root.find_subcommand(group)?;
    let command = match resource {
        Some(resource) => command.find_subcommand(resource)?,
        None => command,
    };
    command.find_subcommand(subcommand)?;
    let path = resource.map_or_else(
        || group.to_owned(),
        |resource| format!("{group} {resource}"),
    );
    Some(format!(
        "unknown command '{word} {subcommand}'. Did you mean `gents {path} {subcommand}`?"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_the_real_command_for_a_mistyped_command_path() {
        for (word, path) in [
            ("agents", "config agent"),
            ("session", "sessions"),
            ("backend", "config backend"),
        ] {
            let Err(error) = parse_cli(["gents", word, "list"].map(OsString::from)) else {
                panic!("a mistyped command was accepted");
            };
            assert_eq!(error.kind(), ErrorKind::InvalidSubcommand);
            assert!(error.to_string().contains(&format!("gents {path} list")));
        }
    }

    #[test]
    fn accepts_explicit_prompts_that_start_with_a_command_like_word() {
        assert!(parse_cli(["gents", "agents list"].map(OsString::from)).is_ok());
        assert!(parse_cli(["gents", "-p", "session list"].map(OsString::from)).is_ok());
    }

    fn output_possible_values(path: &[&str]) -> Vec<String> {
        let root = Cli::command();
        let mut command = &root;
        for segment in path {
            command = command
                .find_subcommand(segment)
                .unwrap_or_else(|| panic!("missing subcommand {segment} in {path:?}"));
        }
        let arg = command
            .get_arguments()
            .find(|arg| arg.get_long() == Some("output"))
            .unwrap_or_else(|| panic!("missing --output on {path:?}"));
        arg.get_possible_values()
            .into_iter()
            .map(|value| value.get_name().to_owned())
            .collect()
    }

    #[test]
    fn command_help_only_advertises_supported_output_formats() {
        assert_eq!(
            output_possible_values(&["sessions", "list"]),
            vec!["table", "json", "ndjson"]
        );
        assert_eq!(output_possible_values(&["sessions", "show"]), vec!["json"]);
        assert_eq!(
            output_possible_values(&["sessions", "reindex"]),
            vec!["table", "json"]
        );
        assert_eq!(output_possible_values(&["status"]), vec!["text", "json"]);
        assert_eq!(
            output_possible_values(&["automation", "job", "list"]),
            vec!["table", "json"]
        );
        assert_eq!(
            output_possible_values(&["automation", "job", "show"]),
            vec!["text", "json"]
        );
        assert_eq!(
            output_possible_values(&["automation", "job", "watch"]),
            vec!["text", "json", "ndjson"]
        );
        assert_eq!(
            output_possible_values(&["config", "pack", "install"]),
            vec!["json"]
        );
        assert_eq!(
            output_possible_values(&["runtime", "client-access", "list"]),
            vec!["table", "json"]
        );
        assert_eq!(
            output_possible_values(&["runtime", "client-access", "approve"]),
            vec!["text", "json"]
        );

        let mut stack = vec![(Vec::<String>::new(), Cli::command())];
        while let Some((prefix, command)) = stack.pop() {
            if let Some(arg) = command
                .get_arguments()
                .find(|arg| arg.get_long() == Some("output"))
            {
                let values: Vec<String> = arg
                    .get_possible_values()
                    .into_iter()
                    .map(|value| value.get_name().to_owned())
                    .collect();
                assert!(
                    !values.contains(&"tree".to_owned()),
                    "command {prefix:?} must not advertise unsupported format `tree`: {values:?}"
                );
            }
            for sub in command.get_subcommands() {
                let mut next = prefix.clone();
                next.push(sub.get_name().to_owned());
                stack.push((next, sub.clone()));
            }
        }
    }

    #[test]
    fn clap_rejects_unsupported_output_formats_and_accepts_sessions_list_ndjson() {
        assert!(
            parse_cli(["gents", "sessions", "list", "--output", "ndjson"].map(OsString::from))
                .is_ok()
        );
        for bad in [
            vec!["gents", "sessions", "list", "--output", "tree"],
            vec!["gents", "sessions", "list", "--output", "text"],
            vec!["gents", "status", "--output", "table"],
            vec!["gents", "sessions", "show", "s1", "--output", "table"],
        ] {
            let Err(err) = parse_cli(bad.iter().copied().map(OsString::from)) else {
                panic!("must reject {bad:?}");
            };
            assert_eq!(err.kind(), ErrorKind::InvalidValue, "{bad:?}: {err}");
        }
    }
}
