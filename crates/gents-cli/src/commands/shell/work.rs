use std::path::{Path, PathBuf};

use anyhow::Context as _;
use chrono::{DateTime, Local};
use gents_observe::job_view::view::{list_jobs, JobFilter, StateFilter};
use gents_protocol::job::{
    JobChildState, JobPauseReason, JobPhaseState, JobReadError, JobState, JobView,
};
use gents_protocol::operations::question::QuestionView;
use gents_protocol::question::QuestionResponse;
use gents_protocol::tool_call::ToolCallState;
use gents_session::plugin_approval::Request;
use gents_shell::source::{Answer, BackgroundCall, Job, JobEnd, Prompt};
use gents_store::config_client::{ConfigAccess, GraphqlEndpoint};

use crate::commands::background::{load_background_tool_calls, BackgroundToolCallRow};

/// This home's GraphQL, read as the home's node.
#[derive(Clone)]
pub(super) struct Work {
    pub(super) endpoint: GraphqlEndpoint,
    pub(super) home: PathBuf,
}

impl Work {
    pub(super) fn access(&self) -> ConfigAccess {
        ConfigAccess::Graphql(self.endpoint.clone())
    }
}

/// Signs as this CLI's User. Never `resolve_config_access`: with no runtime
/// answering, it opens and claims the embedded store.
pub(super) async fn work_for(home: &Path) -> Result<Work, String> {
    let endpoint = gents_service::home_state::resolve_graphql_endpoint(None, Some(home))
        .await
        .map_err(|error| format!("{error:#}"))?;
    Ok(Work {
        endpoint,
        home: home.to_path_buf(),
    })
}

/// A saved remote node's GraphQL, signed as this CLI's User and bound to the DID this terminal
/// saved for it.
pub(super) async fn work_for_remote(
    home: &Path,
    node: &gents_protocol::runtime_connection::RuntimeConnection,
) -> Result<Work, String> {
    let endpoint =
        gents_service::home_state::remote_graphql_endpoint(home, &node.node_did, &node.graphql)
            .await
            .map_err(|error| format!("{error:#}"))?;
    Ok(Work {
        endpoint,
        home: home.to_path_buf(),
    })
}

/// Every job of each of `sessions`, ended ones too, a session's in the order the node lists them.
pub(super) async fn jobs(
    access: &ConfigAccess,
    sessions: &[String],
) -> Result<Vec<JobView>, JobReadError> {
    let mut jobs = Vec::new();
    for session in sessions {
        // ponytail: every finished run of each open session; add a limit if sessions keep hundreds
        let filter = JobFilter {
            session_id: Some(session.clone()),
            state: StateFilter::States(vec![
                JobState::Running,
                JobState::Paused,
                JobState::AwaitingUser,
                JobState::Completed,
                JobState::Failed,
                JobState::Cancelled,
                JobState::TimedOut,
            ]),
            plugin: None,
        };
        jobs.extend(list_jobs(access, &filter).await?);
    }
    Ok(jobs)
}

/// The pending and running background calls, as the desktop's Background view lists them.
pub(super) async fn background(
    access: &ConfigAccess,
) -> anyhow::Result<Vec<BackgroundToolCallRow>> {
    let nonterminal: Vec<&str> = ToolCallState::nonterminal()
        .map(ToolCallState::as_str)
        .collect();
    load_background_tool_calls(access, None, None, &nonterminal).await
}

