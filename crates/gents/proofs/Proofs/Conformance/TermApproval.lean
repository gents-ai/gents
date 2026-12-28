import Proofs.Store.TermApproval
import Proofs.Conformance.Family

namespace TermApproval

deriving instance Lean.ToJson for Approvers, Refusal, Next, HolderBinding, ApprovalScheme

attribute [conformance_function] approvers afterRefusal approvalScheme

end TermApproval

namespace Conformance.TermApproval

open Lean

structure ApprovalCountInput where
  required : Nat
  received : Nat
  deriving ToJson

@[conformance_family]
def enoughApprovals : Conformance.Family ApprovalCountInput Bool where
  inputs := ([2, 3, 4, 9].flatMap fun required =>
    (List.range 17).map fun received => { required, received })
  model := fun i => _root_.TermApproval.enoughApprovals i.required i.received

structure NextAccountTermInput where
  proposed : Nat
  approved : Option Nat
  maxTerm : Nat
  deriving ToJson

@[conformance_family]
def nextAccountTerm : Conformance.Family NextAccountTermInput (Option Nat) where
  inputs := [
    (1, none, 10),
    (1, some 1, 10),
    (1, some 4, 10),
    (5, some 2, 10),
    (10, none, 10),
    (5, some 10, 10),
    (11, some 2, 10)
  ].map fun (proposed, approved, maxTerm) => { proposed, approved, maxTerm }
  model := fun i => _root_.TermApproval.nextAccountTerm i.proposed i.approved i.maxTerm

end Conformance.TermApproval
