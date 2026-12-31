use anyhow::{Context, Result};
use gents_protocol::operations::session::{
    RetentionPlanInput, SessionAccessInput, SessionAccessListInput, SessionAccessRole,
    SessionEntry, SessionForkBoundary, SessionForkInput, SessionHistoryInput, SessionHistoryPage,
    SessionListInput, SessionRef,
};
use serde_json::json;

use crate::cli::args::{
    ConfigShowArgs, SessionAccessArgs, SessionAccessCommand, SessionCommand, SessionForkArgs,
    SessionListArgs, SessionPruneArgs, SessionReindexArgs, SessionTranscriptArgs,
};
use crate::cli::output_format::{
    JsonOutputFormat, TableJsonNdjsonOutputFormat, TableJsonOutputFormat, TextJsonOutputFormat,
};
use crate::operation_failure::OperationFailure;
use crate::request_helpers::resolve_dual_id;
use crate::{close_offline_access, print_json, print_ndjson, resolve_config_access_for};
use gents_service::home_state::resolve_node_did;

pub(crate) async fn dispatch(command: SessionCommand) -> Result<()> {
    match command {
        SessionCommand::List(args) => session_list(args).await,
        SessionCommand::Show(args) => session_show(args).await,
        SessionCommand::Transcript(args) => session_transcript(args).await,
        SessionCommand::Fork(args) => session_fork(args).await,
        SessionCommand::Reindex(args) => session_reindex(args).await,
        SessionCommand::Prune(args) => session_prune(args).await,
        SessionCommand::Access { command } => session_access(command).await,
    }
}

fn session_access_role(value: &str) -> Result<SessionAccessRole> {
    SessionAccessRole::parse(value)
        .with_context(|| format!("unknown session access role {value:?}"))
}

async fn session_access(command: SessionAccessCommand) -> Result<()> {
    match command {
        SessionAccessCommand::Grant(args) => {
            let (access, input) = session_access_target(args).await?;
            let receipt = gents_session::operations::session_access::grant(&access, &input)
                .await
                .map_err(OperationFailure::from)?;
            print_json(&receipt)
        }
        SessionAccessCommand::Revoke(args) => {
            let (access, input) = session_access_target(args).await?;
            let receipt = gents_session::operations::session_access::revoke(&access, &input)
                .await
                .map_err(OperationFailure::from)?;
            print_json(&receipt)
        }
        SessionAccessCommand::List(args) => {
            let session = match args.session.as_deref() {
                Some(session_id) => Some(SessionRef {
                    node_did: resolve_node_did(args.home.as_deref(), args.node_did.as_deref())?,
                    session_id: session_id.to_owned(),
                    requester_did: args.requester_did,
                }),
                None => None,
            };
            let (access, _) = resolve_config_access_for(
                args.home.as_deref(),
                args.graphql.as_deref(),
                Some("gents sessions access"),
            )
            .await?;
            let grants = gents_session::operations::session_access::list(
                &access,
                &SessionAccessListInput {
                    session,
                    include_revoked: args.include_revoked,
                },
            )
            .await
            .map_err(OperationFailure::from);
            close_offline_access(access).await;
            let grants = grants?;
            print_json(&json!({"count": grants.len(), "items": grants}))
        }
    }
}

async fn session_access_target(
    args: SessionAccessArgs,
) -> Result<(gents_store::config_client::ConfigAccess, SessionAccessInput)> {
    let role = session_access_role(&args.role)?;
    let node_did = resolve_node_did(args.home.as_deref(), args.node_did.as_deref())?;
    let (access, _) = resolve_config_access_for(
        args.home.as_deref(),
        args.graphql.as_deref(),
        Some("gents sessions access"),
    )
    .await?;
    if access.local_node().is_some() {
        close_offline_access(access).await;
        anyhow::bail!(
            "start `gents runtime server` for this home or pass --graphql to manage session access"
        );
    }
    Ok((
        access,
        SessionAccessInput {
            session: SessionRef {
                node_did,
                session_id: args.session,
                requester_did: args.requester_did,
            },
            subject_did: args.subject_did,
            role,
        },
    ))
}