pub(super) fn job(view: &JobView) -> Job {
    let name = match view.pin.plugin_ref.rsplit_once('/') {
        Some((_, name)) => name,
        None => &view.pin.script_id,
    };
    let progress = view.progress.as_ref();
    // A dynamic run's progress title is its script id; its handle reads better.
    let title = progress
        .map(|progress| progress.title.as_str())
        .filter(|title| !title.is_empty() && *title != view.pin.script_id)
        .unwrap_or(&view.handle);
    let ended = match view.state {
        JobState::Completed => Some(("finished", JobEnd::Done)),
        JobState::Failed => Some(("failed", JobEnd::Failed)),
        JobState::Cancelled => Some(("cancelled", JobEnd::Failed)),
        JobState::TimedOut => Some(("timed out", JobEnd::Failed)),
        JobState::Running | JobState::Paused | JobState::AwaitingUser => None,
    };
    let waiting = ended.is_none()
        && (view.state == JobState::AwaitingUser
            || progress
                .is_some_and(|progress| progress.pause_reason == Some(JobPauseReason::User)));
    let phases = progress.map_or(&[][..], |progress| &progress.phases);
    let status = if let Some((status, _)) = ended {
        status.to_string()
    } else if waiting {
        "waiting on you".to_string()
    } else if view.state == JobState::Paused {
        "paused".to_string()
    } else if phases.is_empty() && view.children.is_empty() {
        "running".to_string()
    } else if phases.is_empty() {
        let done = view
            .children
            .iter()
            .filter(|child| child.state == JobChildState::Completed)
            .count();
        format!("{done} of {} agents done", view.children.len())
    } else {
        let done = phases
            .iter()
            .filter(|phase| phase.state == JobPhaseState::Done)
            .count();
        let step = phases
            .iter()
            .position(|phase| phase.state == JobPhaseState::Active)
            .unwrap_or(done)
            .min(phases.len() - 1);
        format!(
            "{} · step {} of {}",
            phases[step].title,
            step + 1,
            phases.len()
        )
    };
    let marks = phases.iter().map(|phase| {
        let mark = match phase.state {
            JobPhaseState::Done => '✓',
            JobPhaseState::Active => '●',
            JobPhaseState::Pending => '○',
            JobPhaseState::Failed => '✗',
        };
        format!("{mark} {}", phase.title)
    });
    let children = progress
        .into_iter()
        .flat_map(|progress| &progress.active)
        .map(|child| format!("◆ {}", child.title));
    // A run that declares no phases has its agents as its steps, in slot order.
    let agents = view
        .children
        .iter()
        .filter(|_| phases.is_empty())
        .map(|child| {
            let mark = match child.state {
                JobChildState::Completed => '✓',
                JobChildState::Failed | JobChildState::Interrupted => '✗',
                JobChildState::Live => '●',
                JobChildState::Other => '○',
            };
            format!("{mark} {}", child.title)
        });
    Job {
        address: view.address.clone(),
        session: view.session_id.clone(),
        name: name.to_string(),
        title: title.to_string(),
        status,
        waiting,
        ended: ended.map(|(_, end)| end),
        detail: marks.chain(children).chain(agents).collect(),
    }
}

/// Only pending and running calls are read, so none is done. The start time, unlike an
/// elapsed time, stays true between reads.
pub(super) fn background_call(row: &BackgroundToolCallRow) -> BackgroundCall {
    let started = row
        .started_at
        .as_deref()
        .and_then(|stamp| DateTime::parse_from_rfc3339(stamp).ok());
    let status = match started {
        Some(started) => format!("running since {}", clock(started.with_timezone(&Local))),
        None => "pending".to_string(),
    };
    BackgroundCall {
        session: row.session_id.clone().unwrap_or_default(),
        name: row.tool_name.clone().unwrap_or_default(),
        status,
        done: false,
    }
}

pub(super) fn clock(time: DateTime<Local>) -> String {
    time.format("%H:%M").to_string()
}

/// Formats originating provenance for an approval shown outside its own session tab.
fn origin_summary(request: &Request, origin: &super::approvals::PromptOrigin) -> String {
    let folder = request
        .binding()
        .map(|binding| binding.scope.workspace.path.display().to_string());
    let head = match (origin.session.as_deref(), origin.agent.as_deref()) {
        (Some(session), Some(agent)) => format!("From session {session} ({agent})"),
        (Some(session), None) => format!("From session {session}"),
        (None, Some(agent)) => format!("From {agent} (no session)"),
        (None, None) => "Background approval (no session)".to_owned(),
    };
    match folder {
        Some(folder) => format!("{head} — {folder}"),
        None => head,
    }
}

/// A tool approval as the prompt that answers it. It has no dismissal: denying it is one.
fn approval(request: &Request, origin: Option<&super::approvals::PromptOrigin>) -> Prompt {
    let action = request.binding().map(|binding| &binding.action);
    let changes = action.is_some_and(gents_tools::native::previews_file_mutation);
    Prompt {
        item: request.id.clone(),
        kind: "approval".to_string(),
        title: request.prompt(),
        summary: origin.map(|origin| origin_summary(request, origin)),
        answer: Answer::Approve {
            tool: request.tool_call_doc_id.clone(),
            always: super::approvals::always_for(request, origin).map(|(_, covers)| covers),
            diff: changes && request.tool_call_doc_id.is_some(),
        },
    }
}

