import Proofs.Clients.ClientShell.Attention
import Proofs.Conformance.Family

namespace Attention

deriving instance Lean.ToJson for Turn
deriving instance Lean.ToJson for Session
deriving instance Lean.ToJson for Item

attribute [conformance_function] sessionWaits itemWaits

structure Fleet where
  name : String
  sessions : List Session
  items : List Item
  deriving Lean.ToJson

private def failed (worker : Bool := false) (archived : Bool := false) (unseen : Bool := true) :
    Session :=
  { turn := .failed, worker, archived, unseen }

private def asking (pending : Bool := true) (notice : Bool := false) (opened : Bool := false)
    (fresh : Bool := true) : Item :=
  { pending, notice, opened, fresh }

private def fleets : List Fleet :=
  [ { name := "nothing_waits_on_an_empty_fleet", sessions := [], items := [] }
  , { name := "one_unseen_failure", sessions := [failed], items := [] }
  , { name := "each_unseen_failure_counts", sessions := [failed, failed, failed], items := [] }
  , { name := "seen_worker_and_archived_failures_are_not_counted"
    , sessions := [failed (unseen := false), failed (worker := true), failed (archived := true)]
    , items := [] }
  , { name := "working_and_finished_sessions_are_not_counted"
    , sessions := [⟨.working, false, false, true⟩, ⟨.finished, false, false, true⟩,
        ⟨.waiting, false, false, true⟩, ⟨.stopped, false, false, true⟩]
    , items := [] }
  , { name := "one_new_question", sessions := [], items := [asking] }
  , { name := "opened_old_finished_and_settled_items_are_not_counted"
    , sessions := []
    , items := [asking (opened := true), asking (fresh := false), asking (notice := true),
        asking (pending := false)] }
  , { name := "failures_and_items_add_up"
    , sessions := [failed, ⟨.working, false, false, true⟩, failed]
    , items := [asking, asking (notice := true), asking] } ]

/-- How many things the menu bar menu says wait on the person, over fleets
mixing what counts with what does not. -/
@[conformance_family]
def waiting : Conformance.Family Fleet Nat where
  inputs := fleets
  model := fun fleet => count fleet.sessions fleet.items

end Attention
