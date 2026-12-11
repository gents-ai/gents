import Proofs.Clients.ClientShell.Attention
import Proofs.Conformance.Family

namespace Attention

deriving instance Lean.ToJson for Turn
deriving instance Lean.ToJson for Session
deriving instance Lean.ToJson for Item

attribute [conformance_function] sessionWaits itemWaits

deriving instance Lean.ToJson for Thread

structure Fleet where
  name : String
  threads : List Thread
  loose : List Item
  deriving Lean.ToJson

private def failed (worker : Bool := false) (archived : Bool := false) (unseen : Bool := true) :
    Session :=
  { turn := .failed, worker, archived, unseen }

private def quiet (turn : Turn) : Session :=
  { turn, worker := false, archived := false, unseen := true }

private def asking (pending : Bool := true) (notice : Bool := false) (opened : Bool := false)
    (fresh : Bool := true) : Item :=
  { pending, notice, opened, fresh }

private def alone (session : Session) : Thread := { session, notices := [] }

private def fleets : List Fleet :=
  [ { name := "nothing_waits_on_an_empty_fleet", threads := [], loose := [] }
  , { name := "one_unseen_failure", threads := [alone failed], loose := [] }
  , { name := "each_unseen_failure_counts"
    , threads := [alone failed, alone failed, alone failed], loose := [] }
  , { name := "seen_worker_and_archived_failures_are_not_counted"
    , threads := [alone (failed (unseen := false)), alone (failed (worker := true)),
        alone (failed (archived := true))]
    , loose := [] }
  , { name := "working_and_finished_sessions_are_not_counted"
    , threads := [alone (quiet .working), alone (quiet .finished), alone (quiet .waiting),
        alone (quiet .stopped)]
    , loose := [] }
  , { name := "a_failure_and_its_notice_are_one", threads := [⟨failed, [asking]⟩], loose := [] }
  , { name := "a_session_with_several_waiting_notices_is_one"
    , threads := [⟨quiet .finished, [asking, asking, asking (notice := true)]⟩], loose := [] }
  , { name := "a_failure_and_an_item_its_session_does_not_show_are_two"
    , threads := [alone failed], loose := [asking] }
  , { name := "a_seen_failure_with_its_notice_opened_is_quiet"
    , threads := [⟨failed (unseen := false), [asking (opened := true)]⟩], loose := [] }
  , { name := "one_new_loose_item", threads := [], loose := [asking] }
  , { name := "opened_old_finished_and_settled_items_are_not_counted"
    , threads := []
    , loose := [asking (opened := true), asking (fresh := false), asking (notice := true),
        asking (pending := false)] }
  , { name := "threads_and_loose_items_add_up"
    , threads := [⟨failed, [asking]⟩, alone (quiet .working), alone failed,
        ⟨quiet .finished, [asking]⟩]
    , loose := [asking, asking (notice := true), asking] } ]

/-- How many things the menu bar menu says wait on the person, over fleets
mixing what counts with what does not. -/
@[conformance_family]
def waiting : Conformance.Family Fleet Nat where
  inputs := fleets
  model := fun fleet => count fleet.threads fleet.loose

end Attention
