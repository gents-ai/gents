import Mathlib.Tactic.Cases

/-! What a returning MCP service gets back: its parked connects, and the tools
an Agent's surface was built without. -/

namespace Proofs.MCPHealth.Recovery

/-- Why the pool parked an endpoint's next connects. -/
inductive StrikeCause where
  | connectFailed
  | sessionPoisoned
  deriving DecidableEq, Repr

/-- Whether a successful health probe of the endpoint, as the same caller,
ends its park.

Decision: a park after failed connects only waits for the endpoint to serve,
and the probe has just observed that. A poisoned session was opened by an
endpoint that does serve, so a probe is no evidence against it and the park
stands. The strikes stay either way, so an endpoint that fails again parks for
longer.

Decision: a probe that connected before a failure and reports after it ends
that park early. It costs one connect, which strikes again if it fails, so the
race is left to the probe's own period. -/
def probeReleasesPark : StrikeCause → Bool
  | .connectFailed => true
  | .sessionPoisoned => false

/-- What listing a flat service's tools found while a surface was built. -/
inductive Listing where
  | listed
  /-- Its configuration offers no route: it is disabled, or not selected as the
  surface was resolved. -/
  | unconfigured
  | unavailable
  /-- The store could not answer; it says nothing about the service. -/
  | storeUnavailable
  deriving DecidableEq, Repr

/-- How a surface presents a flat service. -/
inductive Presentation where
  | flat
  | discovery
  | omit
  | failBuild
  deriving DecidableEq, Repr

/-- The presentation of a flat service whose tools were listed or not.

Decision: a surface outlives the outage it was built in, and an unlisted
service has no tool names to offer. An optional one is offered through the
discovery tools instead, under the same selection: the model is told that it is
unavailable and reaches it once it serves, without a new surface. One its
configuration withholds is not an outage, and is left out until a configuration
change builds another surface. A required one fails the build, as does a store
that could not answer. -/
def presentation (required : Bool) : Listing → Presentation
  | .listed => .flat
  | .unconfigured => if required then .failBuild else .omit
  | .unavailable => if required then .failBuild else .discovery
  | .storeUnavailable => .failBuild

theorem an_outage_never_drops_a_service (required : Bool) :
    presentation required .unavailable ≠ .omit := by
  cases required <;> decide

theorem a_required_service_is_flat_or_fails (listing : Listing) :
    presentation true listing = .flat ∨ presentation true listing = .failBuild := by
  cases listing <;> decide

end Proofs.MCPHealth.Recovery
