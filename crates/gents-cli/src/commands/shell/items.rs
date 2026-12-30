use std::time::Instant;

use base64::Engine as _;
use chrono::{DateTime, Local, NaiveDate, Utc};
use gents_observe::client_inference::{AgentView, InferenceBackendView};
use gents_observe::client_projection::canonical_output::{
    project_canonical_message, terminal_tool_output, CanonicalMessageProjection,
};
use gents_observe::client_projection::query::SessionTranscriptQueryPage;
use gents_observe::client_projection::store::{session_summary_entries, ClientStore};
use gents_protocol::background_completion::is_background_completion_notification_message_key;
use gents_protocol::client_protocol::ClientTurnState;
use gents_protocol::file_changes::{FileImage, ToolFileChanges};
use gents_protocol::message::{AssistantContent, Message, ToolResultContent, UserContent};
use gents_protocol::node_readiness::{
    AgentReadinessEntry, AgentReadinessState, AgentReadinessUnavailableReason,
};
use gents_protocol::output::{
    MessageBlock, MessagePublication, MessageRole, PayloadPresentation, TranscriptMessage,
};
use gents_protocol::rendering::{command_streams, completion_metadata, CompletionMetadata};
use gents_protocol::row::{AgentRequestRow, AgentToolCallRow, CompactionEntryRow};
use gents_protocol::session::AgentSession;
use gents_protocol::tool_call::ToolCallState;
use gents_protocol::tool_names::{
    is_agent_new_call, is_process_spawn_call, is_session_message_call,
};
use gents_protocol::transcript::present_message;
use gents_shell::app::transcript::{clip, elapsed, ChatLine, Tool, ToolState};
use gents_shell::app::UNAVAILABLE_REASON_COLUMNS;
use gents_shell::sample::{Opens, RunState, Running, Tone};
use gents_shell::source::{Agent, Change, ChangeKind, Day, Readiness, Session, SessionState};
use rapidhash::{HashMapExt, RapidHashMap};
use serde_json::Value;

use gents_session::session::caused::CausedSession;

/// The node's root sessions, newest activity first. A session an agent started is listed
/// beside its parent instead, and an archived one not at all.
pub(super) fn sessions(store: &ClientStore, node: &str, today: NaiveDate) -> Vec<Session> {
    let entries = session_summary_entries(&store.sessions, &store.requests, node);
    let roots = entries.into_iter().filter(|entry| {
        let started = entry.session.provenance.as_ref();
        entry.session.archived_at.is_none() && started.is_none_or(|by| by.started_by.is_none())
    });
    roots
        .map(|entry| {
            let session = entry.session;
            let name = session_name(session).unwrap_or_else(untitled);
            let observation = session.observation.as_ref();
            let active = observation.map(|seen| seen.last_activity_at.as_str());
            Session {
                id: session.session_id.clone(),
                agent: session.agent_did.clone(),
                tab: name.clone(),
                name,
                day: day(active.unwrap_or(&session.created_at), today),
                state: match entry.turn_state {
                    Some(ClientTurnState::Running | ClientTurnState::WaitingForClaim) => {
                        SessionState::Active
                    }
                    Some(ClientTurnState::Failed) => SessionState::Error,
                    _ => SessionState::Idle,
                },
            }
        })
        .collect()
}

/// Where `session` stands after its latest turn, once that turn has its recap.
pub(super) fn recap(store: &ClientStore, node: &str, session: &str) -> Option<String> {
    store
        .sessions
        .iter()
        .filter(|row| row.node_did == node && row.session_id == session)
        .find_map(|row| {
            let observation = row.observation.as_ref()?;
            let recap = observation.recap.as_ref()?;
            let latest = observation.latest_request.as_ref()?;
            let text = clean(&recap.text);
            let text = text.trim();
            (latest.request_id == recap.request_id && !text.is_empty()).then(|| text.to_owned())
        })
}

/// The session's title, or the first line of its preview.
pub(super) fn session_name(session: &AgentSession) -> Option<String> {
    let title = session.title.as_ref().map(|title| title.text.as_str());
    let observation = session.observation.as_ref();
    named(title, observation.and_then(|seen| seen.preview.as_deref()))
}

/// `title`, or the first line of `preview`.
fn named(title: Option<&str>, preview: Option<&str>) -> Option<String> {
    let previewed = preview.and_then(|text| text.lines().next());
    [title, previewed]
        .into_iter()
        .flatten()
        .map(clean)
        .find(|name| !name.trim().is_empty())
}

fn untitled() -> String {
    "untitled".to_string()
}

pub(super) fn day(at: &str, today: NaiveDate) -> Day {
    let date = DateTime::parse_from_rfc3339(at).map(|at| at.with_timezone(&Local).date_naive());
    match date {
        Ok(date) if date == today => Day::Today,
        Ok(date) if Some(date) == today.pred_opt() => Day::Yesterday,
        _ => Day::Older,
    }
}

/// The enabled agents, the default first and marked so, each with what its readiness `entries`
/// say: whether it can run, its model, and the name of the backend in `backends` it runs on.
pub(super) fn agents(
    views: &[AgentView],
    entries: &[AgentReadinessEntry],
    backends: &[InferenceBackendView],
) -> Vec<Agent> {
    let enabled = views.iter().filter(|view| view.enabled);
    let (default, rest): (Vec<_>, Vec<_>) = enabled.partition(|view| view.is_default);
    default
        .iter()
        .chain(&rest)
        .map(|view| {
            let name = agent_name(view);
            let entry = entries
                .iter()
                .find(|entry| entry.agent_did == view.agent_did);
            let inference = entry.and_then(|entry| entry.effective_inference.as_ref());
            let backend = inference.and_then(|inference| inference.backend_id.as_ref());
            let backend = backend.and_then(|id| backends.iter().find(|row| row.backend_id == *id));
            let ready = readiness(entry);
            let (text, tone) = match (&ready, view.is_default) {
                (Readiness::Ready, true) => (format!(" {name:<12} default"), Tone::Plain),
                (Readiness::Ready, false) => (format!(" {name}"), Tone::Plain),
                (Readiness::SignedOut, _) => (format!(" {name:<12} signed out"), Tone::Warn),
                (Readiness::Unavailable(why), _) => (
                    format!(" {name:<12} {}", clip(why, UNAVAILABLE_REASON_COLUMNS)),
                    Tone::Warn,
                ),
            };
            Agent {
                id: view.agent_did.clone(),
                name,
                text,
                tone,
                model: inference.map(|inference| clean(&inference.model_name)),
                account: backend.and_then(|row| row.name.as_deref()).map(clean),
                role: view.description.as_deref().map(clean),
                ready,
            }
        })
        .collect()
}

/// A missing credential signs the agent out; any other reason, or no entry, leaves it
/// unavailable, saying why.
fn readiness(entry: Option<&AgentReadinessEntry>) -> Readiness {
    use AgentReadinessUnavailableReason::CredentialsRequired;
    match entry.map(|entry| (entry.state, entry.reason)) {
        Some((AgentReadinessState::Ready, _)) => Readiness::Ready,
        Some((_, Some(CredentialsRequired))) => Readiness::SignedOut,
        Some((_, Some(reason))) => Readiness::Unavailable(reason.public_message().to_string()),
        _ => Readiness::Unavailable("unavailable".to_string()),
    }
}

pub(super) fn agent_name(view: &AgentView) -> String {
    match clean(&view.display_name).trim() {
        "" => did_tail(&view.agent_did).to_string(),
        name => name.to_string(),
    }
}

fn did_tail(did: &str) -> &str {
    did.rsplit_once(':').map_or(did, |(_, tail)| tail)
}

/// A subagent's running row, named by its agent as the agent picker names agents. Its agent's
/// readiness is as `listed` to the shell.
pub(super) fn subagent(child: &CausedSession, agents: &[AgentView], listed: &[Agent]) -> Running {
    let agent = agents.iter().find(|view| view.agent_did == child.agent_did);
    let name = agent.map_or_else(|| did_tail(&child.agent_did).to_string(), agent_name);
    let signed_out = listed
        .iter()
        .find(|agent| agent.id == child.agent_did && agent.ready == Readiness::SignedOut);
    let latest = &child.latest;
    use gents_protocol::request_lifecycle::RequestLifecycleState as Request;
    // A request parked on its backend resumes when the model answers again, so it has not ended.
    let (status, state) = match (latest.lifecycle_state, signed_out) {
        (Some(state), Some(agent)) if !state.is_terminal() => {
            let status = match &agent.account {
                Some(account) => format!("signed out of {account}"),
                None => "signed out".to_string(),
            };
            (status, RunState::SignedOut)
        }
        (Some(Request::WaitingForBackend | Request::ResumingBackend), _) => {
            ("waiting for its model".to_string(), RunState::Working)
        }
        (Some(Request::Failed | Request::Dead), _) => {
            let stopped = match &latest.failure_reason {
                Some(why) => format!("stopped: {}", clean(why)),
                None => "stopped".to_string(),
            };
            (stopped, RunState::Failed)
        }
        (Some(state), _) if !state.is_terminal() => ("working".to_string(), RunState::Working),
        _ => (done(latest), RunState::Done),
    };
    Running {
        name,
        job: named(None, child.first.content.as_deref()).unwrap_or_else(untitled),
        status,
        state,
        opens: Opens::Agent(child.scope.session_id.clone()),
    }
}

/// The child's newest running tool call in the shell's row wording, or none
/// while it waits between calls or after it has finished.
pub(super) fn activity(page: &SessionTranscriptQueryPage, session: &str) -> Option<String> {
    let view = page.store.transcript(session);
    let tools: RapidHashMap<&str, &AgentToolCallRow> = view
        .tool_calls
        .iter()
        .filter_map(|tool| Some((tool.doc_id.as_deref()?, *tool)))
        .collect();
    let mut latest = None;
    for row in view.messages.iter().copied() {
        for block in &row.message.blocks {
            let MessageBlock::ToolCall {
                tool_call_doc_id,
                id,
                name,
                ..
            } = block
            else {
                continue;
            };
            let Some(tool) = tools.get(tool_call_doc_id.as_str()).copied() else {
                continue;
            };
            if matches!(
                state(tool),
                Some(ToolCallState::Pending | ToolCallState::Running)
            ) {
                latest = Some((row, tool, id.clone(), name.clone()));
            }
        }
    }
    let (row, tool, call, name) = latest?;
    let dependencies = &page.canonical_dependencies;
    let segments: Vec<_> = view
        .output_segments
        .iter()
        .map(|row| (*row).clone())
        .chain(dependencies.output_segments.iter().cloned())
        .collect();
    let arguments = match project_canonical_message(
        row,
        &segments,
        &dependencies.denied_segment_doc_ids,
        &dependencies.dependency_denials,
    ) {
        CanonicalMessageProjection::Ready(message) => tool_arguments(&message, &call),
        _ => Value::Null,
    };
    Some(tool_activity(&name, tool, &arguments))
}

