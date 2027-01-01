use std::path::Path;

use gents_protocol::row::AgentRequest;
use gents_protocol::session::{SessionCreationCause, SessionScope};
use gents_store::config_client::ConfigAccess;

pub const WORKFLOW_RETURN: &str = "Return your answer in your final reply. The workflow collects it automatically; you do not need to message its caller. Use `agent` (`message`) only for another reachable session when the task requires it.";

pub const DELEGATED_ASSIGNMENT: &str = "This opening turn is an authorized assignment from the session that started you. Complete the task and return your answer in your final reply; the runtime delivers it to your caller automatically. Do not use `agent` (`message`) or `sessions` on your starter session.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestContextSection {
    Instructions,
    WorkingFolder,
    WorkflowReturn,
    DelegatedAssignment,
    SkillReminders,
    SessionId,
    CurrentTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestCreationContext {
    pub cause: Option<SessionCreationCause>,
    pub opening: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum RequestContextError {
    #[error("the session's creation receipt could not be read for the request context")]
    CreationReceipt(#[source] anyhow::Error),
}

/// Lean `PromptAssembly.RequestContext.sections`.
pub fn request_context_sections(
    instructions: bool,
    working_folder: bool,
    creation: Option<SessionCreationCause>,
    opening: bool,
    skill_reminders: bool,
    session_id: bool,
    current_time: bool,
) -> Vec<RequestContextSection> {
    let mut sections = Vec::with_capacity(7);
    if instructions {
        sections.push(RequestContextSection::Instructions);
    }
    if working_folder {
        sections.push(RequestContextSection::WorkingFolder);
    }
    if creation == Some(SessionCreationCause::PluginJob) {
        sections.push(RequestContextSection::WorkflowReturn);
    }
    if creation == Some(SessionCreationCause::AgentNew) && opening {
        sections.push(RequestContextSection::DelegatedAssignment);
    }
    if skill_reminders {
        sections.push(RequestContextSection::SkillReminders);
    }
    if session_id {
        sections.push(RequestContextSection::SessionId);
    }
    if current_time {
        sections.push(RequestContextSection::CurrentTime);
    }
    sections
}

/// The verified creation cause of `request`'s session and whether `request` is
/// that receipt's opening request, read as `access`, the Agent working the
/// request.
pub async fn request_creation_context(
    access: &ConfigAccess,
    request: &AgentRequest,
) -> Result<RequestCreationContext, RequestContextError> {
    let info = crate::session::origin::verified_creation_cause_and_opening(
        access,
        &SessionScope::of_request(request),
    )
    .await
    .map_err(RequestContextError::CreationReceipt)?;
    Ok(match info {
        Some(info) => RequestCreationContext {
            cause: Some(info.cause),
            opening: info.opening_request_doc_id == request.doc_id,
        },
        None => RequestCreationContext {
            cause: None,
            opening: false,
        },
    })
}

pub fn request_context_body(
    instructions: Option<String>,
    working_folder: Option<&Path>,
    creation: Option<SessionCreationCause>,
    opening: bool,
    skill_reminders: Option<String>,
    session_id: Option<&str>,
    current_time: Option<&str>,
) -> Option<String> {
    let mut instructions = instructions;
    let mut skill_reminders = skill_reminders.filter(|text| !text.trim().is_empty());
    let session_id = session_id.map(str::trim).filter(|id| !id.is_empty());
    let parts = request_context_sections(
        instructions.is_some(),
        working_folder.is_some(),
        creation,
        opening,
        skill_reminders.is_some(),
        session_id.is_some(),
        current_time.is_some(),
    )
    .into_iter()
    .filter_map(|section| match section {
        RequestContextSection::Instructions => instructions.take(),
        RequestContextSection::WorkingFolder => {
            working_folder.map(|folder| format!("Working folder: {}", folder.display()))
        }
        RequestContextSection::WorkflowReturn => Some(WORKFLOW_RETURN.to_owned()),
        RequestContextSection::DelegatedAssignment => Some(DELEGATED_ASSIGNMENT.to_owned()),
        RequestContextSection::SkillReminders => skill_reminders.take(),
        RequestContextSection::SessionId => session_id.map(|id| format!("Session ID: {id}")),
        RequestContextSection::CurrentTime => {
            current_time.map(|time| format!("Current time: {time}."))
        }
    })
    .collect::<Vec<_>>();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_context_sections_match_lean() {
        use gents_claude::origin::Cause;
        gents_lean_vocab::families::prompt_assembly_request_context_sections::replay(|i| {
            let creation = match i.creation {
                Cause::Client => None,
                Cause::AgentNew => Some(SessionCreationCause::AgentNew),
                Cause::TaskTrigger => Some(SessionCreationCause::TaskTrigger),
                Cause::PluginJob => Some(SessionCreationCause::PluginJob),
            };
            request_context_sections(
                i.instructions,
                i.working_folder,
                creation,
                i.opening,
                i.skill_reminders,
                i.session_id,
                i.current_time,
            )
        });
    }

    #[test]
    fn a_workflow_child_reads_its_instructions_then_where_its_answer_returns_then_current_time() {
        let child = request_context_body(
            Some("# Live workspace instructions".to_owned()),
            Some(Path::new("/repo/crate")),
            Some(SessionCreationCause::PluginJob),
            false,
            Some("<system-reminder>skill</system-reminder>".to_owned()),
            Some("sess-42"),
            Some("2026-12-08T21:30:00Z"),
        );
        assert_eq!(
            child.as_deref(),
            Some(
                format!(
                    "# Live workspace instructions\n\nWorking folder: /repo/crate\n\n{WORKFLOW_RETURN}\n\n<system-reminder>skill</system-reminder>\n\nSession ID: sess-42\n\nCurrent time: 2026-12-08T21:30:00Z."
                )
                .as_str()
            )
        );
        assert_eq!(
            request_context_body(
                None,
                None,
                Some(SessionCreationCause::AgentNew),
                true,
                None,
                None,
                None
            )
            .as_deref(),
            Some(DELEGATED_ASSIGNMENT)
        );
        assert_eq!(
            request_context_body(
                None,
                None,
                Some(SessionCreationCause::AgentNew),
                false,
                None,
                None,
                None
            ),
            None
        );
        assert_eq!(
            request_context_body(
                None,
                None,
                None,
                false,
                None,
                Some("  "),
                Some("2026-12-08T21:30:00Z")
            )
            .as_deref(),
            Some("Current time: 2026-12-08T21:30:00Z.")
        );
        assert_eq!(
            request_context_body(None, None, None, false, None, Some("sess-99"), None).as_deref(),
            Some("Session ID: sess-99")
        );
    }
}
