use gents_protocol::mcp::CallToolResponse;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModernProbeOutcome {
    DiscoveredModern,
    DiscoveredLegacyOnly,
    DiscoveredIncompatible,
    ModernProtocolError,
    AuthRefused,
    NonModernRejection,
    TransportOrServerFailure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientEraDecision {
    UseModern,
    FallbackToLegacyInitialize,
    FailAuthRefused,
    FailProtocol,
    FailTransport,
}

pub const fn decide_client_era(outcome: ModernProbeOutcome) -> ClientEraDecision {
    match outcome {
        ModernProbeOutcome::DiscoveredModern => ClientEraDecision::UseModern,
        ModernProbeOutcome::DiscoveredLegacyOnly | ModernProbeOutcome::NonModernRejection => {
            ClientEraDecision::FallbackToLegacyInitialize
        }
        ModernProbeOutcome::DiscoveredIncompatible | ModernProbeOutcome::ModernProtocolError => {
            ClientEraDecision::FailProtocol
        }
        ModernProbeOutcome::AuthRefused => ClientEraDecision::FailAuthRefused,
        ModernProbeOutcome::TransportOrServerFailure => ClientEraDecision::FailTransport,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpCallResponseKind {
    Complete,
    InputRequired,
    Task,
}

impl McpCallResponseKind {
    pub const fn of(response: &CallToolResponse) -> Self {
        match response {
            CallToolResponse::Complete(_) => Self::Complete,
            CallToolResponse::InputRequired(_) => Self::InputRequired,
            CallToolResponse::Task(_) => Self::Task,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpCallResponseAction {
    DeliverResult,
    RejectInputRequiredUnsupported,
    RejectUnsolicitedTask,
}

pub const fn decide_mcp_call_response(response: McpCallResponseKind) -> McpCallResponseAction {
    match response {
        McpCallResponseKind::Complete => McpCallResponseAction::DeliverResult,
        McpCallResponseKind::InputRequired => McpCallResponseAction::RejectInputRequiredUnsupported,
        McpCallResponseKind::Task => McpCallResponseAction::RejectUnsolicitedTask,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_client_era_decision_matches_lean() {
        gents_lean_vocab::families::tool_execution_mcp_protocol_decide_client_era::replay::<
            ClientEraDecision,
            ModernProbeOutcome,
        >(|input| decide_client_era(input.outcome));
    }

    #[test]
    fn mcp_call_response_decision_matches_lean() {
        gents_lean_vocab::families::tool_execution_mcp_protocol_decide_mcp_call_response::replay::<
            McpCallResponseAction,
            McpCallResponseKind,
        >(|input| decide_mcp_call_response(input.response));
    }
}
