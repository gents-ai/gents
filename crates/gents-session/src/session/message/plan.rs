use anyhow::{Context, Result};
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;

use std::sync::Arc;

use gents_protocol::request_lifecycle::{SessionMessageCause, SessionMessageTarget};
use gents_store::config_client::ConfigAccess;

use super::{AgentMessageDelivery, Delivery, RenderedBody, SessionMessageGoals};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlanRefusal {
    #[error("cross-runtime agent delivery requires the authenticated HTTP delivery path, which is not available yet")]
    CrossRuntimeDeliveryUnsupported,
    #[error("session is stopped; use agent_resume before sending another message")]
    SessionStopped,
    #[error("a Task that declares a Goal requires an idle session")]
    GoalRequiresIdleSession,
}

pub struct MessageContent<'a> {
    pub rendered: RenderedBody,
    pub title: Option<&'a str>,
}

pub enum PlannedWrite {
    Request {
        create: gents_protocol::request_admission::AgentRequestCreate,
        delivery: Delivery,
    },
    Goal {
        create: gents_protocol::request_admission::AgentRequestCreate,
        objective: String,
        token_budget: Option<i64>,
        limits: gents_protocol::goal::GoalLimits,
    },
}

pub struct Plan {
    pub session_id: String,
    pub hop: u32,
    pub steer_head: Option<Option<String>>,
    pub interrupt_before_publish: bool,
    pub write: PlannedWrite,
}

impl Plan {
    pub async fn sign_agent_creation(
        &mut self,
        node_did: &str,
        parent: &gents_protocol::request_input::RequestInput,
        signer: &gents_store::identity::ManagedAgentSigner,
    ) -> Result<()> {
        let create = match &mut self.write {
            PlannedWrite::Request { create, .. } | PlannedWrite::Goal { create, .. } => create,
        };
        create.input.session_creation =
            Some(gents_protocol::request_input::SessionCreationIntent::AgentNew);
        create.input.cwd = parent.agent_new_cwd(create.node_did == node_did);
        anyhow::ensure!(
            signer.did() == create.admission.signer_did,
            "session creation signer differs from its admission actor"
        );
        crate::request::admission::sign_agent_request_create(signer, create).await
    }
    pub fn hop(&self) -> u32 {
        self.hop
    }

    pub fn request(
        session_id: String,
        hop: u32,
        create: gents_protocol::request_admission::AgentRequestCreate,
    ) -> Self {
        Self {
            session_id,
            hop,
            steer_head: None,
            interrupt_before_publish: false,
            write: PlannedWrite::Request {
                create,
                delivery: Delivery::Request,
            },
        }
    }

    /// The planned request when the plan is not Goal-backed.
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn planned_request(
        &self,
    ) -> Option<&gents_protocol::request_admission::AgentRequestCreate> {
        match &self.write {
            PlannedWrite::Request { create, .. } => Some(create),
            PlannedWrite::Goal { .. } => None,
        }
    }

    pub fn delivery(&self) -> Delivery {
        match self.write {
            PlannedWrite::Request { delivery, .. } => delivery,
            PlannedWrite::Goal { .. } => Delivery::Request,
        }
    }
}

#[cfg(feature = "embedded-node")]
pub async fn target_goal_assignment(
    node: &Arc<EmbeddedNode>,
    goals: &dyn SessionMessageGoals,
    cause: &SessionMessageCause,
    target: &SessionMessageTarget,
) -> Result<Option<gents_protocol::request_input::GoalAssignmentInput>> {
    use gents_protocol::request_input::GoalAssignmentInput;
    anyhow::ensure!(
        target.node_did == cause.caller_node_did,
        "cross-runtime agent delivery is not supported; the destination Goal is read only on its own runtime"
    );
    ConfigAccess::transact_local_readonly(
        node,
        Some(identity::Did::new(&cause.caller_agent_did)?),
        "session_message.target_goal",
        |txn| {
            Box::pin(async move {
                let Some(session) =
                    gents_store::config_client::agent_session::load_agent_session_row_in_txn(
                        txn,
                        &target.node_did,
                        &target.session_id,
                        Some(&cause.caller_agent_did),
                    )
                    .await?
                else {
                    return Ok(None);
                };
                anyhow::ensure!(
                    session.session.agent_did == target.agent_did,
                    "session-message target Agent differs from its canonical session"
                );
                let goal = goals
                    .session_goal_in_txn(txn, &target.node_did, &target.session_id)
                    .await?;
                Ok(goal.and_then(|goal| {
                    goal.assignment_root_request_doc_id
                        .map(|root| GoalAssignmentInput {
                            goal_id: goal.goal_id,
                            root_request_doc_id: Some(root),
                        })
                }))
            })
        },
    )
    .await
}

#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
pub async fn plan(
    node: &Arc<EmbeddedNode>,
    goals: &dyn SessionMessageGoals,
    cause: &SessionMessageCause,
    target: &SessionMessageTarget,
    content: MessageContent<'_>,
    interrupt: bool,
    signer: &gents_store::identity::ManagedAgentSigner,
) -> Result<Result<Plan, PlanRefusal>> {
    plan_with_delivery(
        node,
        goals,
        cause,
        target,
        content,
        if interrupt {
            AgentMessageDelivery::Interrupt
        } else {
            AgentMessageDelivery::Queue
        },
        signer,
    )
    .await
}

