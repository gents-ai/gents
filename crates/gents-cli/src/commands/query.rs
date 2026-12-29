use anyhow::{Context, Result};
use gents_session::defra_tools::defra_query::{CollectionScope, DefraQueryParams};
#[cfg(test)]
use gents_store::config_client::GraphqlEndpoint;
use serde_json::{json, Value};

use crate::cli::args::QueryArgs;
use crate::print_json;

#[cfg(test)]
pub(crate) async fn run_defra_query(
    graphql: &GraphqlEndpoint,
    params: &DefraQueryParams,
    scope: &CollectionScope,
) -> Result<Value> {
    gents_session::defra_tools::defra_query::execute_command(
        &gents_store::config_client::ConfigAccess::Graphql(graphql.clone()),
        &params.clone().into(),
        scope,
    )
    .await
}

pub(crate) fn params_from_args(args: &QueryArgs) -> Result<(DefraQueryParams, CollectionScope)> {
    let filter = match args
        .filter
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(serde_json::from_str::<Value>(raw).context("parsing --filter as JSON")?),
        None => None,
    };
    let collection = args
        .collection
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_default()
        .to_owned();
    let params = DefraQueryParams {
        collection,
        filter,
        fields: args.fields.clone(),
        limit: args.limit,
    };
    let scope = if args.allow_collections.is_empty() {
        CollectionScope::all()
    } else {
        CollectionScope::restricted(args.allow_collections.clone())
    };
    Ok((params, scope))
}

pub(crate) async fn query(args: QueryArgs) -> Result<()> {
    let home = args.home.clone();
    let graphql = args.graphql.clone();
    let (command, scope) = command_from_args(args)?;
    let (access, _) = crate::resolve_config_access_for(
        home.as_deref(),
        graphql.as_deref(),
        Some("gents utils data query"),
    )
    .await?;
    let output =
        gents_session::defra_tools::defra_query::execute_command(&access, &command, &scope).await;
    crate::close_offline_access(access).await;
    print_json(&output?)?;
    Ok(())
}

fn command_from_args(
    args: QueryArgs,
) -> Result<(
    gents_session::defra_tools::defra_query::QueryParams,
    CollectionScope,
)> {
    let (params, scope) = params_from_args(&args)?;
    let mut command: gents_session::defra_tools::defra_query::QueryParams = params.into();
    if command.collection.as_deref().is_some_and(str::is_empty) {
        command.collection = None;
    }
    if let Some(verb) = args.verb {
        command.argv = vec![verb.clone()];
        if verb == "fields" || verb == "count" {
            command.options.remove("fields");
        }
        if verb == "help" {
            command.collection = None;
            command.options.clear();
        }
    }
    let verb = command.argv.first().map(String::as_str).unwrap_or("find");
    if !matches!(verb, "fields" | "help") && command.collection.is_none() {
        anyhow::bail!(
            "--collection is required for `gents utils data query {verb}`; run `gents utils data query fields` to list visible collections"
        );
    }
    if let Some(mode) = args.mode {
        command.options.insert("mode".into(), json!(mode));
    }
    if let Some(order) = args.order {
        command.options.insert(
            "order".into(),
            serde_json::from_str(&order).context("parsing --order as JSON")?,
        );
    }
    if let Some(offset) = args.offset {
        command.options.insert("offset".into(), json!(offset));
    }
    if let Some(page) = args.field_page {
        command.options.insert(
            "field_page".into(),
            serde_json::from_str(&page).context("parsing --field-page as JSON")?,
        );
    }
    if args.signer {
        command.options.insert("signer".into(), json!(true));
    }
    if let Some(text) = args.text {
        command.options.insert("text".into(), json!(text));
    }
    if !args.search_fields.is_empty() {
        command
            .options
            .insert("search_fields".into(), json!(args.search_fields));
    }
    Ok((command, scope))
}

#[cfg(test)]
mod tests {
    use gents_protocol::schemas::EVAL_VERDICT_NAME;

    use super::*;

    #[test]
    fn query_search_cli_preserves_typed_search_options() {
        use crate::cli::args::{Cli, Command, DataCommand, UtilsCommand};
        use clap::Parser;
        let cli = Cli::try_parse_from([
            "gents",
            "utils",
            "data",
            "query",
            "search",
            "--collection",
            "AdmiralReport",
            "--field",
            "name",
            "--search-field",
            "duty",
            "--search-field",
            "rank",
            "--text",
            "antisubmarine \"U-boats\"",
            "--limit",
            "1",
            "--allow-collection",
            "AdmiralReport",
        ])
        .unwrap();
        let Some(Command::Utils {
            command:
                UtilsCommand::Data {
                    command: DataCommand::Query(args),
                },
        }) = cli.command
        else {
            panic!("expected query")
        };
        let (params, scope) = command_from_args(args).unwrap();
        assert_eq!(params.argv, ["search"]);
        assert_eq!(params.collection.as_deref(), Some("AdmiralReport"));
        assert_eq!(params.options["fields"], json!(["name"]));
        assert_eq!(params.options["search_fields"], json!(["duty", "rank"]));
        assert_eq!(params.options["text"], json!("antisubmarine \"U-boats\""));
        assert_eq!(params.options["limit"], 1);
        assert!(scope.ensure_allowed("AdmiralReport").is_ok());
        assert!(scope.ensure_allowed("OtherReport").is_err());
    }

