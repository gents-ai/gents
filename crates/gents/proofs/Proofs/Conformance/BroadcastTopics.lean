import Proofs.P2P.BroadcastTopics
import Proofs.Conformance.Family

namespace BroadcastTopics

deriving instance Lean.ToJson for
  TopicPolicy, BroadcastTarget, BroadcastOutcome, CatchUpDecision, SummaryLogAction

attribute [conformance_function] decideBroadcastTarget decideCatchUp decideFailureLog

end BroadcastTopics
