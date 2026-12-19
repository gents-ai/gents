/-!
Protocol-version negotiation, client era detection, and `tools/call` wire
response handling for Streamable HTTP MCP under revision `2026-07-28`.
-/

namespace ToolExecution
namespace McpProtocol

/-- Wire variant decoded from a `tools/call` JSON-RPC result under MCP `2026-07-28`. -/
inductive CallResponseKind where
  /-- Final `CallToolResult` (`resultType: "complete"`, or omitted by a pre-`2026-07-28` server). -/
  | complete
  /-- Multi Round-Trip Request interim result (`resultType: "input_required"`). -/
  | inputRequired
  /-- Tasks extension handle (`resultType: "task"`, `CreateTaskResult`). -/
  | task
  deriving DecidableEq, Repr

/-- Pure handling decision for a decoded `tools/call` wire response when
`io.modelcontextprotocol/tasks` is not advertised by the client. -/
inductive CallResponseAction where
  | deliverResult
  | rejectInputRequiredUnsupported
  | rejectUnsolicitedTask
  deriving DecidableEq, Repr

def decideMcpCallResponse (response : CallResponseKind) : CallResponseAction :=
  match response with
  | .complete => .deliverResult
  | .inputRequired => .rejectInputRequiredUnsupported
  | .task => .rejectUnsolicitedTask

theorem complete_response_always_delivered :
    decideMcpCallResponse .complete = .deliverResult := rfl

theorem input_required_rejected_fail_closed :
    decideMcpCallResponse .inputRequired = .rejectInputRequiredUnsupported := rfl

theorem task_response_rejected_as_unsolicited :
    decideMcpCallResponse .task = .rejectUnsolicitedTask := rfl

theorem non_complete_never_delivered
    (response : CallResponseKind)
    (h_ne : response ≠ .complete) :
    decideMcpCallResponse response ≠ .deliverResult := by
  cases response <;> simp [decideMcpCallResponse] at h_ne ⊢

/-- Legacy MCP protocol revisions negotiated through `initialize`.

Per MCP `2026-07-28` versioning rules, `initialize` selects legacy
session-based semantics (`2025-11-25` and earlier) and never negotiates
`2026-07-28`. -/
inductive LegacyProtocolVersion where
  | v2025_11_25
  | v2025_06_18
  | v2025_03_26
  deriving DecidableEq, Repr

/-- Protocol version requested by a client on an `initialize` RPC. -/
inductive RequestedProtocolVersion where
  | v2026_07_28
  | v2025_11_25
  | v2025_06_18
  | v2025_03_26
  | other
  deriving DecidableEq, Repr

/-- Server version selection for an `initialize` handshake: honors a supported
legacy revision and falls back to the highest legacy revision (`2025-11-25`)
for any other requested value. -/
def negotiateLegacyInitializeVersion
    (requested : RequestedProtocolVersion) : LegacyProtocolVersion :=
  match requested with
  | .v2025_11_25 => .v2025_11_25
  | .v2025_06_18 => .v2025_06_18
  | .v2025_03_26 => .v2025_03_26
  | .v2026_07_28 => .v2025_11_25
  | .other => .v2025_11_25

theorem initialize_modern_request_falls_back_to_latest_legacy :
    negotiateLegacyInitializeVersion .v2026_07_28 = .v2025_11_25 := rfl

theorem initialize_unknown_request_falls_back_to_latest_legacy :
    negotiateLegacyInitializeVersion .other = .v2025_11_25 := rfl

/-- Observed outcome of a dual-era client's opening modern `2026-07-28`
`server/discover` probe over Streamable HTTP. -/
inductive ModernProbeOutcome where
  /-- `200 OK` with a valid `DiscoverResult` advertising `2026-07-28`. -/
  | discoveredModern
  /-- `200 OK` with a valid `DiscoverResult` advertising only legacy versions. -/
  | discoveredLegacyOnly
  /-- `200 OK` with a valid `DiscoverResult` advertising no supported version. -/
  | discoveredIncompatible
  /-- `400 Bad Request` carrying a recognized modern JSON-RPC error
  (`-32020`, `-32021`, or `-32022`). -/
  | modernProtocolError
  /-- HTTP `401`/`403` authorization challenge. -/
  | authRefused
  /-- HTTP `400`/`404`/`405` without a recognized modern JSON-RPC error, or a
  legacy `200 OK` non-`DiscoverResult` / JSON-RPC error response. -/
  | nonModernRejection
  /-- Network, timeout, or `5xx` server failure. -/
  | transportOrServerFailure
  deriving DecidableEq, Repr

/-- Action taken by a dual-era client after probing `server/discover`. -/
inductive ClientEraDecision where
  | useModern
  | fallbackToLegacyInitialize
  | failAuthRefused
  | failProtocol
  | failTransport
  deriving DecidableEq, Repr

/-- Pure dual-era Streamable HTTP client era-detection decision per MCP
`2026-07-28` versioning and backward-compatibility rules. -/
def decideClientEra (outcome : ModernProbeOutcome) : ClientEraDecision :=
  match outcome with
  | .discoveredModern => .useModern
  | .discoveredLegacyOnly => .fallbackToLegacyInitialize
  | .discoveredIncompatible => .failProtocol
  | .modernProtocolError => .failProtocol
  | .authRefused => .failAuthRefused
  | .nonModernRejection => .fallbackToLegacyInitialize
  | .transportOrServerFailure => .failTransport

theorem modern_error_never_falls_back :
    decideClientEra .modernProtocolError = .failProtocol := rfl

theorem auth_refusal_never_falls_back :
    decideClientEra .authRefused = .failAuthRefused := rfl

theorem legacy_only_discover_falls_back_to_initialize :
    decideClientEra .discoveredLegacyOnly = .fallbackToLegacyInitialize := rfl

theorem transport_failure_never_falls_back :
    decideClientEra .transportOrServerFailure = .failTransport := rfl

end McpProtocol
end ToolExecution