#[cfg(feature = "embedded-node")]
pub async fn plan_with_delivery(
    node: &Arc<EmbeddedNode>,
    goals: &dyn SessionMessageGoals,
    cause: &SessionMessageCause,
    target: &SessionMessageTarget,
    content: MessageContent<'_>,
    delivery: AgentMessageDelivery,
    signer: &gents_store::identity::ManagedAgentSigner,
) -> Result<Result<Plan, PlanRefusal>> {
    let MessageContent { rendered, title } = content;
    let request_id = uuid::Uuid::new_v4().to_string();
    if target.node_did != cause.caller_node_did {
        return Ok(Err(PlanRefusal::CrossRuntimeDeliveryUnsupported));
    }
    if crate::session::session_is_stopped(
        node,
        &identity::Did::new(&cause.caller_agent_did)?,
        &target.node_did,
        &target.session_id,
        Some(&cause.caller_agent_did),
    )
    .await?
    {
        return Ok(Err(PlanRefusal::SessionStopped));
    }
    let access = ConfigAccess::local_as(node.clone(), identity::Did::new(&cause.caller_agent_did)?);
    let active = match crate::request::interrupt::active_session_request_with_access(
        &access,
        &target.session_id,
        &target.node_did,
        Some(&cause.caller_agent_did),
    )
    .await?
    {
        Some(active) => {
            let active_doc_id = active
                .doc_id
                .as_deref()
                .context("active session request lacks physical identity")?;
            Some(
                crate::request::binding::load_agent_request_by_doc_id_with_access(
                    &access,
                    active_doc_id,
                )
                .await?
                .context("active session request disappeared")?,
            )
        }
        None => None,
    };
    let steer_head = (delivery == AgentMessageDelivery::Steer)
        .then(|| active.as_ref().map(|request| request.doc_id.clone()));
    let own_hop = match &active {
        Some(active) => active.request_hop.max(
            crate::session::load_session_current_hop(
                node,
                &identity::Did::new(&cause.caller_agent_did)?,
                &target.node_did,
                &target.session_id,
            )
            .await?,
        ),
        None => {
            crate::session::load_session_current_hop(
                node,
                &identity::Did::new(&cause.caller_agent_did)?,
                &target.node_did,
                &target.session_id,
            )
            .await?
        }
    };
    let hop = gents_protocol::request_lifecycle::next_request_hop(
        gents_protocol::request_lifecycle::RequestHopCause::CrossSession {
            cause_hop: cause.caller_hop,
        },
        own_hop,
    );
    let write = if let Some((objective, token_budget, limits)) = rendered.goal {
        if active.is_some() {
            return Ok(Err(PlanRefusal::GoalRequiresIdleSession));
        }
        let create = crate::request::lifecycle::build_session_message_request(
            cause,
            target,
            crate::request::lifecycle::SessionMessageRequest {
                content: &rendered.content,
                title,
                request_id: &request_id,
                retry_key: Some(format!("session-message:{}", cause.tool_call_doc_id)),
                hop,
                input: gents_protocol::request_input::RequestInput::default(),
            },
            signer,
        )
        .await?;
        PlannedWrite::Goal {
            create,
            objective,
            token_budget,
            limits,
        }
    } else {
        let steering = active.filter(|_| delivery != AgentMessageDelivery::Interrupt);
        let queue = steering
            .as_ref()
            .map(|active| gents_protocol::request_input::RequestQueue {
                delivery: if delivery == AgentMessageDelivery::Steer {
                    gents_protocol::request_input::QueueDelivery::Steer
                } else {
                    gents_protocol::request_input::QueueDelivery::Queue
                },
                position: None,
                source: gents_protocol::request_input::QueueSource::Steering,
                policy: gents_protocol::request_input::QueuePolicy::Append,
                key: None,
                queued_after_request_id: Some(active.request_id.clone()),
                interrupted_request_id: None,
                background_completion_wake_version: None,
            });
        PlannedWrite::Request {
            create: crate::request::lifecycle::materialize::build_session_message_request(
                cause,
                target,
                crate::request::lifecycle::materialize::SessionMessageRequest {
                    content: &rendered.content,
                    title,
                    request_id: &request_id,
                    retry_key: None,
                    hop,
                    input: gents_protocol::request_input::RequestInput {
                        queue,
                        goal_assignment: target_goal_assignment(node, goals, cause, target).await?,
                        ..Default::default()
                    },
                },
                signer,
            )
            .await?,
            delivery: match (&steering, delivery) {
                (None, _) => Delivery::Request,
                (Some(_), AgentMessageDelivery::Steer) => Delivery::Steering,
                (Some(_), _) => Delivery::Queued,
            },
        }
    };
    Ok(Ok(Plan {
        session_id: target.session_id.clone(),
        hop,
        steer_head,
        interrupt_before_publish: delivery == AgentMessageDelivery::Interrupt,
        write,
    }))
}
