import Proofs.Session.Retention
import Proofs.Conformance.Family

namespace Conformance.SessionRetention

open Lean _root_.SessionRetention

deriving instance ToJson for KeepReason, Facts, Decision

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
    ]
  model := retentionDecision

end Conformance.SessionRetention
