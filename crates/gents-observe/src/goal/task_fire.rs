use super::*;

#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskGoalFireIdentity {
    pub session_id: String,
    pub request_id: String,
    pub retry_key: String,
}

#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TaskGoalRequestBinding {
    #[serde(default)]
    pub node_did: String,
    #[serde(default)]
    pub agent_did: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub retry_key: String,
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskGoalFireRecoveryDisposition {
    Absent,
    Recovered,
    Conflict,
}

#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskGoalFireRecoveryDecision {
    pub disposition: TaskGoalFireRecoveryDisposition,
    pub recovered_request_id: Option<String>,
    pub checkpointable: bool,
}

#[doc(hidden)]
pub fn decide_task_goal_fire_recovery(
    expected: &TaskGoalRequestBinding,
    observed: Option<&TaskGoalRequestBinding>,
) -> TaskGoalFireRecoveryDecision {
    match observed {
        None => TaskGoalFireRecoveryDecision {
            disposition: TaskGoalFireRecoveryDisposition::Absent,
            recovered_request_id: None,
            checkpointable: false,
        },
        Some(observed) if observed == expected => TaskGoalFireRecoveryDecision {
            disposition: TaskGoalFireRecoveryDisposition::Recovered,
            recovered_request_id: Some(observed.request_id.clone()),
            checkpointable: true,
        },
        Some(_) => TaskGoalFireRecoveryDecision {
            disposition: TaskGoalFireRecoveryDisposition::Conflict,
            recovered_request_id: None,
            checkpointable: false,
        },
    }
}

#[doc(hidden)]
pub fn task_goal_fire_identity(
    node_did: &str,
    task_id: &str,
    fire_key: &str,
) -> TaskGoalFireIdentity {
    let scope = gents_protocol::trigger_delivery::task_goal_fire_scope(node_did, task_id, fire_key);
    TaskGoalFireIdentity {
        session_id: gents_protocol::trigger_delivery::task_goal_session_id(
            node_did, task_id, fire_key,
        ),
        request_id: format!("task-goal-request:{scope}"),
        retry_key: format!("task-goal-retry:{scope}"),
    }
}

pub fn task_goal_fire_key<'a>(request_id: &'a str, expected_owner: &str) -> Option<&'a str> {
    let scope = request_id.strip_prefix("task-goal-request:")?;
    let (owner, _, fire) = gents_protocol::trigger_delivery::parse_task_goal_fire_scope(scope)?;
    (owner == expected_owner).then_some(fire)
}
