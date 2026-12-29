import Proofs.Clients.ClientShell.Attention
import Proofs.Conformance.Family

namespace Attention

deriving instance Lean.ToJson for Turn
deriving instance Lean.ToJson for Session

attribute [conformance_function] sessionWaits

structure Fleet where
  name : String
  sessions : List Session
  deriving Lean.ToJson

private def failed (worker : Bool := false) (archived : Bool := false) (unseen : Bool := true) :
    Session :=
  { turn := .failed, worker, archived, unseen }

private def quiet (turn : Turn) : Session :=
  { turn, worker := false, archived := false, unseen := true }

private def fleets : List Fleet :=
  [ { name := "nothing_waits_on_an_empty_fleet", sessions := [] }
  , { name := "one_unseen_failure", sessions := [failed] }
  , { name := "each_unseen_failure_counts", sessions := [failed, failed, failed] }
  , { name := "seen_worker_and_archived_failures_are_not_counted"
    , sessions := [failed (unseen := false), failed (worker := true), failed (archived := true)] }
  , { name := "working_and_finished_sessions_are_not_counted"
    , sessions := [quiet .working, quiet .finished, quiet .waiting, quiet .stopped] }
  , { name := "mixed_sessions_count_only_unseen_failures"
    , sessions := [failed, quiet .working, failed, failed (unseen := false), quiet .finished] } ]

/-- How many things the menu bar menu says wait on the person, over fleets
mixing what counts with what does not. -/
@[conformance_family]
def waiting : Conformance.Family Fleet Nat where
  inputs := fleets
  model := fun fleet => count fleet.sessions

end Attention
