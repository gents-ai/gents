import Proofs.Session.PromptAssembly.MessageTime
import Proofs.Conformance.Family

namespace Conformance.MessageTime

open Lean PromptAssembly.MessageTime

deriving instance ToJson for Mode, Kind, PersistedTime, Stamp

structure Input where
  mode : Mode
  kind : Kind
  time : PersistedTime
  deriving ToJson

@[conformance_family]
def stamps : Family Input (Option Stamp) where
  inputs := [.none, .user, .userAndTools, .all].flatMap fun mode =>
    [.operator, .completion, .assistant, .unknown].flatMap fun kind =>
      ([⟨none, none⟩, ⟨some 120, none⟩, ⟨some 120, some 60⟩,
        ⟨some 60, some 120⟩, ⟨some (-120), some (-180)⟩] : List PersistedTime).map
          fun time => ⟨mode, kind, time⟩
  model := fun i => stamp i.mode i.kind i.time

deriving instance Lean.ToJson for OperatorEvidence

@[conformance_family]
def operatorAttribution : Conformance.Family OperatorEvidence Bool where
  inputs := [true, false].flatMap fun person =>
    [true, false].flatMap fun signer =>
      [true, false].flatMap fun receipt =>
        [true, false].flatMap fun binding =>
          [true, false].map fun parent => ⟨person, signer, receipt, binding, parent⟩
  model := isOperator

end Conformance.MessageTime
