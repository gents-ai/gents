import Lean
import Proofs.Tools.ToolPolicy.PluginReceipt
import Proofs.Conformance.Family

namespace Conformance.PluginReceipt
open Lean
open ToolPolicy.PluginReceipt

attribute [conformance_vocabulary] Terminal.spelling

deriving instance ToJson for Verdict, Receipt, Terminal, Decision, ConfigBatchItem

inductive BatchDecisionKind where
  | admitted | rejectedNestedBatch | rejectedPluginRun
  deriving DecidableEq, Repr, ToJson

structure BatchAdmissionInput where
  items : List ConfigBatchItem
  deriving ToJson

structure BatchAdmissionOutput where
  decision : BatchDecisionKind
  failedIndex : Option Nat
  deriving ToJson

structure CommitInput where
  terminal : Terminal
  receipt : Receipt
  rowTerminal : Bool
  existing : Option Receipt
  deriving ToJson

structure CommitOutput where
  published : Receipt
  decision : Decision
  deriving ToJson

@[conformance_family]
def commits : Family CommitInput CommitOutput where
  inputs := [Terminal.completed, .failed, .timedOut, .cancelled].flatMap fun terminal =>
    [Verdict.success, .failed, .executionError].flatMap fun verdict =>
    let receipt : Receipt := ⟨"evidence", if verdict = .success then some "output" else none, verdict⟩
    let candidate := published terminal receipt
    [false, true].flatMap fun rowTerminal =>
    [none, some candidate, some { candidate with evidence := "different" }].map fun existing =>
      { terminal, receipt, rowTerminal, existing }
  model := fun i =>
    let candidate := published i.terminal i.receipt
    { published := candidate, decision := decide i.rowTerminal i.existing candidate }

@[conformance_family]
def batchAdmission : Family BatchAdmissionInput BatchAdmissionOutput where
  inputs :=
    let atoms := [ConfigBatchItem.ordinary, .help, .nestedBatch, .pluginRun]
    let singles := atoms.map fun a => [a]
    let pairs := atoms.flatMap fun a => atoms.map fun b => [a, b]
    let triples := [
      [.ordinary, .help, .ordinary],
      [.ordinary, .help, .pluginRun],
      [.ordinary, .help, .nestedBatch],
      [.help, .pluginRun, .nestedBatch],
      [.ordinary, .nestedBatch, .pluginRun]
    ]
    (singles ++ pairs ++ triples).map fun items => { items }
  model := fun i =>
    match admitBatch i.items with
    | .admitted => { decision := .admitted, failedIndex := none }
    | .rejectedNestedBatch idx => { decision := .rejectedNestedBatch, failedIndex := some idx }
    | .rejectedPluginRun idx => { decision := .rejectedPluginRun, failedIndex := some idx }

end Conformance.PluginReceipt