async fn session_prune(args: SessionPruneArgs) -> Result<()> {
    anyhow::ensure!(
        args.dry_run || args.delete,
        "say what to do: --dry-run shows the list, --delete deletes the listed sessions for good"
    );
    let (access, _) = resolve_config_access_for(
        args.home.as_deref(),
        args.graphql.as_deref(),
        Some("gents sessions prune"),
    )
    .await
    .context("resolving access for session prune")?;
    let node_did = super::config::binding::resolve_target_node_did(
        None,
        args.graphql
            .as_ref()
            .map(|_| crate::cli::ManifestNodeDidBindingArg::Live),
        args.home.as_deref(),
        args.graphql.as_deref(),
        Some(&access),
    )
    .await
    .context("resolving session prune node")?;
    let input = RetentionPlanInput {
        node_did,
        older_than_secs: args.older_than.as_secs(),
        now: u64::try_from(chrono::Utc::now().timestamp())?,
        include_kept: args.all,
    };
    let result = if args.delete {
        prune_listed(&access, &input).await
    } else {
        gents_session::operations::retention::plan(&access, &input)
            .await
            .map_err(OperationFailure::from)
            .map_err(anyhow::Error::from)
            .and_then(|plan| Ok(serde_json::to_value(plan)?))
    };
    close_offline_access(access).await;
    print_json(&result?)
}

async fn prune_listed(
    access: &gents_store::config_client::ConfigAccess,
    input: &RetentionPlanInput,
) -> Result<serde_json::Value> {
    // An offline access also has an endpoint, but only a running node serves the removal.
    let gents_store::config_client::ConfigAccess::Graphql(endpoint) = access else {
        anyhow::bail!(
            "deleting sessions needs the running node; start it with `gents runtime server`"
        );
    };
    let plan = gents_session::operations::retention::plan(access, input)
        .await
        .map_err(OperationFailure::from)?;
    let listed: Vec<String> = plan
        .sessions
        .into_iter()
        .filter(|row| row.delete)
        .map(|row| row.session_id)
        .collect();
    let removal = gents_session::operations::removal::remove(access, endpoint, input, &listed)
        .await
        .map_err(OperationFailure::from)?;
    Ok(serde_json::to_value(removal)?)
}

async fn session_list(args: SessionListArgs) -> Result<()> {
    let (access, _) = resolve_config_access_for(
        args.home.as_deref(),
        args.graphql.as_deref(),
        Some("gents sessions list"),
    )
    .await
    .context("resolving access for session list")?;
    let node_did = super::config::binding::resolve_target_node_did(
        None,
        args.graphql
            .as_ref()
            .map(|_| crate::cli::ManifestNodeDidBindingArg::Live),
        args.home.as_deref(),
        args.graphql.as_deref(),
        Some(&access),
    )
    .await
    .context("resolving session list node")?;
    let input = SessionListInput {
        node_did: Some(node_did),
        include_archived: args.include_archived,
        since: args.since,
        limit: (args.limit > 0).then_some(args.limit),
        ..Default::default()
    };
    let entries = gents_session::operations::session::list(&access, &input)
        .await
        .map_err(OperationFailure::from)?;
    close_offline_access(access).await;

    match args.output {
        TableJsonNdjsonOutputFormat::Json => print_json(&json!({
            "collection": "AgentSession",
            "count": entries.len(),
            "items": entries,
        })),
        TableJsonNdjsonOutputFormat::Table => {
            print_session_table(&entries);
            Ok(())
        }
        TableJsonNdjsonOutputFormat::Ndjson => {
            for entry in &entries {
                print_ndjson(&serde_json::to_value(entry)?)?;
            }
            Ok(())
        }
    }
}

async fn session_show(args: ConfigShowArgs) -> Result<()> {
    let id = resolve_dual_id(
        "session",
        "--id",
        args.id.as_deref(),
        args.id_flag.as_deref(),
    )?;
    let node_did = resolve_node_did(args.home.as_deref(), None)?;
    let (access, _) = resolve_config_access_for(
        args.home.as_deref(),
        args.graphql.as_deref(),
        Some("gents sessions show"),
    )
    .await
    .context("resolving access for session show")?;
    let reference = SessionRef {
        node_did,
        session_id: id,
        requester_did: None,
    };
    let entry = gents_session::operations::session::get(&access, &reference)
        .await
        .map_err(OperationFailure::from)?;
    close_offline_access(access).await;

    match args.output {
        JsonOutputFormat::Json => print_json(&entry),
    }
}

