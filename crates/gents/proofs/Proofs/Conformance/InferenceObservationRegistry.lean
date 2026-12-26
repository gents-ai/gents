import Proofs.Inference.ObservationRegistry
import Proofs.Conformance.Family

namespace Conformance.InferenceObservationRegistry

open ObservationRegistry

deriving instance Lean.ToJson for Activity
deriving instance Lean.ToJson for Report

inductive StepKind where
  | openRequest
  | closeRequest
  | beginCompaction
  | endCompaction
  | openTool
  | closeTool
  | attempt
  | send
  | accept
  | settle
  | retry
  deriving Lean.ToJson

structure Step where
  kind : StepKind
  request : Nat
  tool : String := ""
  turn : Nat := 0
  attempt : Nat := 0
  refused : Option String := none
  deriving Lean.ToJson

structure Run where
  steps : List Step
  deriving Lean.ToJson

structure Outcome where
  reports : List (Option Report)
  deriving Lean.ToJson

def Step.toAction (step : Step) : Action :=
  match step.kind with
  | .openRequest => .openRequest step.request
  | .closeRequest => .closeRequest step.request
  | .beginCompaction => .beginCompaction step.request
  | .endCompaction => .endCompaction step.request
  | .openTool => .openTool step.request step.tool
  | .closeTool => .closeTool step.request step.tool
  | .attempt => .attempt step.request step.turn step.attempt
  | .send => .send step.request step.turn step.attempt
  | .accept => .accept step.request step.turn step.attempt
  | .settle => .settle step.request step.turn step.attempt
  | .retry => .retry step.request step.turn step.attempt step.refused

def beginRequest (request : Nat) : Step := { kind := .openRequest, request }
def endRequest (request : Nat) : Step := { kind := .closeRequest, request }
def beginTool (request : Nat) (tool : String) : Step := { kind := .openTool, request, tool }
def endTool (request : Nat) (tool : String) : Step := { kind := .closeTool, request, tool }
def attempt (turn attempt : Nat) : Step := { kind := .attempt, request := 0, turn, attempt }
def send (turn attempt : Nat) : Step := { kind := .send, request := 0, turn, attempt }
def accept (turn attempt : Nat) : Step := { kind := .accept, request := 0, turn, attempt }
def settle (turn attempt : Nat) : Step := { kind := .settle, request := 0, turn, attempt }
def retry (turn attempt : Nat) (refused : Option String := none) : Step :=
  { kind := .retry, request := 0, turn, attempt, refused }

def compact (request : Nat) : Step := { kind := .beginCompaction, request }
def release (request : Nat) : Step := { kind := .endCompaction, request }

def runs : List Run := [
  ⟨[beginRequest 0, compact 0, release 0, attempt 0 0, send 0 0, compact 0,
    compact 0, release 0, release 0, endRequest 0]⟩,
  ⟨[beginRequest 0, compact 0, endRequest 0, beginRequest 1, compact 1, release 0,
    release 1, endRequest 1]⟩,
  ⟨[beginRequest 0, retry 0 0 (some "m"), compact 0, release 0, endRequest 0]⟩,
  ⟨[beginRequest 0, beginTool 0 "first", beginTool 0 "second", endTool 0 "first",
    endTool 0 "second", endRequest 0]⟩,
  ⟨[beginRequest 0, beginTool 0 "call", endRequest 0, beginRequest 1, beginTool 1 "call",
    endTool 0 "call", endTool 1 "call", endRequest 1]⟩,
  ⟨[beginRequest 0, beginRequest 1, beginTool 1 "a", endRequest 1, beginTool 0 "a",
    endRequest 0]⟩,
  ⟨[beginRequest 0, endTool 0 "missing", endRequest 0]⟩,
  ⟨[beginRequest 0, beginTool 0 "a", endTool 0 "a", beginTool 0 "b", endRequest 0,
    endTool 0 "b"]⟩,
  ⟨[beginRequest 0, attempt 0 0, send 0 0, accept 0 0, settle 0 0, retry 0 0, attempt 0 1,
    send 0 1, settle 0 1]⟩,
  ⟨[beginRequest 0, attempt 0 0, send 0 0, retry 0 0 (some "m"), attempt 0 1, send 0 1,
    settle 0 1, retry 0 1 (some "m"), attempt 0 2, send 0 2, accept 0 2, settle 0 2]⟩,
  ⟨[beginRequest 0, retry 0 0 (some "m"), attempt 0 1, accept 0 1, attempt 0 2, send 0 2]⟩,
  ⟨[beginRequest 0, retry 0 0 (some "m"), attempt 0 1, retry 0 1, attempt 0 2]⟩,
  ⟨[beginRequest 0, retry 0 0 (some "m"), retry 0 1 (some "n"), attempt 0 2]⟩,
  ⟨[beginRequest 0, retry 0 0 (some "m"), attempt 1 0, send 1 0]⟩,
  ⟨[beginRequest 0, attempt 1 0, retry 0 3 (some "m"), attempt 0 4, send 0 4, retry 1 0 (some "m"),
    accept 1 0, retry 0 5]⟩,
  ⟨[beginRequest 0, retry 0 0 (some "m"), beginTool 0 "a", endTool 0 "a", endRequest 0,
    beginRequest 1]⟩
]

@[conformance_family]
def activity : Conformance.Family Run Outcome where
  inputs := runs
  model := fun run => ⟨replay none (run.steps.map Step.toAction)⟩

end Conformance.InferenceObservationRegistry