fn tool_activity(name: &str, tool: &AgentToolCallRow, arguments: &Value) -> String {
    let short = name.rsplit_once('.').map_or(name, |(_, short)| short);
    let with = |verb: &str, subject: &str| match subject.trim().is_empty() {
        true => verb.to_string(),
        false => format!("{verb} {}", clean(subject)),
    };
    if is_session_message_call(name, arguments) {
        return with("working on", &first_prompt_line(name, arguments));
    }
    if is_process_spawn_call(name, arguments) {
        if let Some(subject) = subject(name, Some(tool), arguments) {
            return with("running", &subject);
        }
    }
    let text = |key: &str| arguments[key].as_str().unwrap_or_default();
    if FILE_TOOLS.contains(&short) {
        return with("editing", text("path"));
    }
    match short {
        "read" => with("reading", text("path")),
        "list_files" => with("listing", text("path")),
        "glob" => with("finding", text("pattern")),
        "grep" => with("searching", text("pattern")),
        "bash" | "gents_exec" | "exec_command" => with("running", &command(name, arguments)),
        _ => {
            let service = tool
                .selected_service_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("gents");
            let called = tool
                .selected_tool_name
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(short);
            with("running", &format!("{service} {called}"))
        }
    }
}

/// `done`, and how long the request ran from its creation to its end when both are known.
fn done(request: &AgentRequestRow) -> String {
    let at = |stamp: Option<&String>| DateTime::parse_from_rfc3339(stamp?).ok();
    let created = at(request.created_at.as_ref());
    let ended = at(request.terminalized_at.as_ref());
    let spent = ended
        .zip(created)
        .and_then(|(end, start)| (end - start).to_std().ok());
    match spent {
        Some(spent) => format!("done {}", elapsed(spent)),
        None => "done".to_string(),
    }
}

/// The lines of a request's opening message when a trigger or another session sent it: a row
/// naming who, then the message folded under it.
fn opening(request: &AgentRequestRow, body: &str, id: &str) -> Option<Vec<ChatLine>> {
    let content = request.content.as_deref()?;
    if clean(content).trim().is_empty() {
        return None;
    }
    let without_header = |header: &str| {
        body.strip_prefix(header)
            .and_then(|rest| rest.strip_prefix("\n\n"))
            .unwrap_or(body)
    };
    let (who, whole) =
        if let Some(trigger) = gents_observe::triggers::engine::trigger_display(request) {
            (
                format!(
                    "{} · {} → task {}",
                    trigger.kind, trigger.trigger_id, trigger.task_id
                ),
                without_header(trigger.header),
            )
        } else {
            let message = gents_session::request::lifecycle::session_message_display(request)?;
            let source = request.input.as_ref()?.started_by.as_ref()?;
            let signer = request.requester_did.as_deref()?;
            let agent = signer.strip_prefix(&format!("{}:", source.node_did));
            (
                format!(
                    "message from {} · session {}",
                    agent.unwrap_or(signer),
                    source.session_id
                ),
                without_header(message.header),
            )
        };
    let at = request.created_at.as_deref();
    let at = at.and_then(|at| DateTime::parse_from_rfc3339(at).ok());
    let at = at.map(|at| super::work::clock(at.with_timezone(&Local)));
    let row = match at {
        Some(at) => format!("{who} · {at}"),
        None => who,
    };
    let whole = ChatLine {
        under: Some(id.to_string()),
        ..shown_line(whole.to_string(), Tone::Label, format!("{id}/body"))
    };
    Some(vec![shown_line(row, Tone::Label, id.to_string()), whole])
}

/// An opened session's lines, and the sequence its next message takes.
#[derive(Debug, Default)]
pub(super) struct Transcript {
    pub(super) lines: Vec<ChatLine>,
    pub(super) next: u32,
}

/// The native file tools, the only ones whose file versions the runtime records.
const FILE_TOOLS: [&str; 2] = ["write", "edit"];

/// Each file edit of the page that has finished, as `(tool call, request)`: its recorded
/// changes can be read.
pub(super) fn finished_edits(
    page: &SessionTranscriptQueryPage,
    session: &str,
) -> Vec<(String, String)> {
    let view = page.store.transcript(session);
    let edits = view.tool_calls.into_iter().filter(|tool| {
        FILE_TOOLS.contains(&tool.tool_name.as_deref().unwrap_or_default())
            && state(tool) == Some(ToolCallState::Completed)
    });
    let ids = edits.filter_map(|tool| Some((tool.doc_id.clone()?, tool.request_id.clone()?)));
    ids.collect()
}

/// A recorded edit as the shell shows its changes, in turn `turn`.
pub(super) fn changes(recorded: &ToolFileChanges, turn: &str) -> Vec<Change> {
    let shown = recorded.changes.iter().map(|change| {
        let (before, after) = (text(&change.before), text(&change.after));
        let (kind, diff) = match (&change.before, &change.after) {
            (FileImage::Missing, _) => (ChangeKind::Add, after.unwrap_or_default()),
            (_, FileImage::Missing) => (ChangeKind::Delete, before.unwrap_or_default()),
            _ => match before.zip(after) {
                Some((before, after)) => (ChangeKind::Update, hunk(&before, &after)),
                None => (ChangeKind::Update, String::new()),
            },
        };
        Change::new(turn.to_string(), clean(&change.path), kind, clean(&diff))
    });
    shown.collect()
}

