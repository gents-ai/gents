import Proofs.Session.AgentReadTarget
import Proofs.Conformance.Family

deriving instance Lean.ToJson for Session.AgentReadTarget.OptionalId
deriving instance Lean.ToJson for Session.AgentReadTarget.ReadView
deriving instance Lean.ToJson for Session.AgentReadTarget.ReadArgValidation
deriving instance Lean.ToJson for Session.AgentReadTarget.OwnerMatch
deriving instance Lean.ToJson for Session.AgentReadTarget.ReadSessionDecision

attribute [conformance_function]
  Session.AgentReadTarget.validateArgs
  Session.AgentReadTarget.resolveReadSession
