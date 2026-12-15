use std::collections::BTreeMap;

use anyhow::{Context, Result};
use gents_protocol::job::{JobReadError, JobState, JobView};
use gents_service::home_state::resolve_node_did;
use gents_store::config_client::ConfigAccess;
use gents_toolcalls::background::job::dispatch::split_address;
use gents_toolcalls::background::job::view::{
    list_jobs, load_job_view, JobFilter, JobKey, StateFilter,
};

use crate::access::resolve_config_access;
use crate::args::{JobPromoteArgs, OutputFormat};
use crate::report::print_json;

pub mod promote;

pub const ACTIVE_STATES: [JobState; 3] =
    [JobState::Running, JobState::Paused, JobState::AwaitingUser];
pub const ALL_STATES: [JobState; 7] = [
    JobState::Running,
    JobState::Paused,
    JobState::AwaitingUser,
    JobState::Completed,
    JobState::Failed,
    JobState::Cancelled,
    JobState::TimedOut,
];

/// A reader error as the command's error: its `Display` is the message, and an
/// unobservable row is "not found" with no retry.
pub fn read_error(error: JobReadError) -> anyhow::Error {
    match error {
        JobReadError::NotYetObservable => anyhow::anyhow!("not found: {error}"),
        error => anyhow::Error::new(error),
    }
}

pub async fn resolve_job(
    access: &ConfigAccess,
    actor: &str,
    selector: &str,
    session: Option<&str>,
) -> Result<JobView> {
    if let Some((session_id, tool_call_id)) = split_address(selector) {
        return load_job_view(
            access,
            None,
            JobKey::Address {
                session_id,
                tool_call_id,
            },
        )
        .await
        .map_err(read_error);
    }
    let views = list_jobs(
        access,
        &JobFilter {
            session_id: session.map(Into::into),
            state: StateFilter::States(ALL_STATES.to_vec()),
            plugin: None,
        },
    )
    .await
    .map_err(read_error)?;
    pick_job(&views, actor, selector, session).cloned()
}

/// An address, else a bare `tool_call_id` among the actor's rows, else a handle.
pub fn pick_job<'a>(
    views: &'a [JobView],
    actor: &str,
    selector: &str,
    session: Option<&str>,
) -> Result<&'a JobView> {
    if split_address(selector).is_some() {
        return views
            .iter()
            .find(|view| view.address == selector)
            .ok_or_else(|| not_found(selector));
    }
    let by_call: Vec<&JobView> = views
        .iter()
        .filter(|view| view.tool_call_id == selector && view.scope.node_did == actor)
        .collect();
    match by_call.as_slice() {
        [only] => return Ok(only),
        [] => {}
        _ => return Err(ambiguous(selector, &by_call)),
    }
    let named = views
        .iter()
        .filter(|view| view.handle == selector && session.is_none_or(|id| view.session_id == id));
    let candidates: Vec<&JobView> = if session.is_some() {
        named.collect()
    } else {
        let mut heads: BTreeMap<&str, &JobView> = BTreeMap::new();
        for view in named {
            let head = heads.entry(&view.pin.chain_root_doc_id).or_insert(view);
            if view.adopted_at > head.adopted_at {
                *head = view;
            }
        }
        heads
            .into_values()
            .filter(|view| ACTIVE_STATES.contains(&view.state))
            .collect()
    };
    let Some(latest) = candidates.iter().max_by_key(|view| view.adopted_at) else {
        return Err(not_found(selector));
    };
    if candidates
        .iter()
        .any(|view| view.session_id != latest.session_id)
    {
        return Err(ambiguous(selector, &candidates));
    }
    Ok(latest)
}

pub fn not_found(selector: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "not found: no job matches `{selector}`; list jobs with `gents automation job list`"
    )
}

fn ambiguous(selector: &str, candidates: &[&JobView]) -> anyhow::Error {
    let calls: Vec<String> = candidates
        .iter()
        .map(|view| format!("  gents automation job show {}", view.address))
        .collect();
    anyhow::anyhow!(
        "`{selector}` matches more than one job; show one with:\n{}",
        calls.join("\n")
    )
}

/// The `gents automation job` calls that follow a job in `state`. How a paused or failed
/// run is resumed is the plugin's own contract (its TOOL.md), not the host's.
pub fn next_calls(state: JobState, address: &str) -> Vec<String> {
    match state {
        JobState::Running => vec![
            format!("gents automation job watch {address}"),
            format!("gents automation job stop {address}"),
        ],
        JobState::Paused | JobState::AwaitingUser => vec![
            format!("gents automation job show {address}"),
            format!("gents automation job stop {address}"),
        ],
        JobState::Completed | JobState::Failed | JobState::Cancelled | JobState::TimedOut => {
            vec![format!("gents automation job show {address}")]
        }
    }
}

pub async fn job_promote_value(args: JobPromoteArgs) -> Result<serde_json::Value> {
    let report = job_promote_report(&args, false).await?;
    serde_json::to_value(&report).context("encoding promote report")
}

pub async fn job_promote(args: JobPromoteArgs) -> Result<()> {
    let format = args.output.ensure_supported(
        "automation job promote",
        &[OutputFormat::Text, OutputFormat::Json],
    )?;
    let report = job_promote_report(&args, format == OutputFormat::Text).await?;
    match format {
        OutputFormat::Json => print_json(&report),
        _ => {
            println!(
                "promoted: {}; call it with args and agent_budget",
                report.plugin
            );
            Ok(())
        }
    }
}

pub async fn job_promote_report(
    args: &JobPromoteArgs,
    text: bool,
) -> Result<promote::PromoteReport> {
    let actor = resolve_node_did(args.scope.home.as_deref(), args.scope.node_did.as_deref())
        .context("resolving job owner node_did")?;
    let (access, home) =
        resolve_config_access(args.scope.home.as_deref(), args.scope.graphql.as_deref()).await?;
    let result = promote::promote(
        &access,
        &home,
        &actor,
        &promote::PromoteRequest {
            selector: &args.selector,
            name: args.name.as_deref(),
            agent: args.agent.as_deref(),
            registry: args.registry.as_deref(),
        },
        &mut |step| {
            if text {
                println!("{}", step.name());
            }
        },
    )
    .await;
    if let Some(node) = access.local_node() {
        if let Err(error) = node.shutdown().await {
            tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "failed to shut down embedded node");
        }
    }
    result.map_err(|error| {
        let code = promote::refusal_code(&error);
        let error = anyhow::Error::new(error);
        match code {
            Some(code) => error.context(code),
            None => error,
        }
    })
}