/// When `request` was asked, as a document's times are written.
fn asked_at(request: &Request) -> String {
    let at = i64::try_from(request.created_at_ms).ok();
    let at = at.and_then(DateTime::from_timestamp_millis);
    at.map(|at| at.to_rfc3339()).unwrap_or_default()
}

/// Orders by when each was asked, so one that arrives later waits behind the one being
/// answered.
fn oldest_first<T>(mut asked: Vec<(String, T)>) -> Vec<T> {
    asked.sort_by_key(|(at, _)| DateTime::parse_from_rfc3339(at).ok());
    asked.into_iter().map(|(_, asked)| asked).collect()
}

/// The diff the file change `request` asks about would make, from its call's recorded arguments
/// and the file as it is now.
pub(super) async fn approval_diff(
    access: &ConfigAccess,
    node: &str,
    requester: Option<&str>,
    request: Request,
) -> anyhow::Result<String> {
    use gents_observe::observe::run_timeline_fetch::load_accepted_tool_calls;
    let session = request
        .session_id
        .as_deref()
        .context("it names no session")?;
    let call = request.tool_call_doc_id.clone();
    let call = call.context("it names no tool call")?;
    let calls = load_accepted_tool_calls(access, node, session, requester, &[call]).await?;
    let call = calls
        .into_iter()
        .next()
        .context("its call is not recorded")?;
    nuclei::task::spawn_blocking(move || {
        let binding = request.binding().context("it changes no file")?;
        gents_tools::native::preview_file_mutation(&binding.action, &call.args)
    })
    .await
}

/// Formats originating provenance for a question shown outside its own session tab.
fn question_origin_summary(
    asked: &QuestionView,
    origin: Option<&super::approvals::PromptOrigin>,
) -> String {
    let Some(origin) = origin else {
        return asked.question.prompt.clone();
    };
    let head = match (origin.session.as_deref(), origin.agent.as_deref()) {
        (Some(session), Some(agent)) => format!("From session {session} ({agent})"),
        (Some(session), None) => format!("From session {session}"),
        (None, Some(agent)) => format!("From {agent}"),
        (None, None) => "Question".to_owned(),
    };
    format!("{head}\n{}", asked.question.prompt)
}

/// A core question as the prompt that answers it: chosen from its options or in words where it
/// takes them, and skipped only when it is optional.
pub(super) fn question_prompt(
    asked: &QuestionView,
    origin: Option<&super::approvals::PromptOrigin>,
) -> Prompt {
    let question = &asked.question;
    Prompt {
        item: asked.doc_id.clone(),
        kind: "ask".to_string(),
        title: asked.title.clone(),
        summary: Some(question_origin_summary(asked, origin)),
        answer: Answer::Choose {
            options: question
                .options
                .iter()
                .map(|option| option.label.clone())
                .collect(),
            multi_select: question.multi_select,
            free_text: question.allow_free_text,
            skip: question.optional,
        },
    }
}

/// Whether `question` belongs to neither an open session nor a tracked subagent
/// of an open session, so it must surface via `Update::GlobalPrompts`.
pub(super) fn question_is_unclaimed(
    question: &QuestionView,
    open: &rapidhash::RapidHashSet<String>,
    parents: &rapidhash::RapidHashMap<String, String>,
) -> bool {
    question.session_id.as_deref().is_none_or(|session| {
        !open.contains(session)
            && !parents
                .get(session)
                .is_some_and(|parent| open.contains(parent))
    })
}

/// Tool `approvals` and core `questions` matching `include_approval` / `include_question`,
/// oldest first, with optional originating provenance for prompts shown outside their own tab.
pub(super) fn prompts_where<PA, OA, PQ, OQ>(
    approvals: &[Request],
    questions: &[QuestionView],
    reader: &str,
    mut include_approval: PA,
    mut approval_origin: OA,
    mut include_question: PQ,
    mut question_origin: OQ,
) -> Vec<Prompt>
where
    PA: FnMut(&Request) -> bool,
    OA: FnMut(&Request) -> Option<super::approvals::PromptOrigin>,
    PQ: FnMut(&QuestionView) -> bool,
    OQ: FnMut(&QuestionView) -> Option<super::approvals::PromptOrigin>,
{
    let approvals = approvals
        .iter()
        .filter(|request| include_approval(request))
        .map(|request| {
            let origin = approval_origin(request);
            (asked_at(request), approval(request, origin.as_ref()))
        });
    let questions = questions
        .iter()
        .filter(|asked| asked.addressee_did == reader && include_question(asked))
        .map(|asked| {
            let origin = question_origin(asked);
            (
                asked.created_at.clone(),
                question_prompt(asked, origin.as_ref()),
            )
        });
    oldest_first(approvals.chain(questions).collect())
}

