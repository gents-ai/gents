use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use serde::Deserialize;
use serde_json::{json, Value};

use gents_loop::tool::{ToolDefinition, ToolRequestContext};
use gents_protocol::question::Question;
use gents_protocol::row::QuestionRow;
use gents_protocol::tool_names::ASK_TOOL_NAME;
use gents_store::config_client::ConfigAccess;

pub(crate) const NO_ADDRESSEE: &str = "no one to ask for this run. Decide yourself, or put the question in your reply; whoever started you reads it.";

const DESCRIPTION: &str = "Ask the person this run answers to a decision you cannot make yourself. Give a short title and a question with 2-4 options, or no options and allow_free_text. Asking never waits: after the call, end your turn. The answer arrives in this session as a new message, and the run continues from there. Asking again with the same title and question returns the first question.";

#[derive(Debug, thiserror::Error)]
pub enum AskToolError {
    #[error("{0}")]
    Refused(String),
    #[error("{0:#}")]
    Other(#[from] anyhow::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AskDecision {
    File,
    NoRequest,
    Withheld,
    BlankTitle,
    InvalidQuestion,
    NotTheAsker,
}

pub(crate) const NO_REQUEST: &str =
    "ask needs an admitted request; it cannot run outside a session";
pub(crate) const WITHHELD: &str = "ask is withheld for this request";
pub(crate) const BLANK_TITLE: &str = "title must not be empty";
pub(crate) const NOT_THE_ASKER: &str = "ask runs as the asking Agent";

pub(crate) fn ask_decision(
    admitted: bool,
    withheld: bool,
    title_blank: bool,
    question_valid: bool,
    as_asker: bool,
) -> AskDecision {
    if !admitted {
        AskDecision::NoRequest
    } else if withheld {
        AskDecision::Withheld
    } else if title_blank {
        AskDecision::BlankTitle
    } else if !question_valid {
        AskDecision::InvalidQuestion
    } else if !as_asker {
        AskDecision::NotTheAsker
    } else {
        AskDecision::File
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskParams {
    pub title: String,
    pub question: Question,
}

#[derive(Clone)]
pub struct AskTool {
    node: Arc<EmbeddedNode>,
    access: ConfigAccess,
}

impl AskTool {
    pub fn new(node: Arc<EmbeddedNode>, access: ConfigAccess) -> Self {
        Self { node, access }
    }

    async fn ask(
        &self,
        params: AskParams,
        request: Option<&ToolRequestContext>,
    ) -> std::result::Result<String, AskToolError> {
        let title = params.title.trim().to_owned();
        let invalid = params.question.validate().err();
        let actor = self.access.actor_did();
        let as_asker = request.is_some_and(|request| actor.as_deref() == Some(&request.agent_did));
        let request = match (
            ask_decision(
                request.is_some(),
                request.is_some_and(|request| request.withhold_ask),
                title.is_empty(),
                invalid.is_none(),
                as_asker,
            ),
            request,
            invalid,
        ) {
            (AskDecision::File, Some(request), _) => request,
            (AskDecision::Withheld, ..) => return Err(AskToolError::Refused(WITHHELD.into())),
            (AskDecision::InvalidQuestion, _, Some(error)) => {
                return Err(AskToolError::Refused(error.to_string()))
            }
            (AskDecision::BlankTitle, ..) => return Err(AskToolError::Refused(BLANK_TITLE.into())),
            (AskDecision::NotTheAsker, ..) => {
                return Err(AskToolError::Refused(NOT_THE_ASKER.into()))
            }
            (AskDecision::NoRequest | AskDecision::File | AskDecision::InvalidQuestion, ..) => {
                return Err(AskToolError::Refused(NO_REQUEST.into()))
            }
        };
        let addressee = super::addressee(&self.node, &self.access, request)
            .await?
            .ok_or_else(|| AskToolError::Refused(NO_ADDRESSEE.into()))?;
        let (outcome, row) = super::file(
            &self.access,
            super::FileQuestion {
                node_did: &request.node_did,
                addressee_did: &addressee,
                session_id: &request.session_id,
                request_id: &request.request_id,
                request_doc_id: &request.request_doc_id,
                title: &title,
                question: &params.question,
                occasion: None,
            },
        )
        .await?;
        Ok(receipt(&row, outcome.as_str()))
    }
}

fn receipt(row: &QuestionRow, outcome: &str) -> String {
    json!({
        "outcome": outcome,
        "question": {
            "doc_id": row.doc_id,
            "title": row.title,
            "status": row.status,
            "addressee_did": row.addressee_did,
        },
        "next": "End your turn now. The answer arrives in this session as a new message.",
    })
    .to_string()
}

fn parameters() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["title", "question"],
        "properties": {
            "title": {"type": "string", "description": "A short name for the decision."},
            "question": {
                "type": "object",
                "additionalProperties": false,
                "required": ["prompt"],
                "properties": {
                    "prompt": {"type": "string"},
                    "options": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["id", "label"],
                            "properties": {
                                "id": {"type": "string"},
                                "label": {"type": "string"},
                                "description": {"type": "string"},
                                "prompt": {"type": "string", "description": "Editable text the person can change; needs a single choice and allow_free_text."}
                            }
                        }
                    },
                    "multi_select": {"type": "boolean"},
                    "allow_free_text": {"type": "boolean"},
                    "optional": {"type": "boolean", "description": "The person may Skip."},
                    "recommended_order": {"type": "array", "items": {"type": "string"}, "description": "Every option id once, best first; multi_select only."}
                }
            }
        }
    })
}

impl gents_loop::tool::Tool for AskTool {
    const NAME: &'static str = ASK_TOOL_NAME;
    type Error = AskToolError;
    type Args = AskParams;
    type Output = String;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        ToolDefinition {
            name: ASK_TOOL_NAME.to_owned(),
            description: DESCRIPTION.to_owned(),
            parameters: parameters(),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        _context: &gents_loop::tool::ToolCallEnvelope,
    ) -> std::result::Result<Self::Output, Self::Error> {
        self.ask(args, None).await
    }

    async fn call_with_request(
        &self,
        args: Self::Args,
        _context: &gents_loop::tool::ToolCallEnvelope,
        request: &ToolRequestContext,
    ) -> std::result::Result<Self::Output, Self::Error> {
        self.ask(args, Some(request)).await
    }
}

#[cfg(test)]
mod conformance {
    use super::*;

    #[test]
    fn ask_decides_as_the_model_says() {
        gents_lean_vocab::families::question_ask_decision::replay(|case| {
            ask_decision(
                case.admitted,
                case.withheld,
                case.title_blank,
                case.question_valid,
                case.as_asker,
            )
        });
    }
}
