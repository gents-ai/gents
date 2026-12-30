import Proofs.Session.Retention
import Proofs.Conformance.Family

namespace Conformance.SessionRetention

open Lean _root_.SessionRetention

deriving instance ToJson for KeepReason, Facts, Decision, SessionFacts

/-- Every fact known and clear, with last activity outside a sixty-unit window:
the one shape deletion starts from before a case changes a fact. -/
private def clearFacts : Facts :=
  { limit := some 60
    liveRequest := some false
    openWork := some false
    activeGoal := some false
    namedBy := some false
    keptParent := some false
    lastActivity := some 100
    now := 200 }

/-- The largest value the runtime's `u64` holds. -/
private def maxWord : Nat := 2 ^ 64 - 1

@[conformance_family]
def decision : Family Facts Decision where
  inputs :=
    [ { clearFacts with limit := none }
    , { clearFacts with liveRequest := none }
    , { clearFacts with openWork := none }
    , { clearFacts with activeGoal := none }
    , { clearFacts with namedBy := none }
    , { clearFacts with keptParent := none }
    , { clearFacts with lastActivity := none }
    , { clearFacts with liveRequest := some true }
    , { clearFacts with openWork := some true }
    , { clearFacts with activeGoal := some true }
    , { clearFacts with namedBy := some true }
    , { clearFacts with keptParent := some true }
    , { clearFacts with now := 159 }
    , { clearFacts with now := 160 }
    , clearFacts
    , { clearFacts with limit := none, liveRequest := none }
    , { clearFacts with liveRequest := none, openWork := some true }
    , { clearFacts with liveRequest := some true, openWork := none }
    , { clearFacts with liveRequest := some true, openWork := some true }
    , { clearFacts with openWork := some true, activeGoal := some true }
    , { clearFacts with activeGoal := some true, namedBy := some true }
    , { clearFacts with namedBy := some true, keptParent := some true }
    , { clearFacts with keptParent := some true, now := 159 }
    , { clearFacts with keptParent := none, now := 159 }
    , { clearFacts with now := 99 }
    , { clearFacts with limit := some 1, lastActivity := some maxWord, now := maxWord }
    , { clearFacts with limit := some maxWord, lastActivity := some 1, now := maxWord }
    , { clearFacts with limit := some 0, lastActivity := some maxWord, now := maxWord }
    ]
  model := retentionDecision

structure PlanRow where
  sessionId : Nat
  decision : Decision
  deriving ToJson

@[conformance_family]
def plan : Family (List SessionFacts) (List PlanRow) where
  inputs :=
    [ []
    , [ ⟨1, none, clearFacts⟩ ]
    , [ ⟨1, none, clearFacts⟩
      , ⟨2, some 1, { clearFacts with lastActivity := some 190 }⟩ ]
    , [ ⟨1, none, clearFacts⟩
      , ⟨2, some 1, clearFacts⟩
      , ⟨3, some 2, { clearFacts with lastActivity := some 190 }⟩ ]
    , [ ⟨1, none, clearFacts⟩
      , ⟨2, some 1, clearFacts⟩
      , ⟨3, some 2, clearFacts⟩ ]
    , [ ⟨1, some 2, clearFacts⟩
      , ⟨2, some 1, clearFacts⟩ ]
    , [ ⟨1, some 2, clearFacts⟩
      , ⟨2, some 1, { clearFacts with lastActivity := some 190 }⟩ ]
    , [ ⟨2, some 1, clearFacts⟩ ]
    , [ ⟨1, none, clearFacts⟩
      , ⟨2, some 1, clearFacts⟩
      , ⟨3, some 1, { clearFacts with lastActivity := some 190 }⟩ ]
    , [ ⟨1, none, { clearFacts with lastActivity := some 190 }⟩
      , ⟨2, some 1, clearFacts⟩ ]
    , [ ⟨1, none, clearFacts⟩
      , ⟨2, some 1, { clearFacts with openWork := none }⟩ ]
    , [ ⟨1, none, { clearFacts with keptParent := some true }⟩ ]
    , [ ⟨1, none, { clearFacts with keptParent := none }⟩ ] ]
  model sessions := (retentionPlan sessions).map fun (id, decision) => ⟨id, decision⟩

end Conformance.SessionRetention