    #[test]
    fn query_field_page_preserves_continuation_and_filter() {
        use crate::cli::args::{Cli, Command, DataCommand, UtilsCommand};
        use clap::Parser;
        let cli = Cli::try_parse_from([
            "gents",
            "utils",
            "data",
            "query",
            "find",
            "--collection",
            "Record",
            "--field",
            "body",
            "--filter",
            r#"{"kind":{"_eq":"note"}}"#,
            "--field-page",
            r#"{"doc_id":"doc","field":"body","offset_bytes":2000,"expected_hash":"sha256:abc"}"#,
        ])
        .unwrap();
        let Some(Command::Utils {
            command:
                UtilsCommand::Data {
                    command: DataCommand::Query(args),
                },
        }) = cli.command
        else {
            panic!("expected query")
        };
        let (command, _) = command_from_args(args).unwrap();
        assert_eq!(command.options["filter"], json!({"kind":{"_eq":"note"}}));
        assert_eq!(
            command.options["field_page"],
            json!({
                "doc_id":"doc", "field":"body", "offset_bytes":2000, "expected_hash":"sha256:abc"
            })
        );
    }

    #[test]
    fn query_field_page_rejects_invalid_json() {
        let mut args = protected_args(vec!["body".into()]);
        args.field_page = Some("{".into());
        let error = command_from_args(args).unwrap_err();
        assert!(format!("{error:#}").contains("parsing --field-page as JSON"));
    }

    fn protected_args(fields: Vec<String>) -> QueryArgs {
        QueryArgs {
            text: None,
            search_fields: Vec::new(),
            verb: None,
            mode: None,
            order: None,
            offset: None,
            home: None,
            graphql: Some("http://127.0.0.1:1/api/v0/graphql".into()),
            collection: Some(EVAL_VERDICT_NAME.into()),
            fields,
            filter: None,
            field_page: None,
            signer: false,
            limit: None,
            allow_collections: Vec::new(),
        }
    }

    #[test]
    fn query_fields_without_collection_passes_none_for_discovery() {
        use crate::cli::args::{Cli, Command, DataCommand, UtilsCommand};
        use clap::Parser;
        let cli = Cli::try_parse_from(["gents", "utils", "data", "query", "fields"]).unwrap();
        let Some(Command::Utils {
            command:
                UtilsCommand::Data {
                    command: DataCommand::Query(args),
                },
        }) = cli.command
        else {
            panic!("expected query")
        };
        let (command, _) = command_from_args(args).unwrap();
        assert_eq!(command.argv, ["fields"]);
        assert_eq!(command.collection, None);
        assert!(!command.options.contains_key("fields"));
    }

    #[test]
    fn query_find_without_collection_gives_cli_error_not_llm_tool_syntax() {
        use crate::cli::args::{Cli, Command, DataCommand, UtilsCommand};
        use clap::Parser;
        let cli = Cli::try_parse_from(["gents", "utils", "data", "query", "find"]).unwrap();
        let Some(Command::Utils {
            command:
                UtilsCommand::Data {
                    command: DataCommand::Query(args),
                },
        }) = cli.command
        else {
            panic!("expected query")
        };
        let error = command_from_args(args).unwrap_err().to_string();
        assert!(error.contains("gents utils data query fields"), "{error}");
        assert!(!error.contains(r#"db {"argv""#), "{error}");
    }

    #[nuclei::test]
    async fn refuses_a_protected_collection_under_the_default_scope() {
        let args = protected_args(vec!["verdict_id".into()]);
        let (params, scope) = params_from_args(&args).expect("args parse");
        assert!(scope.is_unrestricted(), "no --allow-collection means all");

        let error = run_defra_query(
            &gents_store::config_client::GraphqlEndpoint::anonymous(
                "http://127.0.0.1:1/api/v0/graphql",
            ),
            &params,
            &scope,
        )
        .await
        .expect_err("EvalVerdict must never be readable through `gents utils data query`");
        let message = format!("{error:#}");
        assert!(message.contains(EVAL_VERDICT_NAME), "{message}");
        assert!(message.contains("protected"), "{message}");
    }

    #[nuclei::test]
    async fn refuses_discovery_of_a_protected_collection() {
        let args = protected_args(vec!["*".into()]);
        let (params, scope) = params_from_args(&args).expect("args parse");
        assert!(params.is_discovery(), "a lone `*` is the discovery request");

        let error = run_defra_query(
            &gents_store::config_client::GraphqlEndpoint::anonymous(
                "http://127.0.0.1:1/api/v0/graphql",
            ),
            &params,
            &scope,
        )
        .await
        .expect_err("a protected collection's field inventory must stay unlisted");
        let message = format!("{error:#}");
        assert!(message.contains(EVAL_VERDICT_NAME), "{message}");
        assert!(message.contains("protected"), "{message}");
    }
}
