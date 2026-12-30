import Proofs.ToolCalls.ToolDispatch
import Proofs.Shared.ToolExecution.Parallel
import Proofs.Conformance.Functions.ToolCalls
import Proofs.Conformance.Family

namespace ToolDispatch

deriving instance Lean.ToJson for Settlement, DeadlineDispatch, DispatchStartDecision

attribute [conformance_function] settleReady dispatchUnderDeadline dispatchStartDecision

end ToolDispatch

namespace Conformance.ParallelDispatch

open Lean ToolExecution.Parallel

deriving instance ToJson for Admission, SettledCall, HookBatch

structure HookBatchInput where
  actions : List Admission
  hookCancelled : Bool
  deriving ToJson

@[conformance_family]
def hookDispatch : Family HookBatchInput HookBatch where
  inputs :=
    [[.run, .run], [.run, .skip, .run], [.skip], [.run, .terminate, .run], [.skip, .run, .terminate]].flatMap
      fun actions => [false, true].map fun hookCancelled => { actions, hookCancelled }
  model := fun i => ToolExecution.Parallel.hookBatch i.actions i.hookCancelled

deriving instance ToJson for Footprint, Call, Stop

structure ReadBatch where
  limit : Nat
  calls : List Call
  deriving ToJson

@[conformance_family]
def readPrefix : Family ReadBatch Nat where
  inputs :=
    [ ⟨4, [⟨0, .read⟩, ⟨1, .read⟩]⟩
    , ⟨4, [⟨0, .read⟩, ⟨1, .barrier⟩, ⟨2, .read⟩]⟩
    , ⟨4, [⟨0, .barrier⟩, ⟨1, .read⟩]⟩
    , ⟨4, [⟨0, .read⟩, ⟨0, .read⟩]⟩
    , ⟨1, [⟨0, .read⟩, ⟨1, .read⟩]⟩
    , ⟨0, [⟨0, .read⟩]⟩ ]
  model := fun batch => (takeReads batch.limit [] batch.calls).length

structure AdmissionBatch where
  actions : List Admission
  resultTerminates : Bool
  deriving ToJson

structure AdmittedBatch where
  admitted : List Nat
  terminated : Bool
  deriving ToJson

/-- The calls owed a settlement are decided at admission: a result that later
terminates the batch does not change them. The batch terminates when an
admission or a result terminates it. -/
@[conformance_family]
def admittedCalls : Family AdmissionBatch AdmittedBatch where
  inputs :=
    [ ⟨[], false⟩
    , ⟨[.run, .skip, .run], false⟩
    , ⟨[.run, .terminate, .run], false⟩
    , ⟨[.run, .run], true⟩ ]
  model := fun batch =>
    { admitted := accepted batch.actions
      terminated := batch.resultTerminates || batch.actions.contains .terminate }

structure CallResult where
  call : Nat
  result : Nat
  deriving ToJson

structure OrderedResult where
  call : Nat
  result : Option Nat
  deriving ToJson

structure Settlements where
  accepted : List Nat
  settled : List CallResult
  stop : Stop
  deriving ToJson

def Settlements.batch (settlements : Settlements) : Batch :=
  ⟨settlements.accepted, settlements.settled.map fun row => (row.call, row.result),
    settlements.stop⟩

def Settlements.ordered (settlements : Settlements) : Option (List OrderedResult) :=
  (finish settlements.batch).map (·.map fun row => ⟨row.1, row.2⟩)

structure BatchFinish where
  complete : Bool
  ordered : Option (List OrderedResult)
  deriving ToJson

@[conformance_family]
def batchFinish : Family Settlements BatchFinish where
  inputs :=
    [ ⟨[0, 1], [⟨1, 20⟩, ⟨0, 10⟩], .none⟩
    , ⟨[0, 1], [⟨0, 10⟩], .cancelled⟩
    , ⟨[0, 1], [⟨0, 10⟩, ⟨1, 20⟩], .terminated⟩
    , ⟨[0, 1], [⟨0, 10⟩, ⟨0, 11⟩], .terminated⟩
    , ⟨[0, 0], [⟨0, 10⟩], .none⟩
    , ⟨[], [], .cancelled⟩
    , ⟨[0, 1], [⟨1, 10⟩], .terminated⟩
    , ⟨[0, 1], [⟨1, 10⟩, ⟨0, 0⟩], .terminated⟩ ]
  model := fun settlements => ⟨complete settlements.batch, settlements.ordered⟩

structure StoppedBatch where
  targets : List Nat
  ordered : Option (List OrderedResult)
  deriving ToJson

/-- The two states of `later_termination_cancels_earlier`: the later call's
result has stopped the batch while the earlier call runs, and that call's
cancellation has then settled. -/
@[conformance_family]
def stoppedBatch : Family Settlements StoppedBatch where
  inputs :=
    [ ⟨[0, 1], [⟨1, 10⟩], .terminated⟩
    , ⟨[0, 1], [⟨1, 10⟩, ⟨0, 0⟩], .terminated⟩ ]
  model := fun settlements => ⟨cancellationTargets settlements.batch, settlements.ordered⟩

end Conformance.ParallelDispatch

namespace ToolExecution.Parallel

attribute [conformance_function] joinsGroup

structure ScriptBatch where
  calls : List Call
  deriving Lean.ToJson

/-- Every batch of up to six calls by footprint with distinct keys, and the
same batch with its second call repeating its first where their footprints
agree; six calls exceed the bound. -/
@[conformance_family]
def scriptEffectWidth : Conformance.Family ScriptBatch Nat where
  inputs := (List.range 7).flatMap fun len => (List.range (2 ^ len)).flatMap fun mask =>
    let calls := (List.range len).map fun i =>
      (⟨i, if mask.testBit i then .barrier else .read⟩ : Call)
    ⟨calls⟩ :: match calls with
      | a :: b :: rest =>
        if a.footprint = b.footprint then [⟨a :: { b with key := a.key } :: rest⟩] else []
      | _ => []
  model := fun batch => effectWidth maxParallelReads batch.calls

end ToolExecution.Parallel
