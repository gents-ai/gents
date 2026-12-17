pub(crate) mod args;
pub(crate) mod output_format {
    pub(crate) use gents_client_ops::args::OutputFormat;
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
}