async fn session_transcript(args: SessionTranscriptArgs) -> Result<()> {
    let (access, _) = resolve_config_access_for(
        args.home.as_deref(),
        args.graphql.as_deref(),
        Some("gents sessions transcript"),
    )
    .await
    .context("resolving access for session transcript")?;
    let node_did = super::config::binding::resolve_target_node_did(
        None,
        args.graphql
            .as_ref()
            .map(|_| crate::cli::ManifestNodeDidBindingArg::Live),
        args.home.as_deref(),
        args.graphql.as_deref(),
        Some(&access),
    )
    .await
    .context("resolving session transcript node")?;
    let input = SessionHistoryInput {
        session: SessionRef {
            node_did,
            session_id: args.session_id,
            requester_did: None,
        },
        limit: args.limit,
        tail: args.tail,
        from_sequence: args.from_sequence,
        to_sequence: args.to_sequence,
        since: args.since,
        until: args.until,
        cursor: args.cursor,
        tool_output: false,
        details: false,
    };
    let page = gents_session::operations::session::history(&access, &input)
        .await
        .map_err(OperationFailure::from)?;
    close_offline_access(access).await;
    match args.output {
        TextJsonOutputFormat::Json => print_json(&page),
        TextJsonOutputFormat::Text => {
            print!("{}", transcript_text(&input, &page));
            Ok(())
        }
    }
}

fn transcript_text(input: &SessionHistoryInput, page: &SessionHistoryPage) -> String {
    let mut text = String::new();
    for message in &page.messages {
        text.push_str(&format!(
            "#{} {} {}\n",
            message.sequence, message.role, message.created_at
        ));
        for call in &message.tool_calls {
            text.push_str(&format!(
                "[tool: {}]\n",
                call["tool"].as_str().unwrap_or("unknown")
            ));
        }
        for result in &message.tool_results {
            text.push_str(&format!(
                "[tool result: {}, {}]\n",
                result["tool"].as_str().unwrap_or("unknown"),
                result["status"].as_str().unwrap_or("unknown")
            ));
        }
        if !message.text.is_empty() {
            text.push_str(&gents_desktop_core::ansi::strip_ansi(&message.text));
            text.push('\n');
        }
        if message.text_complete == Some(false) {
            text.push_str(&format!(
                "[cut here; for all of it, read on from: --from-sequence {0} --to-sequence {0}]\n",
                message.sequence
            ));
        }
        text.push('\n');
    }
    if let Some(older) = page.older_to_sequence {
        text.push_str(&format!("Older messages: --tail --to-sequence {older}"));
        if let Some(from) = input.from_sequence {
            text.push_str(&format!(" --from-sequence {from}"));
        }
        for (flag, time) in [("since", &input.since), ("until", &input.until)] {
            if let Some(time) = time {
                text.push_str(&format!(" --{flag} '{time}'"));
            }
        }
        text.push('\n');
    }
    if let Some(cursor) = &page.next_cursor {
        text.push_str(&format!(
            "More: the same range without --tail, with --cursor '{cursor}'\n"
        ));
    }
    text
}

async fn session_fork(args: SessionForkArgs) -> Result<()> {
    let node_did = resolve_node_did(args.home.as_deref(), args.node_did.as_deref())
        .context("resolving caller node_did")?;

    let (access, _) = resolve_config_access_for(
        args.home.as_deref(),
        args.graphql.as_deref(),
        Some("gents sessions fork"),
    )
    .await
    .context("resolving authenticated access for session fork")?;

    let input = SessionForkInput {
        source: SessionRef {
            node_did,
            session_id: args.from.clone(),
            requester_did: args.requester_did.clone(),
        },
        boundary: SessionForkBoundary::UserTurn(args.at_user_turn),
        target_agent_did: args.agent.clone(),
    };
    let receipt = gents_session::operations::session::fork(&access, &input)
        .await
        .map_err(OperationFailure::from)?;
    close_offline_access(access).await;
    let copied = receipt.copied;
    print_json(&json!({
        "session_id": receipt.session_id,
        "source_session_id": receipt.source_session_id,
        "fork_at_user_turn": args.at_user_turn,
        "copied_messages": copied.map(|copied| copied.messages),
        "copied_tool_calls": copied.map(|copied| copied.tool_calls),
        "copied_tool_results": copied.map(|copied| copied.tool_results),
        "copied_compaction_entries": copied.map(|copied| copied.compaction_entries),
    }))
}

