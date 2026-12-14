import Proofs.Tools.MCPHealth.State
import Proofs.Session.ToolExecution.Policy

namespace Proofs.MCPHealth

def healthProjection : HealthState → ToolExecution.Health
  | .healthy      => .healthy
  | .degraded     => .stale
  | .evicted      => .unreachable
  | .reconnecting => .unreachable

namespace Coupling

theorem c1_evicted_blocks_dispatch (schema : ToolExecution.SchemaStatus) :
    ToolExecution.preflight (healthProjection .evicted) schema
      = .block .serviceUnavailable := by
  cases schema <;> rfl

theorem c2_reconnecting_blocks_dispatch (schema : ToolExecution.SchemaStatus) :
    ToolExecution.preflight (healthProjection .reconnecting) schema
      = .block .serviceUnavailable := by
  cases schema <;> rfl

theorem c3_healthy_dispatches
    (schema : ToolExecution.SchemaStatus) (hv : schema ≠ .invalid) :
    ToolExecution.preflight (healthProjection .healthy) schema = .dispatch := by
  cases schema
  · rfl
  · rfl
  · exact absurd rfl hv

theorem c4_degraded_dispatches
    (schema : ToolExecution.SchemaStatus) (hv : schema ≠ .invalid) :
    ToolExecution.preflight (healthProjection .degraded) schema = .dispatch := by
  cases schema
  · rfl
  · rfl
  · exact absurd rfl hv

end Coupling

namespace McpCatalog

/-- A flat tool may reuse a listing only on the same connection, before
invalidation and within its freshness interval. The interval also bounds
staleness on servers without a notification stream. -/
def reusable (current fresh : Bool) : Bool := current && fresh

/-- Discovery can finish out of order. Once a newer response has been
published, an older one may answer its caller but cannot replace it. -/
def publish (current newerPublished : Bool) : Bool := current && !newerPublished

theorem older_reply_never_replaces_newer (current : Bool) : publish current true = false := by
  cases current <;> rfl

theorem invalidated_never_reused (fresh : Bool) : reusable false fresh = false := rfl

/-- A fresh schema can never substitute for service health on the call
path. Conversely, a dispatchable service still needs a new listing after a
notification, even if the last probe succeeded. -/
theorem independent_health_and_revision (state : HealthState) (fresh : Bool) :
    reusable false fresh = false ∧
    (healthProjection state = .unreachable →
      ∀ schema, ToolExecution.preflight (healthProjection state) schema =
        .block .serviceUnavailable) := by
  refine ⟨invalidated_never_reused fresh, ?_⟩
  intro h schema
  rw [h]
  cases schema <;> rfl

end McpCatalog
end Proofs.MCPHealth
