import Lean

namespace Runtime.ParkOutcome

open Lean

/-- What one park transaction answered: the request parked, it was already
parked, it was no longer the execution's to park, the park refused on a
precondition, or the park itself failed. -/
inductive ParkAttempt where
  | parked
  | alreadyParked
  | lost
  | refused
  | errored
  deriving DecidableEq, Repr, ToJson

/-- Whether the execution still holds its lease when the park is decided. -/
inductive Ownership where
  | owned
  | notOwned
  | unknown
  deriving DecidableEq, Repr, ToJson

/-- What the daemon reports for one park attempt. -/
inductive ParkDisposition where
  | parked
  | ownershipLost
  | uncertainParking
  | failed
  deriving DecidableEq, Repr, ToJson

/-- Decision: what follows one park attempt. A parked request waits for the
provider. A park that found the request no longer streaming is ownership loss
only when the lease says so. A park that failed is never this execution's
failure to report: the lease lapses and recovery redrives the request. A `lost`
park the lease still says it owns fails, because the park saw the request leave
Processing. A refused park wrote nothing and would refuse again, so an owner
fails it. -/
def parkDisposition (attempt : ParkAttempt) (ownership : Ownership) : ParkDisposition :=
  match attempt, ownership with
  | .parked, _ => .parked
  | .alreadyParked, _ => .parked
  | .lost, .notOwned => .ownershipLost
  | .lost, .unknown => .uncertainParking
  | .lost, .owned => .failed
  | .refused, .owned => .failed
  | .refused, .notOwned => .ownershipLost
  | .refused, .unknown => .uncertainParking
  | .errored, _ => .uncertainParking

/-- A park error never fails a request that may still resume. -/
theorem errored_never_fails (ownership : Ownership) :
    parkDisposition .errored ownership ≠ .failed := by
  cases ownership <;> decide

/-- A refused park fails only when the execution still owns its lease. -/
theorem refused_owned_fails :
    parkDisposition .refused .owned = .failed := by
  decide

/-- A refused park by an execution that lost its lease is ownership loss. -/
theorem refused_not_owned_loses_ownership :
    parkDisposition .refused .notOwned = .ownershipLost := by
  decide

/-- Decision: what the daemon does when a graceful-shutdown park transaction
errored (not a precondition refusal). If a follow-up read confirms the request
already landed in `WaitingForBackend`, reconcile it as parked. If the park did
not commit and this execution still owns its lease, fail honestly with the
shutdown reason rather than exiting with a live lease that would later expire
as `execution lease expired`. If ownership was lost, yield to the revoking
owner; if ownership cannot be determined, report uncertain parking. -/
def shutdownParkErrorAction
    (alreadyParked : Bool)
    (ownership : Ownership) : ParkDisposition :=
  if alreadyParked then
    .parked
  else
    match ownership with
    | .owned => .failed
    | .notOwned => .ownershipLost
    | .unknown => .uncertainParking

/-- A committed shutdown park is reconciled as parked regardless of ownership read. -/
theorem shutdown_park_error_reconciles_committed_park (ownership : Ownership) :
    shutdownParkErrorAction true ownership = .parked := rfl

/-- An uncommitted shutdown park while still owned fails honestly instead of
leaving a live lease to expire. -/
theorem shutdown_park_error_owned_fails_honestly :
    shutdownParkErrorAction false .owned = .failed := rfl

/-- An uncommitted shutdown park after ownership loss yields to the revoking owner. -/
theorem shutdown_park_error_not_owned_yields :
    shutdownParkErrorAction false .notOwned = .ownershipLost := rfl

/-- An uncommitted shutdown park with unknown ownership stays uncertain. -/
theorem shutdown_park_error_unknown_stays_uncertain :
    shutdownParkErrorAction false .unknown = .uncertainParking := rfl

end Runtime.ParkOutcome