/// Whether `request` belongs to neither an open session nor a tracked subagent
/// of an open session, so it must surface via `Update::GlobalPrompts`.
pub(super) fn is_unclaimed(
    request: &Request,
    open: &rapidhash::RapidHashSet<String>,
    parents: &rapidhash::RapidHashMap<String, String>,
) -> bool {
    request.session_id.as_deref().is_none_or(|session| {
        !open.contains(session)
            && !parents
                .get(session)
                .is_some_and(|parent| open.contains(parent))
    })
}

/// `session`'s tool `approvals` and core `questions` put to `reader`, oldest first.
pub(super) fn prompts(
    approvals: &[Request],
    questions: &[QuestionView],
    reader: &str,
    session: &str,
) -> Vec<Prompt> {
    prompts_where(
        approvals,
        questions,
        reader,
        |request| request.session_id.as_deref() == Some(session),
        |_| None,
        |asked| asked.session_id.as_deref() == Some(session),
        |_| None,
    )
}

/// What the user typed or ticked, as the core question takes it: ticked options with the trimmed
/// text as their note; without ticks, options by number, `skip` where it may be skipped, or the
/// user's own words where it allows them.
pub(super) fn response_from(
    text: &str,
    picks: &[usize],
    asked: &QuestionView,
) -> Result<QuestionResponse, String> {
    let question = &asked.question;
    if !picks.is_empty() {
        let option_ids = picks
            .iter()
            .map(|at| question.options.get(*at).map(|option| option.id.clone()))
            .collect::<Option<Vec<_>>>()
            .ok_or("the options changed; pick again")?;
        let note = text.trim();
        return Ok(QuestionResponse {
            option_ids,
            free_text: (!note.is_empty()).then(|| note.to_string()),
            skip: false,
        });
    }
    if question.optional && text.trim().eq_ignore_ascii_case("skip") {
        return Ok(QuestionResponse {
            skip: true,
            ..Default::default()
        });
    }
    let count = question.options.len();
    let picked: Option<Vec<String>> = text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|token| !token.is_empty())
        .map(|token| {
            let at = token
                .parse::<usize>()
                .ok()
                .filter(|at| (1..=count).contains(at))?;
            Some(question.options[at - 1].id.clone())
        })
        .collect();
    match picked {
        Some(option_ids) if !option_ids.is_empty() => Ok(QuestionResponse {
            option_ids,
            ..Default::default()
        }),
        _ if question.allow_free_text => Ok(QuestionResponse {
            free_text: Some(text.to_string()),
            ..Default::default()
        }),
        _ => Err(format!("type 1-{count}")),
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use serde_json::{json, Value};

    use super::*;

    /// A job row as `list_jobs` returns it.
    fn view(state: &str, progress: Value) -> JobView {
        serde_json::from_value(json!({
            "address": "s1:call-1",
            "row_doc_id": "bae-1",
            "session_id": "s1",
            "tool_call_id": "call-1",
            "scope": { "session_id": "s1", "request_id": "r1", "node_did": "did:key:z6Mk" },
            "handle": "change-unit-7",
            "state": state,
            "pin": {
                "script_id": "change_unit",
                "origin": "installed",
                "engine_digest": "e1",
                "plugin_ref": "gents/change-unit",
                "agent_budget": 4,
                "cwd": "/srv",
                "chain_root_doc_id": "bae-1",
            },
            "progress": progress,
            "children": [],
            "created_at": 0,
            "adopted_at": 0,
        }))
        .expect("a job view")
    }

    fn progress(
        state: &str,
        pause_reason: Value,
        phases: &[(&str, &str)],
        active: &[&str],
    ) -> Value {
        let phases: Vec<_> = phases
            .iter()
            .map(|(title, state)| json!({ "title": title, "state": state }))
            .collect();
        let active: Vec<_> = active
            .iter()
            .map(|title| json!({ "slot": title, "title": title, "session_id": "c1" }))
            .collect();
        json!({
            "title": "cli ux",
            "state": state,
            "pause_reason": pause_reason,
            "phases": phases,
            "active": active,
            "spawned": 1,
            "budget": { "total": 4, "spent": 1, "remaining": 3 },
            "last_event": "",
            "observed_terminal_children": 0,
        })
    }

    const PHASES: &[(&str, &str)] = &[
        ("plan", "done"),
        ("edit", "done"),
        ("build", "active"),
        ("test", "pending"),
        ("review", "pending"),
    ];

    #[test]
    fn a_running_job_shows_its_active_phase_as_a_step() {
        let shown = job(&view(
            "running",
            progress("running", Value::Null, PHASES, &[]),
        ));

        assert_eq!(shown.address, "s1:call-1");
        assert_eq!(shown.session, "s1");
        assert_eq!(shown.name, "change-unit");
        assert_eq!(shown.title, "cli ux");
        assert_eq!(shown.status, "build · step 3 of 5");
        assert!(!shown.waiting);

        let between = [("plan", "done"), ("edit", "done"), ("test", "pending")];
        let next = job(&view(
            "running",
            progress("running", Value::Null, &between, &[]),
        ));
        assert_eq!(next.status, "test · step 3 of 3");
        let finished = [("plan", "done"), ("edit", "done")];
        let last = job(&view(
            "running",
            progress("running", Value::Null, &finished, &[]),
        ));
        assert_eq!(
            last.status, "edit · step 2 of 2",
            "the step is capped at the last"
        );
    }

    #[test]
    fn a_job_waiting_on_the_user_says_so() {
        let awaiting = job(&view(
            "awaiting_user",
            progress("awaiting_user", Value::Null, PHASES, &[]),
        ));
        let paused_for_you = job(&view(
            "paused",
            progress("paused", json!("user"), PHASES, &[]),
        ));
        let paused = job(&view(
            "paused",
            progress("paused", json!("back_off"), PHASES, &[]),
        ));

        for waiting in [&awaiting, &paused_for_you] {
            assert_eq!(waiting.status, "waiting on you");
            assert!(waiting.waiting);
        }
        assert_eq!(paused.status, "paused");
        assert!(!paused.waiting);
    }

    #[test]
    fn a_job_with_no_phases_shows_its_state() {
        let mut bare = view("running", Value::Null);
        bare.pin.plugin_ref = String::new();

        let shown = job(&bare);

        assert_eq!(shown.status, "running");
        assert_eq!(
            shown.name, "change_unit",
            "the script names a job with no plugin"
        );
        assert_eq!(
            shown.title, "change-unit-7",
            "the handle titles a job with no progress"
        );
        assert!(shown.detail.is_empty());
    }

    #[test]
    fn a_jobs_detail_lists_phases_then_active_children() {
        let phases = [
            ("plan", "done"),
            ("build", "active"),
            ("test", "pending"),
            ("lint", "failed"),
        ];
        let shown = job(&view(
            "running",
            progress("running", Value::Null, &phases, &["scout", "fixer"]),
        ));

        assert_eq!(
            shown.detail,
            [
                "✓ plan",
                "● build",
                "○ test",
                "✗ lint",
                "◆ scout",
                "◆ fixer"
            ]
        );
    }

    #[test]
    fn a_background_call_shows_when_it_started() {
        let row = |started_at: Option<String>| BackgroundToolCallRow {
            request_id: Some("r1".to_string()),
            tool_call_id: Some("call-1".to_string()),
            tool_name: Some("bash".to_string()),
            status: None,
            lifecycle_state: Some("running".to_string()),
            await_mode: Some("background".to_string()),
            started_at,
            session_id: None,
        };
        let started = Local.with_ymd_and_hms(2026, 11, 5, 9, 7, 30).unwrap();

        let running = background_call(&row(Some(started.to_utc().to_rfc3339())));
        let pending = background_call(&row(None));

        assert_eq!(running.status, "running since 09:07");
        assert_eq!(
            (pending.name.as_str(), pending.status.as_str()),
            ("bash", "pending")
        );
        assert!(!running.done && !pending.done);
        assert_eq!(clock(started), "09:07");
    }

    /// A stale pause for the user leaves an ended run ended, and its steps stay listed.
    #[test]
    fn a_run_without_phases_lists_its_agents_as_steps() {
        let child = |slot: &str, title: &str, state: &str| {
            serde_json::from_value(json!({
                "slot": slot, "attempt": 0, "session_id": "c", "request_id": "r",
                "state": state, "title": title,
                "usage": { "input": 0, "output": 0, "total": 0 },
                "duration_ms": 0, "target": "wf-read-only",
            }))
            .expect("a child row")
        };
        let mut progress = progress("running", Value::Null, &[], &[]);
        progress["title"] = json!("change_unit");
        let mut run = view("running", progress);
        run.children = vec![
            child("econ", "Zcash: economic lens", "completed"),
            child("social", "Zcash: social lens", "live"),
            child("crypto", "Zcash: cryptographic lens", "failed"),
        ];

        let shown = job(&run);

        assert_eq!(
            shown.title, "change-unit-7",
            "the handle, not the script id"
        );
        assert_eq!(shown.status, "1 of 3 agents done");
        let steps = [
            "✓ Zcash: economic lens",
            "● Zcash: social lens",
            "✗ Zcash: cryptographic lens",
        ];
        assert_eq!(shown.detail, steps);

        run.children.clear();
        assert_eq!(job(&run).status, "running");
        assert!(job(&run).detail.is_empty());
    }

    #[test]
    fn an_ended_job_says_how_it_ended() {
        let ends = [
            ("completed", "finished", JobEnd::Done),
            ("failed", "failed", JobEnd::Failed),
            ("cancelled", "cancelled", JobEnd::Failed),
            ("timed_out", "timed out", JobEnd::Failed),
        ];
        for (state, status, end) in ends {
            let shown = job(&view(
                state,
                progress(state, json!("user"), PHASES, &["scout"]),
            ));

            assert_eq!(shown.status, status, "{state}");
            assert_eq!(shown.ended, Some(end), "{state}");
            assert!(!shown.waiting, "{state}");
            let steps = [
                "✓ plan",
                "✓ edit",
                "● build",
                "○ test",
                "○ review",
                "◆ scout",
            ];
            assert_eq!(shown.detail, steps, "{state}");
        }
        let running = job(&view(
            "running",
            progress("running", Value::Null, PHASES, &[]),
        ));
        assert_eq!(running.ended, None);
    }

    #[test]
    fn a_background_call_keeps_its_session() {
        let row = |session: Value| -> BackgroundToolCallRow {
            let mut row = json!({
                "request_id": "r1",
                "tool_call_id": "call-1",
                "tool_name": "bash",
                "lifecycle_state": "running",
                "await_mode": "background",
            });
            if !session.is_null() {
                row["session_id"] = session;
            }
            serde_json::from_value(row).expect("a background row")
        };

        assert_eq!(background_call(&row(json!("s1"))).session, "s1");
        assert_eq!(
            background_call(&row(Value::Null)).session,
            "",
            "a row from before the field"
        );
    }

    #[test]
    fn approval_key_guard_matches_lean() {
        use gents_shell::app::prompt::{decide_approval_key, KeyDecision, PromptRenderMatch};

        #[derive(serde::Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum LeanMatch {
            NoActivePrompt,
            Unrendered,
            SamePrompt,
            DifferentPrompt,
        }

        #[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum LeanDecision {
            Authorize,
            DropUntilRedraw,
        }

        gents_lean_vocab::families::client_shell_approval_key_guard_decide_approval_key::replay::<
            LeanDecision,
            LeanMatch,
        >(|input| {
            let matched = match input.prompt_render_match {
                LeanMatch::NoActivePrompt => PromptRenderMatch::NoActivePrompt,
                LeanMatch::Unrendered => PromptRenderMatch::Unrendered,
                LeanMatch::SamePrompt => PromptRenderMatch::SamePrompt,
                LeanMatch::DifferentPrompt => PromptRenderMatch::DifferentPrompt,
            };
            match decide_approval_key(matched) {
                KeyDecision::Authorize => LeanDecision::Authorize,
                KeyDecision::DropUntilRedraw => LeanDecision::DropUntilRedraw,
            }
        });
    }

    #[test]
    fn prompts_where_surfaces_unclaimed_with_origin_and_excludes_open_and_subagents() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("notes.txt");
        std::fs::write(&target, "notes").unwrap();
        let resolved = gents_documents::plugin_allowed::Resolved {
            target: target.canonicalize().unwrap(),
            is_dir: false,
        };
        let make = |id: &str, session: Option<&str>, created_at_ms: u64| {
            let mut req = Request::new(
                "team/notes",
                &resolved,
                gents_protocol::operations::pack::BindAccess::ReadWrite,
                session.map(str::to_owned),
            );
            req.id = id.to_owned();
            req.created_at_ms = created_at_ms;
            req
        };
        let approvals = vec![
            make("open-req", Some("s-open"), 1_000),
            make("sub-req", Some("s-sub"), 1_500),
            make("closed-req", Some("s-closed"), 3_000),
            make("unscoped-req", None, 2_000),
        ];
        let mut open = rapidhash::RapidHashSet::default();
        open.insert("s-open".to_owned());
        let mut parents = rapidhash::RapidHashMap::default();
        parents.insert("s-sub".to_owned(), "s-open".to_owned());

        let open_prompts: Vec<_> = prompts(&approvals, &[], "u", "s-open")
            .into_iter()
            .map(|p| p.item)
            .collect();
        assert_eq!(open_prompts, vec!["open-req"]);

        let unclaimed = prompts_where(
            &approvals,
            &[],
            "u",
            |request| is_unclaimed(request, &open, &parents),
            |request| {
                Some(super::super::approvals::PromptOrigin {
                    agent: Some("Reviewer".to_owned()),
                    session: request.session_id.clone(),
                })
            },
            |_| false,
            |_| None,
        );
        let ids: Vec<_> = unclaimed.iter().map(|p| p.item.as_str()).collect();
        assert_eq!(ids, vec!["unscoped-req", "closed-req"]);
        assert_eq!(
            unclaimed[0].summary.as_deref(),
            Some("From Reviewer (no session)")
        );
        assert_eq!(
            unclaimed[1].summary.as_deref(),
            Some("From session s-closed (Reviewer)")
        );
    }

    fn core_question(
        id: &str,
        addressee: &str,
        session: &str,
        optional: bool,
        free_text: bool,
    ) -> QuestionView {
        serde_json::from_value(json!({
            "_docID": id,
            "node_did": "did:key:z",
            "asker_did": "a",
            "addressee_did": addressee,
            "status": "open",
            "title": format!("{id} title"),
            "question": {
                "prompt": "Which channel ships?",
                "options": [{ "id": "stable", "label": "Stable" }, { "id": "beta", "label": "Beta" }],
                "allow_free_text": free_text,
                "optional": optional,
            },
            "question_hash": "hash",
            "session_id": session,
            "request_id": "r1",
            "reply_agent_did": "a",
            "created_at": "2026-11-05T12:00:00Z",
            "updated_at": null,
            "answer": null,
        }))
        .expect("a question view")
    }

    #[test]
    fn text_or_ticks_answer_a_core_question() {
        let response = |option_ids: &[&str], free_text: Option<&str>, skip| QuestionResponse {
            option_ids: option_ids.iter().map(|id| id.to_string()).collect(),
            free_text: free_text.map(str::to_string),
            skip,
        };
        let single = core_question("q1", "u", "s1", false, false);
        assert_eq!(
            response_from("2", &[], &single),
            Ok(response(&["beta"], None, false))
        );
        assert_eq!(
            response_from("skip", &[], &single),
            Err("type 1-2".to_string()),
            "a required question is not skipped"
        );
        assert_eq!(
            response_from("SKIP", &[], &core_question("q2", "u", "s1", true, false)),
            Ok(response(&[], None, true))
        );
        assert_eq!(
            response_from(
                "ship beta",
                &[],
                &core_question("q3", "u", "s1", false, true)
            ),
            Ok(response(&[], Some("ship beta"), false))
        );
        assert_eq!(
            response_from(" after a day ", &[1], &single),
            Ok(response(&["beta"], Some("after a day"), false))
        );
        assert_eq!(
            response_from("", &[2], &single),
            Err("the options changed; pick again".to_string())
        );

        let two = response_from("1 2", &[], &single).expect("two numbers");
        let refused = gents_session::operations::question::prepare_reply(&single, two)
            .expect_err("a single choice");
        assert_eq!(
            refused.to_string(),
            "answer selects more than one option of a single-select question"
        );
    }
}