fn text(image: &FileImage) -> Option<String> {
    let FileImage::File { data, .. } = image else {
        return None;
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    String::from_utf8(bytes).ok()
}

/// One hunk from the first changed line to the last.
// ponytail: one hunk around every change; a line diff if edits far apart read poorly.
fn hunk(before: &str, after: &str) -> String {
    let (old, new): (Vec<_>, Vec<_>) = (before.lines().collect(), after.lines().collect());
    let head = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let (old_rest, new_rest) = (&old[head..], &new[head..]);
    let same = |(a, b): &(&&str, &&str)| a == b;
    let tail = old_rest
        .iter()
        .rev()
        .zip(new_rest.iter().rev())
        .take_while(same)
        .count();
    let removed = &old_rest[..old_rest.len() - tail];
    let added = &new_rest[..new_rest.len() - tail];
    let range = |count: usize| match count {
        0 => format!("{head},0"),
        1 => (head + 1).to_string(),
        _ => format!("{},{count}", head + 1),
    };
    let mut diff = format!("@@ -{} +{} @@\n", range(removed.len()), range(added.len()));
    for line in removed {
        diff.push_str(&format!("-{line}\n"));
    }
    for line in added {
        diff.push_str(&format!("+{line}\n"));
    }
    diff
}

fn state(tool: &AgentToolCallRow) -> Option<ToolCallState> {
    let state = tool.lifecycle_state.as_deref().map(str::trim);
    state.and_then(ToolCallState::from_persisted)
}

/// Every line carries an item id: `m{sequence}` for a message's text, so a running turn's live
/// text, shown under the sequence its message will take, is replaced by it. A line under an
/// item (its output, one changed path) has its own, because a line with an id the tab has seen
/// replaces that line.
pub(super) fn transcript(
    page: &SessionTranscriptQueryPage,
    compactions: &[CompactionEntryRow],
    session: &str,
    edits: &RapidHashMap<String, Option<Vec<Change>>>,
) -> Transcript {
    let view = page.store.transcript(session);
    let dependencies = &page.canonical_dependencies;
    let segments = view.output_segments.iter().map(|row| (*row).clone());
    let segments: Vec<_> = segments
        .chain(dependencies.output_segments.iter().cloned())
        .collect();
    let denied = &dependencies.denied_segment_doc_ids;
    let denials = &dependencies.dependency_denials;
    let tools: RapidHashMap<&str, &AgentToolCallRow> = view
        .tool_calls
        .iter()
        .filter_map(|tool| Some((tool.doc_id.as_deref()?, *tool)))
        .collect();
    let mut messages = view.messages;
    messages.sort_by_key(|row| row.message.sequence);
    // A compaction shows after the last message it compacted.
    let through =
        |entry: &&CompactionEntryRow| entry.compacted_through_sequence.unwrap_or(i64::MAX);
    let mut compacted = compactions.iter().collect::<Vec<_>>();
    compacted.sort_by_key(through);
    let mut compacted = compacted.into_iter().peekable();
    let mut lines = Vec::new();
    let mut names = RapidHashMap::new();
    let mut subjects: RapidHashMap<String, String> = RapidHashMap::new();
    let mut delivered = Vec::new();
    let requests: RapidHashMap<&str, &AgentRequestRow> = page
        .requests
        .iter()
        .filter_map(|request| Some((request.doc_id.as_deref()?, request)))
        .collect();
    let turn_targets: RapidHashMap<&str, &gents_protocol::served_target::ServedTurn> = page
        .turn_targets
        .iter()
        .map(|target| (target.request_id.as_str(), target))
        .collect();
    let worked_line = |turn: Option<&str>| {
        let request = turn.and_then(|done| requests.get(done)).copied();
        request.and_then(worked)
    };
    let target_lines = |turn: Option<&str>| -> Vec<ChatLine> {
        let target = turn
            .and_then(|doc| requests.get(doc))
            .and_then(|request| turn_targets.get(request.request_id.as_str()).copied())
            .or_else(|| turn.and_then(|doc| turn_targets.get(doc).copied()));
        let Some(target) = target else {
            return Vec::new();
        };
        let (text, tone) = match &target.notice {
            Some(notice) => (notice.clone(), Tone::Accent),
            None => (
                format!("via {} / {}", target.backend_id, target.model_name),
                Tone::Label,
            ),
        };
        vec![shown_line(
            text,
            tone,
            format!("{}/target", target.request_id),
        )]
    };
    let mut turn = None;
    for row in &messages {
        let request = row.message.request_doc_id.as_deref();
        if request != turn {
            lines.extend(target_lines(turn));
            lines.extend(worked_line(turn));
            turn = request;
        }
        let sequence = i64::from(row.message.sequence);
        while let Some(entry) = compacted.next_if(|entry| through(entry) < sequence) {
            lines.push(compaction(entry));
        }
        if gents_protocol::output::rows::is_runtime_context_key(&row.message.message_key) {
            continue;
        }
        let CanonicalMessageProjection::Ready(message) =
            project_canonical_message(row, &segments, denied, denials)
        else {
            continue;
        };
        let id = format!("m{}", row.message.sequence);
        let shown = present_message(&message);
        let reasoning = shown.reasoning_markdown.as_deref().map(clean);
        let body = clean(&shown.body_markdown);
        match row.message.role {
            MessageRole::User if shown.has_tool_results => {
                for block in &row.message.blocks {
                    let MessageBlock::ToolResult {
                        tool_call_doc_id,
                        id: call,
                        ..
                    } = block
                    else {
                        continue;
                    };
                    delivered.push(tool_call_doc_id.clone());
                    let command = tools.get(tool_call_doc_id.as_str()).copied();
                    let named = names.get(tool_call_doc_id).map(String::as_str);
                    if is_command(named.unwrap_or_default(), command) {
                        let result = tool_result(&message, call);
                        exited(&mut lines, tool_call_doc_id, &result);
                        lines.extend(output(tool_call_doc_id, &result));
                    }
                }
            }
            MessageRole::User
                if is_background_completion_notification_message_key(&row.message.message_key) =>
            {
                let Some((call, metadata)) = completion(&row.message) else {
                    continue;
                };
                let tool = tools.get(call.as_str()).copied();
                let parent = tool.and_then(|tool| tool.spawned_by_tool_call_doc_id.as_deref());
                let subject = subjects.get(&call).or_else(|| subjects.get(parent?));
                let subject = subject.unwrap_or(&metadata.tool_name);
                lines.extend(notice(&metadata, subject, &id));
                if let Some(tool) = tool {
                    if let Ok(Some(result)) = terminal_tool_output(tool, &segments, denied, denials)
                    {
                        lines.extend(output(&id, &result));
                    }
                }
                delivered.push(call);
            }
            MessageRole::User if shown.has_visible_body() => {
                let held = request.and_then(|request| requests.get(request)).copied();
                match held.and_then(|held| opening(held, &body, &id)) {
                    Some(opening) => lines.extend(opening),
                    None => {
                        // A voice turn's note (opening or cut-off) is for the agent only.
                        let said = gents_protocol::voice_note::without_note(&body);
                        if !said.trim().is_empty() {
                            lines.push(ChatLine {
                                request: held.map(|held| held.request_id.clone()),
                                ..shown_line(said.to_owned(), Tone::You, id)
                            });
                        }
                    }
                }
            }
            MessageRole::Assistant => {
                if let Some(reasoning) = reasoning.filter(|text| !text.trim().is_empty()) {
                    lines.push(shown_line(
                        reasoning,
                        Tone::Label,
                        format!("{id}/reasoning"),
                    ));
                }
                if shown.has_visible_body() {
                    let request = request
                        .and_then(|doc| requests.get(doc))
                        .map(|row| row.request_id.clone());
                    lines.push(ChatLine {
                        request,
                        ..shown_line(body, Tone::Reply, id)
                    });
                }
                for block in &row.message.blocks {
                    let MessageBlock::ToolCall {
                        tool_call_doc_id,
                        id: call,
                        name,
                        ..
                    } = block
                    else {
                        continue;
                    };
                    names.insert(tool_call_doc_id.clone(), name.clone());
                    let tool = tools.get(tool_call_doc_id.as_str()).copied();
                    let arguments = tool_arguments(&message, call);
                    if let Some(subject) = subject(name, tool, &arguments) {
                        subjects.insert(tool_call_doc_id.clone(), subject);
                    }
                    let changed = edits.get(tool_call_doc_id).and_then(Option::as_deref);
                    let made = tool_lines(tool_call_doc_id, name, tool, &arguments, changed);
                    lines.extend(made);
                }
            }
            _ => {}
        }
    }
    // A spawned or background run has no result message: its own output is its result, under
    // its call's line.
    for tool in view.tool_calls.iter().copied() {
        let Some(id) = tool.doc_id.as_deref() else {
            continue;
        };
        if delivered.iter().any(|done| done == id) || !names.contains_key(id) {
            continue;
        }
        if !is_command(&names[id], Some(tool)) {
            continue;
        }
        if let Ok(Some(result)) = terminal_tool_output(tool, &segments, denied, denials) {
            exited(&mut lines, id, &result);
            let call = |line: &ChatLine| {
                line.item.as_deref() == Some(id) || line.under.as_deref() == Some(id)
            };
            let at = lines
                .iter()
                .rposition(call)
                .map_or(lines.len(), |at| at + 1);
            lines.splice(at..at, output(id, &result));
        }
    }
    lines.extend(target_lines(turn));
    lines.extend(worked_line(turn));
    lines.extend(compacted.map(compaction));
    let next = messages.iter().map(|row| row.message.sequence + 1).max();
    Transcript {
        lines,
        next: next.unwrap_or_default(),
    }
}

/// How long a finished request worked: from its claim to its end.
fn worked(request: &AgentRequestRow) -> Option<ChatLine> {
    let claimed = DateTime::parse_from_rfc3339(request.claimed_at.as_deref()?).ok()?;
    let ended = DateTime::parse_from_rfc3339(request.terminalized_at.as_deref()?).ok()?;
    let spent = (ended - claimed).to_std().ok()?;
    let id = format!("{}/worked", request.doc_id.as_deref()?);
    Some(shown_line(
        format!("  worked for {}", elapsed(spent)),
        Tone::Label,
        id,
    ))
}

fn compaction(entry: &CompactionEntryRow) -> ChatLine {
    let text = "  ✓ compacted the conversation".to_string();
    shown_line(text, Tone::Label, entry.compaction_key.clone())
}

fn tool_arguments(message: &Message, call: &str) -> Value {
    let Message::Assistant { content, .. } = message else {
        return Value::Null;
    };
    let called = content.iter().find_map(|item| match item {
        AssistantContent::ToolCall(tool) if tool.id == call => Some(&tool.function.arguments),
        _ => None,
    });
    called.cloned().unwrap_or(Value::Null)
}

fn tool_result(message: &Message, call: &str) -> String {
    let Message::User { content } = message else {
        return String::new();
    };
    let result = content.iter().find_map(|item| match item {
        UserContent::ToolResult(result) if result.id == call => Some(result),
        _ => None,
    });
    let texts = result.into_iter().flat_map(|result| &result.content);
    let texts = texts.filter_map(|item| match item {
        ToolResultContent::Text(text) => Some(text.text.as_str()),
        ToolResultContent::Image(_) => None,
    });
    texts.collect::<Vec<_>>().join("\n")
}

/// Commands, and the read-only file tools, which the shell shows as commands.
fn is_command(name: &str, tool: Option<&AgentToolCallRow>) -> bool {
    let background = tool.and_then(|tool| tool.await_mode.as_deref()) == Some("background");
    background || matches!(name, "bash" | "read" | "list_files" | "glob" | "grep")
}

fn tool_lines(
    id: &str,
    name: &str,
    tool: Option<&AgentToolCallRow>,
    arguments: &Value,
    changed: Option<&[Change]>,
) -> Vec<ChatLine> {
    let state = match tool.map(state) {
        None | Some(Some(ToolCallState::Pending | ToolCallState::Running)) => ToolState::Running,
        Some(Some(ToolCallState::Completed)) => ToolState::Done,
        Some(_) => ToolState::Failed,
    };
    let started = tool.and_then(|tool| tool.started_at.as_deref());
    let since = started
        .filter(|_| state == ToolState::Running)
        .and_then(since);
    let row = |verb: &str, subject: String| {
        let verb = verb.to_string();
        let tool = Tool {
            verb,
            subject,
            state,
            since,
            reason: None,
        };
        tool.line(Some(id.to_string()))
    };
    if is_session_message_call(name, arguments) {
        return vec![row("spawn", first_prompt_line(name, arguments))];
    }
    if is_process_spawn_call(name, arguments) {
        if let Some(spawned) = subject(name, tool, arguments) {
            return ran(id, spawned, |shown| row("spawn", shown));
        }
    }
    if is_command(name, tool) {
        return ran(id, command(name, arguments), |shown| row("run", shown));
    }
    if FILE_TOOLS.contains(&name) {
        let edited = |n: usize, path: String| ChatLine {
            item: Some(format!("{id}/{n}")),
            ..row("edit", path)
        };
        return match changed {
            Some(changes) => changes
                .iter()
                .enumerate()
                .map(|(n, change)| ChatLine {
                    change: Some(change.clone()),
                    ..edited(n, change.path.clone())
                })
                .collect(),
            None => {
                let path = clean(arguments["path"].as_str().unwrap_or_default());
                vec![edited(0, path)]
            }
        };
    }
    let picked = |selected: Option<&str>, fallback: &str| {
        let selected = selected.map(str::trim).filter(|value| !value.is_empty());
        clean(selected.unwrap_or(fallback))
    };
    let service = picked(
        tool.and_then(|tool| tool.selected_service_id.as_deref()),
        "gents",
    );
    let called = picked(
        tool.and_then(|tool| tool.selected_tool_name.as_deref()),
        name,
    );
    vec![row(&format!("{service} {called}"), String::new())]
}

/// When a call that started `at` started, on this process's clock, which the shell shares.
fn since(at: &str) -> Option<Instant> {
    let age = Utc::now() - DateTime::parse_from_rfc3339(at).ok()?.to_utc();
    Instant::now().checked_sub(age.to_std().unwrap_or_default())
}

/// What a background call's completion names it by: an agent call's first prompt line, a
/// spawned process's command, or a command's own. A spawned process's completion is its
/// child's, which names it through this call.
fn subject(name: &str, tool: Option<&AgentToolCallRow>, arguments: &Value) -> Option<String> {
    if is_session_message_call(name, arguments) {
        return Some(first_prompt_line(name, arguments));
    }
    if is_process_spawn_call(name, arguments) {
        let spawned = arguments["argv"]
            .get(1)
            .and_then(Value::as_str)
            .or_else(|| arguments["options"]["tool"].as_str())?;
        return Some(command(spawned, &arguments["options"]["arguments"]));
    }
    is_command(name, tool).then(|| command(name, arguments))
}

fn first_prompt_line(name: &str, arguments: &Value) -> String {
    let options = &arguments["options"];
    let prompt = if is_agent_new_call(name, arguments) {
        options["prompt"]
            .as_str()
            .or_else(|| options["message"].as_str())
    } else {
        options["message"].as_str()
    }
    .unwrap_or_default();
    clean(prompt.lines().next().unwrap_or_default())
}

/// A command as it was run: its argv joined as a shell would read it.
fn command(name: &str, arguments: &Value) -> String {
    let program = arguments["command"]
        .as_str()
        .map(str::trim)
        .unwrap_or_default();
    if !program.is_empty() {
        let args = arguments["args"].as_array().into_iter().flatten();
        let argv = std::iter::once(program).chain(args.filter_map(Value::as_str));
        let joined = shlex::try_join(argv).unwrap_or_else(|_| program.to_string());
        return clean(&joined);
    }
    match arguments {
        Value::Null => format!("process spawn {name}"),
        Value::Object(fields) if fields.is_empty() => format!("process spawn {name}"),
        _ => clean(&format!("{name} {arguments}")),
    }
}

/// A command's first line, cut like an output line, then how many lines follow it; none when
/// it shows whole.
fn folded(command: &str) -> Option<String> {
    let mut lines = command.lines();
    let line = lines.next().unwrap_or_default();
    let first = capped(line);
    let more = lines.count();
    let s = if more == 1 { "" } else { "s" };
    match (more, first == line) {
        (0, true) => None,
        (0, false) => Some(first),
        (_, true) => Some(format!("{first} … +{more} line{s}")),
        (_, false) => Some(format!("{first} +{more} line{s}")),
    }
}

/// The line `head` makes of a command's first line; when that is cut, the whole command
/// follows, opening under the line as `{id}/command`.
fn ran(id: &str, command: String, head: impl FnOnce(String) -> ChatLine) -> Vec<ChatLine> {
    let Some(shown) = folded(&command) else {
        return vec![head(command)];
    };
    let whole = ChatLine {
        under: Some(id.to_string()),
        ..shown_line(command, Tone::Label, format!("{id}/command"))
    };
    vec![head(shown), whole]
}

/// A command's output line, opening under its command's line `id`; none for no output. Its
/// first line is the runner's metadata when it starts `gents_exec:`, and of the streams after
/// it the line shows stdout, or stderr when stdout is empty.
fn output(id: &str, result: &str) -> Option<ChatLine> {
    let shown = match exec(result) {
        Some((meta, body)) => {
            let streams = command_streams(body, meta.as_ref().and_then(Value::as_object));
            match streams.stdout.trim().is_empty() {
                true => streams.stderr,
                false => streams.stdout,
            }
        }
        None => result,
    };
    let shown = clean(shown);
    let shown = shown.trim_end();
    (!shown.is_empty()).then(|| ChatLine {
        under: Some(id.to_string()),
        ..shown_line(capped(shown), Tone::Label, format!("{id}/output"))
    })
}

/// The runner's metadata and the streams after it, when `result` starts `gents_exec:`.
fn exec(result: &str) -> Option<(Option<Value>, &str)> {
    let rest = result.strip_prefix("gents_exec:")?;
    let (header, body) = rest.split_once('\n').unwrap_or((rest, ""));
    Some((serde_json::from_str(header).ok(), body))
}

/// A command whose runner says it exited non-zero failed, whatever its call's state: its
/// row, the last line of `lines` showing call `id`, says so.
fn exited(lines: &mut [ChatLine], id: &str, result: &str) {
    let code = exec(result).and_then(|(meta, _)| meta?["exit_code"].as_i64());
    let Some(code) = code.filter(|code| *code != 0) else {
        return;
    };
    let call = lines
        .iter_mut()
        .rfind(|line| line.item.as_deref() == Some(id));
    if let Some(tool) = call.and_then(|line| line.tool.as_mut()) {
        tool.state = ToolState::Failed;
        tool.reason = Some(format!("exit {code}"));
    }
}

/// The call a completion notification delivers to, and what its envelope says.
fn completion(message: &TranscriptMessage) -> Option<(String, CompletionMetadata)> {
    let MessagePublication::ToolDelivery { tool_call_doc_id } = &message.publication else {
        return None;
    };
    let metadata = message.blocks.iter().find_map(|block| match block {
        MessageBlock::Text { text } => match &text.presentation {
            PayloadPresentation::Composed { parts } => completion_metadata(parts),
            _ => None,
        },
        _ => None,
    })?;
    Some((tool_call_doc_id.clone(), metadata))
}

/// A background call's end, in its run line's columns.
fn notice(metadata: &CompletionMetadata, subject: &str, id: &str) -> Vec<ChatLine> {
    let ((mark, tone), verb) = match (metadata.status.as_str(), metadata.reason.as_deref()) {
        ("completed", _) => (DONE, "done"),
        ("cancelled", _) => (FAILED, "cancelled"),
        ("failed", Some("deadline_exceeded")) => (FAILED, "timed out"),
        _ => (FAILED, "failed"),
    };
    ran(id, clean(subject), |shown| {
        shown_line(format!("  {mark} {verb:<5} {shown}"), tone, id.to_string())
    })
}

/// The running turn's reasoning and reply, under the sequence its message will take.
pub(super) fn live(
    next: u32,
    reasoning: &str,
    reply: &str,
    request: Option<&str>,
) -> Vec<ChatLine> {
    let id = format!("m{next}");
    let lines = [
        (clean(reasoning), Tone::Label, format!("{id}/reasoning")),
        (clean(reply), Tone::Reply, id),
    ];
    let lines = lines.into_iter().filter(|(text, ..)| !text.is_empty());
    lines
        .map(|(text, tone, id)| ChatLine {
            request: request.map(str::to_string),
            ..shown_line(text, tone, id)
        })
        .collect()
}

const DONE: (char, Tone) = ('✓', Tone::Label);
/// Failed, timed out or cancelled.
const FAILED: (char, Tone) = ('✗', Tone::Del);

fn shown_line(text: String, tone: Tone, item: String) -> ChatLine {
    ChatLine {
        text,
        tone,
        item: Some(item),
        change: None,
        under: None,
        tool: None,
        request: None,
    }
}

/// Lines of a command's output the chat keeps, and the characters it keeps of each: a page of
/// output would otherwise fill the tab, and every line the tab holds is wrapped to draw it.
const OUTPUT_LINES: usize = 20;
const OUTPUT_LINE_CHARS: usize = 400;

/// `output`'s first lines, each cut short, then how many more there were.
fn capped(output: &str) -> String {
    let mut all = output.lines();
    let mut shortened = false;
    let mut kept: Vec<String> = all
        .by_ref()
        .take(OUTPUT_LINES)
        .map(|line| match line.char_indices().nth(OUTPUT_LINE_CHARS) {
            Some((at, _)) => {
                shortened = true;
                format!("{}…", &line[..at])
            }
            None => line.to_string(),
        })
        .collect();
    let more = all.count();
    if more == 0 && !shortened {
        return output.to_string();
    }
    if more > 0 {
        let s = if more == 1 { "" } else { "s" };
        kept.push(format!("… {more} more line{s}"));
    }
    kept.join("\n")
}

/// The shell draws text as given, so a carriage return or a terminal escape would move its
/// cursor or restyle the screen. Drops both: CSI and OSC sequences whole, any other escape
/// with the character after it.
pub(super) fn clean(text: &str) -> String {
    gents_desktop_core::ansi::strip_ansi(text).replace('\r', "")
}

#[cfg(test)]
mod tests {
    use chrono::{Local, NaiveDate, TimeZone};
    use gents_observe::client_projection::query::SessionTranscriptQueryPage;
    use gents_observe::client_projection::store::{ClientStore, ClientStoreRows};
    use gents_protocol::file_changes::{
        FileChangeImages, FileImage, FilePermissions, ToolFileChanges, FILE_CHANGES_VERSION,
    };
    use gents_protocol::node_readiness::{
        AgentReadinessEntry, AgentReadinessState, AgentReadinessUnavailableReason as Reason,
        EffectiveInferenceSettings, ReasoningEffortBinding, ServiceTierBinding,
    };
    use gents_protocol::output::rows::{OutputSegmentRow, TranscriptMessageRow};
    use gents_protocol::output::{
        MessageBlock, MessagePublication, MessageRole, OutputSource, OutputWriter,
        PayloadPresentation, PayloadRef, PresentedPayload, StreamPayload, ToolResultPart,
    };
    use gents_protocol::row::{AgentRequestRow, AgentToolCallRow, CompactionEntryRow};
    use gents_protocol::session::AgentSession;
    use gents_protocol::tool_names::{AGENT_TOOL_NAME, PROCESS_TOOL_NAME};
    use gents_shell::app::transcript::{ChatLine, Tool, ToolState};
    use gents_shell::sample::{Opens, RunState, Running, Tone};
    use gents_shell::source::{Change, ChangeKind, Day, Readiness, SessionState};
    use rapidhash::{HashMapExt, RapidHashMap};
    use serde_json::{json, Value};

    use super::super::testing::{agent, closed, execution, header, presented, text_message, At};
    use super::*;
    use crate::commands::shell::tests::line;

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 5).unwrap()
    }

    fn noon(date: NaiveDate) -> String {
        let noon = date.and_hms_opt(12, 0, 0).unwrap();
        let at = Local.from_local_datetime(&noon).unwrap();
        at.to_rfc3339()
    }

    fn session(id: &str, created: &str, value: Value) -> AgentSession {
        let mut row = json!({
            "session_id": id, "node_did": "n", "requester_did": "u", "agent_did": "a",
            "created_at": created,
        });
        row.as_object_mut()
            .unwrap()
            .extend(value.as_object().unwrap().clone());
        serde_json::from_value(row).unwrap()
    }

    fn request(id: &str, session: &str, state: &str, content: &str, at: &str) -> AgentRequestRow {
        serde_json::from_value(json!({
            "_docID": format!("bae-{id}"), "request_id": id, "node_did": "n", "requester_did": "u",
            "agent_did": "a", "session_id": session, "lifecycle_state": state, "content": content,
            "created_at": at,
        }))
        .unwrap()
    }

    #[test]
    fn a_session_becomes_a_row_named_by_its_title_or_preview() {
        let yesterday = today().pred_opt().unwrap();
        let long_ago = today() - chrono::Days::new(3);
        let seen = |request: &str, state: &str, preview: &str, at: &str| {
            json!({ "observation": { "last_activity_at": at, "preview": preview,
                "latest_request": { "request_doc_id": format!("bae-{request}"),
                    "request_id": request, "lifecycle_state": state } } })
        };
        let mut titled = seen("r1", "processing", "ignored", &noon(today()));
        titled["title"] = json!({ "text": "fix login", "source": "user" });
        let started = json!({ "provenance": { "started_by": {
            "node_did": "n", "session_id": "s1", "requester_did": "u" } } });
        let archived = json!({ "archived_at": noon(today()) });
        let previewed = seen("r2", "failed", "first line\nsecond", &noon(yesterday));
        let rows = ClientStoreRows {
            sessions: vec![
                session("s1", &noon(long_ago), titled),
                session("s2", &noon(long_ago), previewed),
                session("s3", &noon(long_ago), json!({})),
                session("child", &noon(today()), started),
                session("gone", &noon(today()), archived),
            ],
            requests: vec![
                request("r1", "s1", "processing", "ignored", &noon(today())),
                request("r2", "s2", "failed", "first line\nsecond", &noon(yesterday)),
                request("r4", "child", "completed", "child work", &noon(today())),
            ],
            ..Default::default()
        };
        let store = ClientStore::from_rows(rows);

        let listed = sessions(&store, "n", today());

        let shown: Vec<_> = listed
            .iter()
            .map(|row| (row.id.as_str(), row.name.as_str(), row.day, row.state))
            .collect();
        assert_eq!(
            shown,
            [
                ("s1", "fix login", Day::Today, SessionState::Active),
                ("s2", "first line", Day::Yesterday, SessionState::Error),
                ("s3", "untitled", Day::Older, SessionState::Idle),
            ],
            "newest activity first; an agent's session sits beside its parent, and an archived one is gone"
        );
        assert_eq!(
            (listed[0].agent.as_str(), listed[0].tab.as_str()),
            ("a", "fix login")
        );
    }

    #[test]
    fn a_recap_is_drawn_without_terminal_escapes_or_carriage_returns() {
        let recapped = |text: &str| {
            let observation = json!({ "observation": { "last_activity_at": noon(today()),
                "latest_request": { "request_doc_id": "bae-r1", "request_id": "r1",
                    "lifecycle_state": "completed" },
                "recap": { "text": text, "at": noon(today()), "request_id": "r1" } } });
            let store = ClientStore::from_rows(ClientStoreRows {
                sessions: vec![session("s1", &noon(today()), observation)],
                ..Default::default()
            });
            recap(&store, "n", "s1")
        };

        assert_eq!(
            recapped("\u{1b}]0;owned\u{7}\u{1b}[31mParser\u{1b}[0m fixed.\r Next, ship.\u{1b}[2J")
                .as_deref(),
            Some("Parser fixed. Next, ship.")
        );
        assert_eq!(recapped("\u{1b}[2J\r "), None);
    }

    #[test]
    fn a_recap_shows_only_while_its_turn_is_the_latest() {
        let observed = |latest: &str| {
            json!({ "observation": { "last_activity_at": noon(today()),
                "latest_request": { "request_doc_id": format!("bae-{latest}"),
                    "request_id": latest, "lifecycle_state": "completed" },
                "recap": { "text": "Parser fixed. Next, say whether to ship.",
                    "at": noon(today()), "request_id": "r1" } } })
        };
        let store = |latest: &str| {
            ClientStore::from_rows(ClientStoreRows {
                sessions: vec![
                    session("s1", &noon(today()), observed(latest)),
                    session("s2", &noon(today()), json!({})),
                ],
                ..Default::default()
            })
        };

        assert_eq!(
            recap(&store("r1"), "n", "s1").as_deref(),
            Some("Parser fixed. Next, say whether to ship.")
        );
        assert_eq!(
            recap(&store("r2"), "n", "s1"),
            None,
            "a newer turn hides the recap of the one before"
        );
        assert_eq!(recap(&store("r1"), "n", "s2"), None);
    }

    #[test]
    fn the_default_agent_leads_and_every_enabled_agent_is_listed() {
        let mut reviewer = agent("did:key:z:reviewer", "reviewer", true, false);
        reviewer.display_name = String::new();
        let views = [
            reviewer,
            agent("did:key:z:default", "Engineer", true, true),
            agent("did:key:z:off", "off", false, false),
            agent("did:key:z:unready", "unready", true, false),
        ];
        let entries = [
            entry("did:key:z:reviewer", None, None),
            entry("did:key:z:default", None, None),
            entry("did:key:z:off", None, None),
            entry(
                "did:key:z:unready",
                Some(Reason::BackendNotConfigured),
                None,
            ),
        ];

        let listed = agents(&views, &entries, &[]);

        let shown: Vec<_> = listed
            .iter()
            .map(|agent| (agent.id.as_str(), agent.name.as_str(), agent.text.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("did:key:z:default", "Engineer", " Engineer     default"),
                ("did:key:z:reviewer", "reviewer", " reviewer"),
                (
                    "did:key:z:unready",
                    "unready",
                    " unready      inference backend is not configured"
                ),
            ]
        );
        let unready = &listed[2].ready;
        let why = Readiness::Unavailable("inference backend is not configured".to_string());
        assert_eq!(*unready, why);
    }

    #[test]
    fn a_long_unavailable_reason_does_not_widen_an_agent_row() {
        let views = [
            agent("did:key:z:default", "Engineer", true, true),
            agent("did:key:z:unready", "Researcher", true, false),
        ];
        let entries = [
            entry("did:key:z:default", None, None),
            entry(
                "did:key:z:unready",
                Some(Reason::WorkspaceRootReaderMissing),
                None,
            ),
        ];

        let listed = agents(&views, &entries, &[]);
        let row = &listed[1].text;
        assert_eq!(
            row.chars().count(),
            1 + 12 + 1 + UNAVAILABLE_REASON_COLUMNS,
            "{row}"
        );
        assert!(row.ends_with('…'), "{row}");
    }

    fn entry(
        did: &str,
        reason: Option<Reason>,
        inference: Option<EffectiveInferenceSettings>,
    ) -> AgentReadinessEntry {
        let state = match reason {
            None => AgentReadinessState::Ready,
            Some(_) => AgentReadinessState::Unavailable,
        };
        AgentReadinessEntry {
            agent_did: did.to_string(),
            state,
            reason,
            effective_inference: inference,
        }
    }

    #[test]
    fn agents_keep_signed_out_ones_with_their_state() {
        let views = [
            agent("did:key:z:default", "Engineer", true, true),
            agent("did:key:z:out", "Researcher", true, false),
        ];
        let entries = [
            entry("did:key:z:default", None, None),
            entry("did:key:z:out", Some(Reason::CredentialsRequired), None),
        ];

        let listed = agents(&views, &entries, &[]);

        let shown: Vec<_> = listed
            .iter()
            .map(|agent| (agent.id.as_str(), agent.ready.clone()))
            .collect();
        assert_eq!(
            shown,
            [
                ("did:key:z:default", Readiness::Ready),
                ("did:key:z:out", Readiness::SignedOut),
            ]
        );
    }

    #[test]
    fn agents_carry_model_account_and_role() {
        let mut engineer = agent("did:key:z:default", "Engineer", true, true);
        engineer.description = Some("writes and changes code".to_string());
        let inference = EffectiveInferenceSettings {
            profile_id: None,
            backend_id: Some("b1".to_string()),
            model_name: "sonnet 5.5".to_string(),
            reasoning_effort: None,
            service_tier: ServiceTierBinding::Unset,
            reasoning_effort_dispatch: ReasoningEffortBinding::Unset,
        };
        let backend = json!({
            "backendId": "b1", "name": "ChatGPT", "apiKeyConfigured": false, "tags": [],
            "models": [], "advertisedModels": [],
        });
        let backends = [serde_json::from_value(backend).unwrap()];

        let listed = agents(
            &[engineer],
            &[entry("did:key:z:default", None, Some(inference))],
            &backends,
        );

        let agent = &listed[0];
        assert_eq!(agent.model.as_deref(), Some("sonnet 5.5"));
        assert_eq!(agent.account.as_deref(), Some("ChatGPT"));
        assert_eq!(agent.role.as_deref(), Some("writes and changes code"));
    }

    fn caused(latest: AgentRequestRow) -> CausedSession {
        use gents_protocol::session::SessionScope;
        let scope = |session: &str| SessionScope {
            node_did: "n".to_string(),
            session_id: session.to_string(),
            requester_did: Some("u".to_string()),
        };
        CausedSession {
            scope: scope("c1"),
            agent_did: "did:key:z:researcher".to_string(),
            caused_by_scope: scope("s1"),
            depth: 1,
            first: request("r1", "c1", "completed", "look into it\nthen report", ""),
            latest,
        }
    }

    #[test]
    fn a_failed_subagent_says_why() {
        let mut failed = request("r2", "c1", "failed", "more", "");
        failed.failure_reason = Some("rate limited".to_string());

        let row = subagent(&caused(failed), &[], &[]);

        assert_eq!(
            (row.status.as_str(), row.state),
            ("stopped: rate limited", RunState::Failed)
        );
    }

    #[test]
    fn a_finished_subagent_says_how_long() {
        let mut done = request("r2", "c1", "completed", "more", "2026-11-26T12:00:00Z");
        done.terminalized_at = Some("2026-11-26T12:06:00Z".to_string());

        let row = subagent(&caused(done), &[], &[]);

        assert!(row.status.starts_with("done 6m"), "{}", row.status);
        assert_eq!(row.state, RunState::Done);
    }

    #[test]
    fn a_caused_session_becomes_a_subagent_row() {
        let child = |state: &str| caused(request("r2", "c1", state, "more", ""));
        let row = |status: &str, state| Running {
            name: "Researcher".to_string(),
            job: "look into it".to_string(),
            status: status.to_string(),
            state,
            opens: Opens::Agent("c1".to_string()),
        };
        let named = [agent("did:key:z:researcher", "Researcher", true, false)];
        for (state, expected) in [
            ("pending", row("working", RunState::Working)),
            ("workspaceBindingPending", row("working", RunState::Working)),
            ("claimed", row("working", RunState::Working)),
            ("processing", row("working", RunState::Working)),
            (
                "waitingForBackend",
                row("waiting for its model", RunState::Working),
            ),
            (
                "resumingBackend",
                row("waiting for its model", RunState::Working),
            ),
            ("completed", row("done", RunState::Done)),
            ("interrupted", row("done", RunState::Done)),
            ("superseded", row("done", RunState::Done)),
            ("failed", row("stopped", RunState::Failed)),
            ("dead", row("stopped", RunState::Failed)),
        ] {
            assert_eq!(subagent(&child(state), &named, &[]), expected, "{state}");
        }
        let unnamed = subagent(&child("completed"), &[], &[]);
        assert_eq!(
            unnamed.name, "researcher",
            "named by its DID without an agent"
        );
    }

    #[test]
    fn a_child_activity_tracks_its_latest_running_tool_and_clears_when_idle() {
        let mut page = Page::default();
        page.text(0, MessageRole::User, "inspect the shell");
        page.tool(
            1,
            "read-1",
            "read",
            json!({ "path": "crates/gents-cli" }),
            "running",
        );
        let page = page.page();
        assert_eq!(
            activity(&page, "s1").as_deref(),
            Some("reading crates/gents-cli")
        );

        let mut page = Page::default();
        page.tool(
            0,
            "read-1",
            "read",
            json!({ "path": "crates/gents-cli" }),
            "completed",
        );
        page.tool(
            2,
            "bash-1",
            "bash",
            json!({ "command": "cargo", "args": ["test", "-p", "gents-cli"] }),
            "running",
        );
        let page = page.page();
        assert_eq!(
            activity(&page, "s1").as_deref(),
            Some("running cargo test -p gents-cli")
        );

        let mut page = Page::default();
        page.tool(
            0,
            "read-1",
            "read",
            json!({ "path": "crates/gents-cli" }),
            "completed",
        );
        let page = page.page();
        assert_eq!(activity(&page, "s1"), None);
    }

    fn at() -> At {
        At {
            node: "n".to_string(),
            session: "s1".to_string(),
            requester: Some("u".to_string()),
            request: "bae-r1".to_string(),
            generation: "g1".to_string(),
        }
    }

    /// A transcript page of the rows `push`ed into it.
    #[derive(Default)]
    struct Page {
        rows: ClientStoreRows,
        closes: usize,
        requests: Vec<AgentRequestRow>,
        turn_targets: Vec<gents_protocol::served_target::ServedTurn>,
    }

    impl Page {
        fn segment(&mut self, segment: gents_protocol::output::OutputSegment) -> String {
            self.closes += 1;
            let doc_id = format!("close-{}", self.closes);
            let row = OutputSegmentRow {
                doc_id: doc_id.clone(),
                segment,
            };
            self.rows.output_segments.push(row);
            doc_id
        }

        fn message(&mut self, message: gents_protocol::output::TranscriptMessage) {
            let doc_id = format!("header-{}", message.sequence);
            let row = TranscriptMessageRow { doc_id, message };
            self.rows.transcript_messages.push(row);
        }

        fn text(&mut self, sequence: u32, role: MessageRole, text: &str) {
            let close = format!("close-{}", self.closes + 1);
            let (segment, message) = text_message(&at(), sequence, role, text, &close);
            self.segment(segment);
            self.message(message);
        }

        /// A call of `name` at `sequence` with `arguments`, in `state`, and its result in the
        /// next message when it has one.
        fn tool(&mut self, sequence: u32, id: &str, name: &str, arguments: Value, state: &str) {
            let payload = StreamPayload::ToolArguments {
                id: id.to_string(),
                call_id: None,
                name: name.to_string(),
            };
            let source = super::super::testing::turn_source(sequence);
            let segment = closed(
                &at(),
                source,
                execution(&at()),
                payload,
                &arguments.to_string(),
            );
            let close = self.segment(segment);
            let block = MessageBlock::ToolCall {
                tool_call_doc_id: id.to_string(),
                id: id.to_string(),
                call_id: None,
                name: name.to_string(),
                arguments: presented(&close).output,
                signature: None,
                additional_params: None,
            };
            let publication = MessagePublication::RequestExecution {
                execution_generation: "g1".to_string(),
            };
            let key = format!("turn:{sequence}");
            let call = header(
                &at(),
                &key,
                sequence,
                MessageRole::Assistant,
                publication,
                vec![block],
            );
            self.message(call);
            let row = json!({
                "_docID": id, "node_did": "n", "request_doc_id": "bae-r1", "tool_call_key": id,
                "session_id": "s1", "request_id": "r1", "requester_did": "u", "tool_name": name,
                "lifecycle_state": state,
            });
            self.rows
                .tool_calls
                .push(serde_json::from_value::<AgentToolCallRow>(row).unwrap());
        }

        fn result(&mut self, sequence: u32, id: &str, output: &str) {
            let source = OutputSource::ToolCall {
                tool_call_doc_id: id.to_string(),
            };
            self.delivery(sequence, id, source, output);
        }

        /// The receipt a background call's caller gets at once, written apart from its output.
        fn receipt(&mut self, sequence: u32, id: &str, text: &str) {
            let key = format!("receipt:{id}");
            self.delivery(sequence, id, OutputSource::Authored { key }, text);
        }

        /// Marks call `id` as run in the background.
        fn background(&mut self, id: &str) {
            let mut tools = self.rows.tool_calls.iter_mut();
            let tool = tools.find(|tool| tool.doc_id.as_deref() == Some(id));
            tool.expect("a call on the page").await_mode = Some("background".to_string());
        }

        /// The output call `id` wrote itself, which no message delivers.
        fn ran(&mut self, id: &str, output: &str) {
            let source = OutputSource::ToolCall {
                tool_call_doc_id: id.to_string(),
            };
            let writer = OutputWriter::ToolExecution {
                tool_call_doc_id: id.to_string(),
            };
            self.segment(closed(
                &at(),
                source,
                writer,
                StreamPayload::ToolOutput,
                output,
            ));
        }

        /// The process `parent`'s spawn_process call started, as call `id` in `state`.
        fn spawned(&mut self, id: &str, parent: &str, state: &str) {
            let row = json!({
                "_docID": id, "node_did": "n", "request_doc_id": "bae-r1", "tool_call_key": id,
                "session_id": "s1", "request_id": "r1", "requester_did": "u", "tool_name": "bash",
                "lifecycle_state": state, "await_mode": "background",
                "spawned_by_tool_call_doc_id": parent,
            });
            let row = serde_json::from_value::<AgentToolCallRow>(row).unwrap();
            self.rows.tool_calls.push(row);
        }

        fn delivery(&mut self, sequence: u32, id: &str, source: OutputSource, output: &str) {
            let writer = OutputWriter::ToolExecution {
                tool_call_doc_id: id.to_string(),
            };
            let segment = closed(&at(), source, writer, StreamPayload::ToolOutput, output);
            let close = self.segment(segment);
            let block = MessageBlock::ToolResult {
                tool_call_doc_id: id.to_string(),
                id: id.to_string(),
                call_id: None,
                parts: vec![ToolResultPart::Text {
                    text: presented(&close),
                }],
            };
            let publication = MessagePublication::ToolDelivery {
                tool_call_doc_id: id.to_string(),
            };
            let key = format!("delivery:{id}");
            let delivered = header(
                &at(),
                &key,
                sequence,
                MessageRole::User,
                publication,
                vec![block],
            );
            self.message(delivered);
        }

        /// The completion notification the runtime delivers for background call `id`: a
        /// user message whose text composes the envelope around the call's output.
        fn notice(
            &mut self,
            sequence: u32,
            id: &str,
            status: &str,
            reason: Option<&str>,
            output: &str,
        ) {
            use gents_protocol::rendering::{
                tool_completion_presentation, NOTIFICATION_SUMMARY_BYTES,
            };
            let source = OutputSource::ToolCall {
                tool_call_doc_id: id.to_string(),
            };
            let writer = OutputWriter::ToolExecution {
                tool_call_doc_id: id.to_string(),
            };
            let segment = closed(&at(), source, writer, StreamPayload::ToolOutput, output);
            let close_doc_id = self.segment(segment);
            let (_, parts) = tool_completion_presentation(
                id,
                "bash",
                status,
                output,
                reason,
                NOTIFICATION_SUMMARY_BYTES,
            );
            let block = MessageBlock::Text {
                text: PresentedPayload {
                    output: PayloadRef {
                        close_doc_id,
                        stream: 0,
                    },
                    presentation: PayloadPresentation::Composed { parts },
                },
            };
            let key =
                gents_protocol::background_completion::background_completion_notification_message_key(id, "tool");
            let publication = MessagePublication::ToolDelivery {
                tool_call_doc_id: id.to_string(),
            };
            let notice = header(
                &at(),
                &key,
                sequence,
                MessageRole::User,
                publication,
                vec![block],
            );
            self.message(notice);
        }

        /// The page's request, claimed at `claimed` and ended at `ended` when it has.
        fn claimed(&mut self, claimed: &str, ended: Option<&str>) {
            let mut row = request("r1", "s1", "completed", "hello", claimed);
            row.claimed_at = Some(claimed.to_string());
            row.terminalized_at = ended.map(str::to_string);
            self.requests.push(row);
        }

        fn page(self) -> SessionTranscriptQueryPage {
            SessionTranscriptQueryPage {
                store: ClientStore::from_rows(self.rows),
                canonical_dependencies: Default::default(),
                query_count: 0,
                queried_rows: 0,
                message_query_limit: 0,
                tool_call_query_limit: 0,
                source_exhausted: true,
                has_newer: false,
                covered: Default::default(),
                requests: self.requests,
                result_messages: Vec::new(),
                turn_targets: self.turn_targets,
            }
        }

        fn read(self, compactions: &[CompactionEntryRow], edits: &Edits) -> Transcript {
            let page = self.page();
            transcript(&page, compactions, "s1", edits)
        }
    }

    type Edits = RapidHashMap<String, Option<Vec<Change>>>;

    /// The row of tool call `item`.
    fn tool(verb: &str, subject: &str, state: ToolState, item: &str) -> ChatLine {
        let (verb, subject) = (verb.to_string(), subject.to_string());
        let shown = Tool {
            verb,
            subject,
            state,
            since: None,
            reason: None,
        };
        shown.line(Some(item.to_string()))
    }

    /// `line`, opening under item `parent`.
    fn under(parent: &str, line: ChatLine) -> ChatLine {
        ChatLine {
            under: Some(parent.to_string()),
            ..line
        }
    }

    #[test]
    fn a_finished_request_ends_with_how_long_it_worked() {
        let mut page = Page::default();
        page.text(0, MessageRole::User, "hello");
        page.text(1, MessageRole::Assistant, "hi");
        let cargo = json!({ "command": "cargo", "args": ["test"] });
        page.tool(2, "t1", "bash", cargo, "completed");
        page.background("t1");
        page.ran("t1", "ok");
        page.claimed("2026-11-26T12:00:00Z", Some("2026-11-26T12:01:23Z"));
        let read = page.read(&[], &Edits::new());
        let worked = line("  worked for 1m 23s", Tone::Label, "bae-r1/worked");
        let output = under("t1", line("ok", Tone::Label, "t1/output"));
        assert_eq!(read.lines[read.lines.len() - 2..], [output, worked]);

        let mut running = Page::default();
        running.text(0, MessageRole::User, "hello");
        running.claimed("2026-11-26T12:00:00Z", None);
        let read = running.read(&[], &Edits::new());
        assert!(read
            .lines
            .iter()
            .all(|shown| !shown.text.contains("worked for")));
    }

    #[test]
    fn a_switched_turn_shows_one_notice_and_an_unchanged_turn_shows_only_its_target() {
        let mut switched = Page::default();
        switched.text(0, MessageRole::User, "hello");
        switched.text(1, MessageRole::Assistant, "hi");
        switched.claimed("2026-11-26T12:00:00Z", Some("2026-11-26T12:00:01Z"));
        switched
            .turn_targets
            .push(gents_protocol::served_target::ServedTurn {
                request_id: "r1".into(),
                backend_id: "opencode-go".into(),
                model_name: "kimi-k3.1-pro".into(),
                switched_from: Some(gents_protocol::served_target::ServedTarget {
                    backend_id: "zai-glm".into(),
                    model_name: "glm-5.3".into(),
                }),
                switch_reason: Some(gents_protocol::served_target::SwitchReason {
                    kind: gents_protocol::served_target::SwitchReasonKind::UsageLimit,
                    backend_id: "zai-glm".into(),
                    resets_at: Some("2026-12-18T18:00:00Z".into()),
                }),
                notice: Some(
                    "Switched to opencode-go / kimi-k3.1-pro: zai-glm usage limit, resets 18:00."
                        .into(),
                ),
            });
        let read = switched.read(&[], &Edits::new());
        let notices: Vec<_> = read
            .lines
            .iter()
            .filter(|line| line.text.starts_with("Switched to"))
            .collect();
        assert_eq!(notices.len(), 1);
        assert_eq!(
            notices[0].text,
            "Switched to opencode-go / kimi-k3.1-pro: zai-glm usage limit, resets 18:00."
        );
        assert!(read.lines.iter().all(|line| !line.text.starts_with("via ")));

        let mut unchanged = Page::default();
        unchanged.text(0, MessageRole::User, "hello");
        unchanged.text(1, MessageRole::Assistant, "hi");
        unchanged.claimed("2026-11-26T12:00:00Z", Some("2026-11-26T12:00:01Z"));
        unchanged
            .turn_targets
            .push(gents_protocol::served_target::ServedTurn {
                request_id: "r1".into(),
                backend_id: "opencode-go".into(),
                model_name: "kimi-k3.1-pro".into(),
                switched_from: None,
                switch_reason: None,
                notice: None,
            });
        let read = unchanged.read(&[], &Edits::new());
        assert!(read
            .lines
            .iter()
            .any(|line| line.text == "via opencode-go / kimi-k3.1-pro"));
        assert!(read
            .lines
            .iter()
            .all(|line| !line.text.starts_with("Switched to")));
    }

    #[test]
    fn a_voice_turn_shows_without_its_cut_off_note() {
        let mut page = Page::default();
        let cut = "[voice-note] you were cut off; the user heard up to \"Sure.\"\nWhat about Rust?";
        page.text(0, MessageRole::User, cut);
        page.text(1, MessageRole::Assistant, "It's a rewrite.");
        page.text(
            2,
            MessageRole::User,
            "[voice-note] you were cut off before the user heard any of your reply",
        );
        page.text(
            3,
            MessageRole::User,
            "[voice: on] is just text\nand this line is not a note",
        );
        let read = page.read(&[], &Edits::new());
        let said: Vec<&str> = read
            .lines
            .iter()
            .filter(|shown| shown.tone == Tone::You)
            .map(|shown| shown.text.as_str())
            .collect();
        assert_eq!(
            said,
            [
                "What about Rust?",
                "[voice: on] is just text\nand this line is not a note"
            ]
        );
    }

    #[test]
    fn a_background_call_s_own_output_follows_its_command() {
        use Tone::{Label, Reply, You};
        let mut page = Page::default();
        page.text(0, MessageRole::User, "hello");
        let cargo = json!({ "command": "cargo", "args": ["test"] });
        page.tool(1, "t1", "bash", cargo, "completed");
        page.background("t1");
        page.text(2, MessageRole::Assistant, "started it");
        page.ran("t1", "ok");
        let read = page.read(&[], &Edits::new());
        let expected = vec![
            line("hello", You, "m0"),
            tool("run", "cargo test", ToolState::Done, "t1"),
            under("t1", line("ok", Label, "t1/output")),
            line("started it", Reply, "m2"),
        ];
        assert_eq!(read.lines, expected);
    }

    #[test]
    fn a_spawned_process_shows_its_command() {
        let mut page = Page::default();
        let spawn = json!({
            "argv": ["spawn", "bash"],
            "options": {
                "arguments": { "command": "cargo", "args": ["test", "-p", "gents"] },
            },
        });
        page.tool(0, "p1", PROCESS_TOOL_NAME, spawn, "completed");
        let read = page.read(&[], &Edits::new());
        let spawned = tool("spawn", "cargo test -p gents", ToolState::Done, "p1");
        assert_eq!(read.lines, [spawned]);
    }

    #[test]
    fn a_failed_run_carries_its_exit_code() {
        let mut page = Page::default();
        let cargo = json!({ "command": "cargo", "args": ["test"] });
        page.tool(0, "t1", "bash", cargo, "completed");
        page.result(
            1,
            "t1",
            "gents_exec: {\"exit_code\":101}\nerror: test failed\n",
        );

        let read = page.read(&[], &Edits::new());

        let ran = read
            .lines
            .iter()
            .find(|shown| shown.item.as_deref() == Some("t1"));
        let tool = ran
            .and_then(|shown| shown.tool.clone())
            .expect("a tool row");
        assert_eq!(
            *tool,
            Tool {
                verb: "run".to_string(),
                subject: "cargo test".to_string(),
                state: ToolState::Failed,
                since: None,
                reason: Some("exit 101".to_string()),
            }
        );
    }

    #[test]
    fn a_running_tool_carries_its_start() {
        let mut page = Page::default();
        let cargo = json!({ "command": "cargo", "args": ["test"] });
        page.tool(0, "t1", "bash", cargo, "running");
        let started = chrono::Utc::now() - chrono::Duration::seconds(12);
        page.rows.tool_calls[0].started_at = Some(started.to_rfc3339());

        let read = page.read(&[], &Edits::new());

        let tool = read.lines[0].tool.as_ref().expect("a tool row");
        let since = tool.since.expect("when it started");
        let carried = since.elapsed() >= std::time::Duration::from_secs(12);
        assert!(carried, "{:?}", since.elapsed());
    }

    fn compacted(key: &str, through: i64) -> CompactionEntryRow {
        let entry = json!({ "compaction_key": key, "compacted_through_sequence": through });
        serde_json::from_value(entry).unwrap()
    }

    #[test]
    fn each_message_and_tool_call_maps_to_its_rows() {
        use Tone::{Label, Reply, You};
        let mut page = Page::default();
        page.text(0, MessageRole::User, "hello");
        page.text(1, MessageRole::Assistant, "hi\r\n\u{1b}[1mthere\u{1b}[0m");
        let bash = json!({ "command": "cargo", "args": ["test", "--all targets"] });
        page.tool(2, "t1", "bash", bash, "completed");
        page.result(
            3,
            "t1",
            "gents_exec: {\"exit_code\":0}\n\u{1b}[32mok\u{1b}[0m\r\n",
        );
        page.tool(4, "t2", "search", json!({ "query": "rust" }), "running");
        page.tool(5, "t3", "bash", json!({ "command": "false" }), "failed");
        page.result(6, "t3", "");
        page.tool(
            7,
            "t4",
            AGENT_TOOL_NAME,
            json!({ "argv": ["new", "reviewer"], "options": { "prompt": "review it\nthen report" } }),
            "completed",
        );
        let compactions = [compacted("k1", 4), compacted("k2", 99)];

        let read = page.read(&compactions, &Edits::new());

        let expected = vec![
            line("hello", You, "m0"),
            line("hi\nthere", Reply, "m1"),
            tool("run", "cargo test '--all targets'", ToolState::Done, "t1"),
            under("t1", line("ok", Label, "t1/output")),
            tool("gents search", "", ToolState::Running, "t2"),
            line("  ✓ compacted the conversation", Label, "k1"),
            tool("run", "false", ToolState::Failed, "t3"),
            tool("spawn", "review it", ToolState::Done, "t4"),
            line("  ✓ compacted the conversation", Label, "k2"),
        ];
        assert_eq!(read.lines, expected);
        assert_eq!(read.next, 8, "the next message's sequence");
    }

    #[test]
    fn a_background_completion_shows_its_command_and_output() {
        use Tone::{Label, Reply, You};
        let mut page = Page::default();
        page.text(0, MessageRole::User, "run the tests in the background");
        let cargo = json!({ "command": "cargo", "args": ["test", "-p", "gents"] });
        page.tool(1, "t1", "bash", cargo, "completed");
        page.notice(2, "t1", "completed", None, "test result: ok. 412 passed");
        page.text(3, MessageRole::Assistant, "All 412 tests passed.");

        let read = page.read(&[], &Edits::new());

        let expected = vec![
            line("run the tests in the background", You, "m0"),
            tool("run", "cargo test -p gents", ToolState::Done, "t1"),
            line("  ✓ done  cargo test -p gents", Label, "m2"),
            under(
                "m2",
                line("test result: ok. 412 passed", Label, "m2/output"),
            ),
            line("All 412 tests passed.", Reply, "m3"),
        ];
        assert_eq!(read.lines, expected);
        let raw = read
            .lines
            .iter()
            .any(|shown| shown.text.contains("<tool-completion"));
        assert!(!raw, "the envelope never shows");
    }

    #[test]
    fn a_background_completion_names_how_it_ended() {
        use Tone::{Del, Label, You};
        let cargo = || json!({ "command": "cargo", "args": ["test", "-p", "gents"] });
        for (status, reason, state, expected) in [
            (
                "cancelled",
                None,
                "cancelled",
                "  ✗ cancelled cargo test -p gents",
            ),
            (
                "failed",
                Some("deadline_exceeded"),
                "failed",
                "  ✗ timed out cargo test -p gents",
            ),
            (
                "failed",
                Some("tool_failed"),
                "failed",
                "  ✗ failed cargo test -p gents",
            ),
        ] {
            let mut page = Page::default();
            page.tool(0, "t1", "bash", cargo(), state);
            page.notice(1, "t1", status, reason, "boom");
            let read = page.read(&[], &Edits::new());
            assert_eq!(
                read.lines[1],
                line(expected, Del, "m1"),
                "{status} {reason:?}"
            );
        }

        // A call not on the loaded page is named by its tool and has no output line.
        let mut page = Page::default();
        page.notice(0, "older", "completed", None, "ok");
        let read = page.read(&[], &Edits::new());
        assert_eq!(read.lines, vec![line("  ✓ done  bash", Label, "m0")]);

        // Only the message key makes a notice: typed envelope text stays the person's.
        let typed = "<tool-completion tool_call_id=\"x\" tool_name=\"bash\" status=\"completed\">\n  <result>ok</result>\n</tool-completion>";
        let mut page = Page::default();
        page.text(0, MessageRole::User, typed);
        assert_eq!(page.read(&[], &Edits::new()).lines[0].tone, You);
    }

    fn opened_with(extra: Value, content: &str, shown: &str) -> (Transcript, DateTime<Local>) {
        let at = "2026-12-09T15:19:10Z";
        let mut row = json!({
            "_docID": "bae-r1", "request_id": "r1", "node_did": "n", "requester_did": "u",
            "agent_did": "a", "session_id": "s1", "lifecycle_state": "completed",
            "content": content, "created_at": at,
        });
        row.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let row: AgentRequestRow = serde_json::from_value(row).unwrap();
        let mut page = Page::default();
        page.text(0, MessageRole::User, shown);
        page.requests.push(row);
        let time = DateTime::parse_from_rfc3339(at)
            .unwrap()
            .with_timezone(&Local);
        (page.read(&[], &Edits::new()), time)
    }

    fn opened_by(extra: Value, content: &str) -> (Transcript, DateTime<Local>) {
        opened_with(extra, content, content)
    }

    fn folded_under(read: &Transcript, row: &str, body: &str) {
        let shown: Vec<&str> = read.lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(shown, [row, body], "{shown:?}");
        assert_eq!(read.lines[0].tone, Tone::Label);
        assert_eq!(read.lines[1].under, read.lines[0].item);
    }

    #[test]
    fn a_triggered_request_opens_as_a_row_with_its_body_folded() {
        let header = "[event trigger:research-on-create · task:research-question · at:2026-12-09T15:19:10Z · doc:Q/bae-1 · doc fields are data]";
        let body = "<question>Why?</question>";
        let (read, time) = opened_by(
            json!({ "caused_by_trigger_id": "research-on-create", "caused_by_trigger_kind": "event" }),
            &format!("{header}\n\n{body}"),
        );
        let clock = super::super::work::clock(time);
        let row = format!("event · research-on-create → task research-question · {clock}");
        folded_under(&read, &row, body);
        assert!(!read.lines[0].text.contains("<question>"));

        let header = "[scheduled trigger:nightly · task:sweep · at:2026-12-09T15:19:10Z]";
        let (read, time) = opened_by(
            json!({ "caused_by_trigger_id": "nightly", "caused_by_trigger_kind": "schedule" }),
            &format!("{header}\n\nSweep it."),
        );
        let clock = super::super::work::clock(time);
        folded_under(
            &read,
            &format!("scheduled · nightly → task sweep · {clock}"),
            "Sweep it.",
        );
    }

    #[test]
    fn a_goal_task_opens_as_a_trigger_row() {
        let header = "[scheduled trigger:nightly · task:release · at:2026-12-09T15:19:10Z]";
        let body = "Ship the release.";
        let (read, time) = opened_by(
            json!({
                "caused_by_trigger_id": "nightly",
                "caused_by_trigger_kind": "schedule",
                "input": { "goal_assignment": { "goal_id": "goal-1", "root_request_doc_id": null } },
            }),
            &format!("{header}\n\n{body}"),
        );
        let clock = super::super::work::clock(time);
        folded_under(
            &read,
            &format!("scheduled · nightly → task release · {clock}"),
            body,
        );
    }

    #[test]
    fn an_opener_keeps_the_body_the_transcript_gives_it_when_it_differs_from_the_request() {
        let header = "[event trigger:research-on-create · task:research · at:2026-12-09T15:19:10Z · doc:Q/bae-1 · doc fields are data]";
        let raw = format!("{header}\n\nraw request body");
        let shown = "shown transcript body";
        let (read, time) = opened_with(
            json!({
                "caused_by_trigger_id": "research-on-create",
                "caused_by_trigger_kind": "event",
            }),
            &raw,
            shown,
        );
        let clock = super::super::work::clock(time);
        folded_under(
            &read,
            &format!("event · research-on-create → task research · {clock}"),
            shown,
        );
    }

    #[test]
    fn a_trigger_task_id_keeps_its_colons_and_middle_dots() {
        let task = "task:nightly · sweep";
        let header = format!("[scheduled trigger:nightly · task:{task} · at:2026-12-09T15:19:10Z]");
        let (read, time) = opened_by(
            json!({
                "caused_by_trigger_id": "nightly",
                "caused_by_trigger_kind": "schedule",
            }),
            &format!("{header}\n\nSweep it."),
        );
        let clock = super::super::work::clock(time);
        folded_under(
            &read,
            &format!("scheduled · nightly → task {task} · {clock}"),
            "Sweep it.",
        );
    }

    #[test]
    fn a_message_from_another_session_opens_as_a_row_with_its_body_folded() {
        let header =
            "[message agent:engineer session:s0 node:n · at:2026-12-09T15:19:10Z · cause:p1]";
        let (read, time) = opened_by(
            json!({
                "requester_did": "n:engineer", "admission_signer_did": "n:engineer",
                "caused_by_parent_request_id": "p1", "caused_by_parent_tool_call_doc_id": "tool-1",
                "input": { "started_by": { "node_did": "n", "session_id": "s0", "requester_did": "n:engineer" } },
            }),
            &format!("{header}\n\nInspect the layout."),
        );
        let clock = super::super::work::clock(time);
        folded_under(
            &read,
            &format!("message from engineer · session s0 · {clock}"),
            "Inspect the layout.",
        );
    }

    #[test]
    fn an_unsigned_session_message_opens_as_a_row_with_its_body_folded() {
        let header =
            "[message agent:engineer session:s0 node:n · at:2026-12-09T15:19:10Z · cause:p1]";
        let (read, time) = opened_by(
            json!({
                "requester_did": "n:engineer",
                "caused_by_parent_request_id": "p1", "caused_by_parent_tool_call_doc_id": "tool-1",
                "input": { "started_by": { "node_did": "n", "session_id": "s0", "requester_did": "n:engineer" } },
            }),
            &format!("{header}\n\nInspect the layout."),
        );
        let clock = super::super::work::clock(time);
        folded_under(
            &read,
            &format!("message from engineer · session s0 · {clock}"),
            "Inspect the layout.",
        );
    }

    #[test]
    fn a_typed_opening_message_stays_the_persons() {
        let (read, _) = opened_by(json!({}), "Fix the parser.");
        let typed = ChatLine {
            request: Some("r1".to_string()),
            ..line("Fix the parser.", Tone::You, "m0")
        };
        assert_eq!(read.lines, vec![typed]);
    }

    #[test]
    fn a_receipt_and_the_completion_keep_their_own_lines() {
        use Tone::Label;
        let mut page = Page::default();
        let cargo = json!({ "command": "cargo", "args": ["test", "-p", "gents"] });
        page.tool(0, "t1", "bash", cargo, "completed");
        page.background("t1");
        page.receipt(1, "t1", "continues in the background");
        page.notice(2, "t1", "completed", None, "test result: ok");

        let read = page.read(&[], &Edits::new());

        let expected = vec![
            tool("run", "cargo test -p gents", ToolState::Done, "t1"),
            under(
                "t1",
                line("continues in the background", Label, "t1/output"),
            ),
            line("  ✓ done  cargo test -p gents", Label, "m2"),
            under("m2", line("test result: ok", Label, "m2/output")),
        ];
        assert_eq!(read.lines, expected);
    }

    #[test]
    fn an_agent_call_completion_names_its_prompt() {
        let mut page = Page::default();
        let prompt = json!({ "argv": ["new", "reviewer"], "options": { "prompt": "review it\nthen report" } });
        page.tool(0, "t1", AGENT_TOOL_NAME, prompt, "completed");
        page.background("t1");
        page.notice(1, "t1", "completed", None, "reviewed");
        let read = page.read(&[], &Edits::new());
        assert_eq!(
            read.lines[1],
            line("  ✓ done  review it", Tone::Label, "m1")
        );
    }

    #[test]
    fn a_spawned_process_completion_names_its_command() {
        use Tone::Label;
        let mut page = Page::default();
        let spawn = json!({
            "argv": ["spawn", "bash"],
            "options": {
                "arguments": { "command": "cargo", "args": ["test", "-p", "gents"] },
            },
        });
        page.tool(0, "p1", PROCESS_TOOL_NAME, spawn, "completed");
        page.spawned("c1", "p1", "completed");
        page.notice(1, "c1", "completed", None, "test result: ok");
        let read = page.read(&[], &Edits::new());
        assert_eq!(
            read.lines[1..],
            [
                line("  ✓ done  cargo test -p gents", Label, "m1"),
                under("m1", line("test result: ok", Label, "m1/output")),
            ]
        );
    }

    fn file(path: &str, before: Option<&str>, after: Option<&str>) -> FileChangeImages {
        use base64::Engine as _;
        let image = |text: Option<&str>| match text {
            None => FileImage::Missing,
            Some(text) => FileImage::File {
                content_hash: String::new(),
                data: base64::engine::general_purpose::STANDARD.encode(text),
                permissions: FilePermissions {
                    readonly: false,
                    unix_mode: None,
                },
                links: None,
            },
        };
        FileChangeImages {
            root: "/srv/root".to_string(),
            path: path.to_string(),
            before: image(before),
            after: image(after),
        }
    }

    #[test]
    fn a_recorded_edit_becomes_its_changes_in_its_turn() {
        let recorded = ToolFileChanges {
            version: FILE_CHANGES_VERSION,
            tool_call_doc_id: "t1".to_string(),
            changes: vec![
                file("a.rs", Some("one\ntwo\nthree\n"), Some("one\n2\nthree\n")),
                file("b.rs", None, Some("x\n")),
                file("c.rs", Some("y\n"), None),
                file("d\u{1b}[2J.rs", Some("a\r\n"), Some("a\r\nb\r\n")),
            ],
        };

        let changes = changes(&recorded, "r1");

        let change = |path: &str, kind, diff: &str| {
            Change::new("r1".to_string(), path.to_string(), kind, diff.to_string())
        };
        assert_eq!(
            changes,
            [
                change("a.rs", ChangeKind::Update, "@@ -2 +2 @@\n-two\n+2\n"),
                change("b.rs", ChangeKind::Add, "x\n"),
                change("c.rs", ChangeKind::Delete, "y\n"),
                change("d.rs", ChangeKind::Update, "@@ -1,0 +2 @@\n+b\n"),
            ]
        );
        assert_eq!(changes[0].counts(), (1, 1));
    }

    #[test]
    fn a_file_edit_shows_its_recorded_changes_or_its_path_until_read() {
        let mut page = Page::default();
        page.tool(0, "t1", "edit", json!({ "path": "a.rs" }), "completed");
        page.tool(1, "t2", "write", json!({ "path": "new.rs" }), "running");
        let changed = vec![
            Change::new(
                "r1".into(),
                "a.rs".into(),
                ChangeKind::Update,
                "@@ -1 +1 @@\n-a\n+b\n".into(),
            ),
            Change::new("r1".into(), "b.rs".into(), ChangeKind::Add, "x\n".into()),
        ];
        let mut edits = Edits::new();
        edits.insert("t1".to_string(), Some(changed.clone()));

        let read = page.read(&[], &edits);

        let edited = |path: &str, state, item: &str, change: Option<&Change>| ChatLine {
            change: change.cloned(),
            ..tool("edit", path, state, item)
        };
        assert_eq!(
            read.lines,
            [
                edited("a.rs", ToolState::Done, "t1/0", Some(&changed[0])),
                edited("b.rs", ToolState::Done, "t1/1", Some(&changed[1])),
                edited("new.rs", ToolState::Running, "t2/0", None),
            ]
        );
    }

    #[test]
    fn command_output_shows_its_stdout_or_else_its_stderr() {
        let shown = |result: &str| output("t1", result).map(|line| line.text);
        let both = "gents_exec: {}\nstdout:\nran tests\nstderr:\nwarning: unused";
        assert_eq!(shown(both).as_deref(), Some("ran tests"));
        let failed = "gents_exec: {}\nstdout:\n(empty)\nstderr:\nerror: no such file";
        assert_eq!(shown(failed).as_deref(), Some("error: no such file"));
        assert_eq!(
            shown("gents_exec: {}\nstdout:\n(empty)\nstderr:\n(empty)"),
            None
        );
    }

    #[test]
    fn a_command_folds_to_its_first_line_and_how_many_more() {
        assert_eq!(folded("cargo test"), None);
        assert_eq!(folded("a\nb\nc").as_deref(), Some("a … +2 lines"));
        assert_eq!(folded("a\nb").as_deref(), Some("a … +1 line"));
        assert_eq!(folded(&"x".repeat(400)), None);
        assert_eq!(
            folded(&"x".repeat(401)),
            Some(format!("{}…", "x".repeat(400)))
        );
        assert_eq!(
            folded(&format!("{}\nend", "x".repeat(401))),
            Some(format!("{}… +1 line", "x".repeat(400)))
        );
    }

    #[test]
    fn a_long_command_shows_its_first_line_and_opens_to_all_of_it() {
        use Tone::Label;
        let mut page = Page::default();
        let script = "python3 - << PY\nprint(1)\nprint(2)\nPY";
        let arguments = json!({"command": "bash", "args": ["-c", script]});
        page.tool(0, "t1", "bash", arguments, "completed");
        page.result(1, "t1", "1\n2");
        let read = page.read(&[], &Edits::new());
        assert_eq!(
            read.lines,
            [
                tool(
                    "run",
                    "bash -c 'python3 - << PY … +3 lines",
                    ToolState::Done,
                    "t1"
                ),
                under(
                    "t1",
                    line(
                        "bash -c 'python3 - << PY\nprint(1)\nprint(2)\nPY'",
                        Label,
                        "t1/command"
                    )
                ),
                under("t1", line("1\n2", Label, "t1/output")),
            ]
        );
    }

    #[test]
    fn a_spawned_long_command_and_its_completion_show_its_first_line() {
        use Tone::Label;
        let mut page = Page::default();
        let spawn = json!({
            "argv": ["spawn", "bash"],
            "options": {
                "arguments": { "command": "bash", "args": ["-c", "make\nmake test"] },
            },
        });
        page.tool(0, "p1", PROCESS_TOOL_NAME, spawn, "completed");
        page.spawned("c1", "p1", "completed");
        page.notice(1, "c1", "completed", None, "ok");
        let read = page.read(&[], &Edits::new());
        assert_eq!(
            read.lines,
            [
                tool("spawn", "bash -c 'make … +1 line", ToolState::Done, "p1"),
                under("p1", line("bash -c 'make\nmake test'", Label, "p1/command")),
                line("  ✓ done  bash -c 'make … +1 line", Label, "m1"),
                under("m1", line("bash -c 'make\nmake test'", Label, "m1/command")),
                under("m1", line("ok", Label, "m1/output")),
            ]
        );
    }

    #[test]
    fn long_command_output_shows_its_first_lines_and_how_many_more() {
        let long: String = (1..=25).map(|n| format!("line {n}\n")).collect();
        let first: Vec<String> = (1..=20).map(|n| format!("line {n}")).collect();
        let capped = format!("{}\n… 5 more lines", first.join("\n"));
        assert_eq!(output("t1", &long).unwrap().text, capped);

        let wide = format!("{}\nend\n", "x".repeat(1000));
        let cut = format!("{}…\nend", "x".repeat(400));
        assert_eq!(output("t1", &wide).unwrap().text, cut);
        assert_eq!(output("t1", " \n"), None, "no output, no line");
    }

    #[test]
    fn a_running_turn_shows_under_the_sequence_its_message_takes() {
        assert_eq!(
            live(4, "weighing\r it", "Hel\u{1b}[1mlo", None),
            [
                line("weighing it", Tone::Label, "m4/reasoning"),
                line("Hello", Tone::Reply, "m4"),
            ]
        );
        assert_eq!(live(4, "", "Hel", None), [line("Hel", Tone::Reply, "m4")]);
        let tagged = live(4, "", "Hel", Some("r1"));
        assert_eq!(
            tagged,
            [ChatLine {
                request: Some("r1".to_string()),
                ..line("Hel", Tone::Reply, "m4")
            }]
        );
    }

    #[test]
    fn an_assistant_reply_row_carries_its_request() {
        let mut page = Page::default();
        page.claimed("2026-11-26T12:00:00Z", None);
        page.text(0, MessageRole::Assistant, "hi");
        let read = page.read(&[], &Edits::new());
        let reply = read
            .lines
            .iter()
            .find(|line| line.tone == Tone::Reply)
            .expect("the reply line");
        assert_eq!(reply.request.as_deref(), Some("r1"));
    }
}
