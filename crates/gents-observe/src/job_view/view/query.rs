use gents_protocol::job::{JobState, JobView};
use gents_protocol::operations::job::{JobListInput, JobQueryError, JobViewInput};
use gents_store::config_client::ConfigAccess;

use super::super::children::split_address;
use super::{JobFilter, JobKey, StateFilter};

const ALL_STATES: [JobState; 7] = [
    JobState::Running,
    JobState::Paused,
    JobState::AwaitingUser,
    JobState::Completed,
    JobState::Failed,
    JobState::Cancelled,
    JobState::TimedOut,
];

fn job_filter(input: JobListInput) -> JobFilter {
    JobFilter {
        session_id: input.session_id.filter(|id| !id.is_empty()),
        state: StateFilter::States(
            input
                .states
                .filter(|states| !states.is_empty())
                .unwrap_or_else(|| ALL_STATES.to_vec()),
        ),
        plugin: input.plugin.filter(|plugin| !plugin.is_empty()),
    }
}

fn job_key(input: JobViewInput) -> Result<JobKey, JobQueryError> {
    match (
        input.address.filter(|address| !address.is_empty()),
        input.row_doc_id.filter(|id| !id.is_empty()),
    ) {
        (Some(address), None) => split_address(&address)
            .map(|(session_id, tool_call_id)| JobKey::Address {
                session_id,
                tool_call_id,
            })
            .ok_or(JobQueryError::InvalidAddress),
        (None, Some(id)) => Ok(JobKey::RowDocId(id)),
        _ => Err(JobQueryError::InvalidSelector),
    }
}

pub async fn list(
    access: &ConfigAccess,
    input: JobListInput,
) -> Result<Vec<JobView>, JobQueryError> {
    let node = input.node_did.clone();
    Ok(super::list_scoped_jobs(access, &job_filter(input), Some(node)).await?)
}

pub async fn get(access: &ConfigAccess, input: JobViewInput) -> Result<JobView, JobQueryError> {
    let node = input.node_did.clone();
    Ok(super::load_scoped_job_view(access, None, job_key(input)?, Some(node)).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_absent_or_empty_state_set_keeps_every_state() {
        gents_lean_vocab::families::job_read_filters::replay(|input| {
            let states = input.states.as_ref().map(|states| {
                states
                    .iter()
                    .map(|s| serde_json::from_value(serde_json::json!(s)).unwrap())
                    .collect()
            });
            let filter = job_filter(JobListInput {
                states,
                ..Default::default()
            });
            let StateFilter::States(actual) = filter.state;
            serde_json::from_value(serde_json::to_value(actual).unwrap()).unwrap()
        });
    }

    #[test]
    fn a_view_names_its_row_by_address_or_doc_id_alone() {
        use gents_lean_vocab::families::job_read_selectors::SelectorOutput;
        gents_lean_vocab::families::job_read_selectors::replay(|input| {
            let input = JobViewInput {
                address: input.address.clone(),
                row_doc_id: input.row_doc_id.clone(),
                ..Default::default()
            };
            match job_key(input) {
                Ok(JobKey::Address {
                    session_id,
                    tool_call_id,
                }) => SelectorOutput {
                    kind: "address".into(),
                    session_id: Some(session_id),
                    tool_call_id: Some(tool_call_id),
                    row_doc_id: None,
                },
                Ok(JobKey::RowDocId(row_doc_id)) => SelectorOutput {
                    kind: "row".into(),
                    session_id: None,
                    tool_call_id: None,
                    row_doc_id: Some(row_doc_id),
                },
                Err(JobQueryError::InvalidAddress) => SelectorOutput {
                    kind: "invalid_address".into(),
                    session_id: None,
                    tool_call_id: None,
                    row_doc_id: None,
                },
                Err(JobQueryError::InvalidSelector) => SelectorOutput {
                    kind: "invalid_selector".into(),
                    session_id: None,
                    tool_call_id: None,
                    row_doc_id: None,
                },
                Err(error) => panic!("{error}"),
            }
        });
    }
}
