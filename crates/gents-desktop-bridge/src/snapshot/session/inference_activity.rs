use crate::client_runtime::{ClientRuntime, InferenceActivity, ObservedActivity};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;

pub(crate) fn active_generation<'a>(
    request: &'a AgentRequestRow,
    node: &str,
    session: &str,
    request_id: &str,
) -> Option<&'a str> {
    if request.request_id != request_id
        || request.node_did.as_deref() != Some(node)
        || request.session_id.as_deref() != Some(session)
        || !matches!(
            request.lifecycle_state,
            Some(RequestLifecycleState::Claimed | RequestLifecycleState::Processing)
        )
    {
        return None;
    }
    request.execution_generation.as_deref()
}

pub(crate) async fn read_activity(
    core: &ClientRuntime,
    request: &AgentRequestRow,
    node: &str,
    session: &str,
    request_id: &str,
) -> anyhow::Result<SessionInference> {
    if request.request_id != request_id
        || request.node_did.as_deref() != Some(node)
        || request.session_id.as_deref() != Some(session)
        || !matches!(
            request.lifecycle_state,
            Some(RequestLifecycleState::Claimed | RequestLifecycleState::Processing)
        )
    {
        return Ok(SessionInference::default());
    }
    match active_generation(request, node, session, request_id) {
        Some(generation) => {
            let key = gents_inference::inference_observation::InferenceKey {
                node: node.to_owned(),
                session: session.to_owned(),
                request: request_id.to_owned(),
                generation: generation.to_owned(),
            };
            project_activity(core.read_inference_activity(&key).await)
        }
        None => Ok(SessionInference::default()),
    }
}

/// The session's inference activity label, and the model the provider
/// refused while the label is `credits_required`.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct SessionInference {
    pub activity: Option<String>,
    pub refused_model: Option<String>,
}

fn project_activity(
    observed: anyhow::Result<Option<ObservedActivity>>,
) -> anyhow::Result<SessionInference> {
    let (activity, refused_model) = match observed {
        Ok(Some(ObservedActivity {
            activity,
            refused_model,
        })) => (Ok(Some(activity)), refused_model),
        Ok(None) => (Ok(None), None),
        Err(error) => (Err(error), None),
    };
    let activity = match activity {
        Ok(Some(InferenceActivity::Compacting)) => "compacting",
        Ok(Some(InferenceActivity::Working)) => "working",
        Ok(Some(InferenceActivity::Waiting)) => "waiting",
        Ok(Some(InferenceActivity::Retrying)) => "retrying",
        Ok(Some(InferenceActivity::CreditsRequired)) => "credits_required",
        Ok(Some(InferenceActivity::AwaitingProvider)) => "awaiting_provider",
        Ok(Some(InferenceActivity::Unavailable)) => "unavailable",
        Ok(None) => return Ok(SessionInference::default()),
        Err(error) => {
            let classified =
                gents_store::client_error::BridgeError::classify_transport_error(error);
            if classified.code == gents_store::client_error::BridgeErrorCode::PermissionDenied {
                return Err(classified.into());
            }
            "unavailable"
        }
    };
    Ok(SessionInference {
        activity: Some(activity.to_owned()),
        refused_model,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compaction_reaches_the_turn_activity_line() {
        let result = project_activity(Ok(Some(ObservedActivity {
            activity: InferenceActivity::Compacting,
            refused_model: None,
        })))
        .unwrap();
        assert_eq!(result.activity.as_deref(), Some("compacting"));
        assert!(result.refused_model.is_none());
    }

    #[test]
    fn unavailable_activity_is_distinct_from_hidden_activity() {
        let observed = |activity| {
            Ok(Some(ObservedActivity {
                activity,
                refused_model: None,
            }))
        };
        assert_eq!(
            project_activity(observed(InferenceActivity::Unavailable))
                .unwrap()
                .activity,
            Some("unavailable".to_owned())
        );
        assert_eq!(
            project_activity(Ok(None)).unwrap(),
            SessionInference::default()
        );
    }
}