async fn session_reindex(args: SessionReindexArgs) -> Result<()> {
    let (access, _) = resolve_config_access_for(
        args.home.as_deref(),
        args.graphql.as_deref(),
        Some("gents sessions reindex"),
    )
    .await
    .context("resolving access for session reindex")?;
    let node_did = match args.node_did.as_deref() {
        Some(did) => did.to_owned(),
        None => resolve_node_did(args.home.as_deref(), None)
            .context("resolving target node_did for session reindex")?,
    };
    let options = gents_tools::session_index::SessionIndexOptions {
        session_id: args.session.clone(),
        include_archived: args.include_archived,
        include_imported: args.include_imported,
        trigger: gents_tools::session_index::TriggerKind::ExplicitReindex,
    };
    let summary = gents_tools::session_index::reindex_sessions(&access, &node_did, &options)
        .await
        .context("reindexing native sessions")?;
    close_offline_access(access).await;

    match args.output {
        TableJsonOutputFormat::Json => print_json(&summary)?,
        TableJsonOutputFormat::Table => {
            println!(
                "scanned={} indexed={} deferred={} skipped={} messages={} chunks={} errors={}",
                summary.sessions_scanned,
                summary.sessions_indexed,
                summary.sessions_deferred,
                summary.sessions_skipped,
                summary.messages_indexed,
                summary.chunks_written,
                summary.errors.len()
            );
            for err in &summary.errors {
                eprintln!("error: {err}");
            }
        }
    }
    anyhow::ensure!(
        summary.errors.is_empty(),
        "session reindex completed with {} error(s)",
        summary.errors.len()
    );
    Ok(())
}

fn print_session_table(entries: &[SessionEntry]) {
    let headers = [
        "SESSION_ID",
        "STATE",
        "REQUESTS",
        "TURNS",
        "BUDGET",
        "END",
        "CREATED_AT",
    ];
    // A dash stands for a value the session has no row for yet, so a session
    // whose request has not been claimed still renders in its row.
    let rendered = entries
        .iter()
        .map(|entry| {
            [
                Some(entry.session.session_id.clone()),
                Some(entry.state.as_str().to_owned()),
                Some(entry.request_count.to_string()),
                Some(
                    entry
                        .turns_used
                        .map_or_else(|| "-".to_owned(), |used| used.to_string()),
                ),
                Some(
                    entry
                        .turn_budget
                        .map_or_else(|| "-".to_owned(), |budget| budget.to_string()),
                ),
                Some(entry.end_reason.clone().unwrap_or_else(|| "-".to_owned())),
                Some(entry.session.created_at.clone()),
            ]
        })
        .collect::<Vec<_>>();
    let widths = column_widths(&headers, &rendered);
    print_table_row(&headers, &widths);
    let separators = widths.map(|width| "-".repeat(width));
    let separator_cells = [
        separators[0].as_str(),
        separators[1].as_str(),
        separators[2].as_str(),
        separators[3].as_str(),
        separators[4].as_str(),
        separators[5].as_str(),
        separators[6].as_str(),
    ];
    print_table_row(&separator_cells, &widths);
    for row in rendered {
        let cells = [
            row[0].as_deref().unwrap_or(""),
            row[1].as_deref().unwrap_or(""),
            row[2].as_deref().unwrap_or(""),
            row[3].as_deref().unwrap_or(""),
            row[4].as_deref().unwrap_or(""),
            row[5].as_deref().unwrap_or(""),
            row[6].as_deref().unwrap_or(""),
        ];
        print_table_row(&cells, &widths);
    }
}

fn column_widths<const N: usize>(headers: &[&str; N], rows: &[[Option<String>; N]]) -> [usize; N] {
    std::array::from_fn(|index| {
        rows.iter()
            .filter_map(|row| row[index].as_ref().map(String::len))
            .chain(std::iter::once(headers[index].len()))
            .max()
            .unwrap_or(0)
    })
}

fn print_table_row<const N: usize>(cells: &[&str; N], widths: &[usize; N]) {
    for (index, cell) in cells.iter().enumerate() {
        if index > 0 {
            print!("  ");
        }
        print!("{cell:<width$}", width = widths[index]);
    }
    println!();
}
