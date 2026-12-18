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

end Runtime.ParkOutcome
