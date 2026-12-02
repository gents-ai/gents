import Proofs.Clients.ClientShell.SentTurnRecall
import Proofs.Conformance.Family

namespace SentTurnRecall.Contracts

open SentTurnRecall Lean

/-- A workflow as the desktop names it: its kind, and the session and request
it waits for. -/
structure Workflow where
  kind : String
  session : Option SessionId
  request : Option RequestId
  deriving ToJson

def workflowOf : SubmissionWorkflow → Workflow
  | .idle => { kind := "ready", session := none, request := none }
  | .submitting _ sid => { kind := "submittingRequest", session := sid, request := none }
  | .awaiting sid req => { kind := "awaitingObservation", session := some sid, request := some req }
  | .blocked _ => { kind := "blocked", session := none, request := none }

structure Entry where
  session : SessionId
  request : RequestId
  deriving ToJson

def entriesOf (recall : Recall) : List Entry :=
  recall.map fun (session, request) => { session, request }

structure SelectInput where
  recall : List Entry
  selected : SessionId
  workflow : Workflow
  deriving ToJson

private def recalls : List Recall :=
  [[], [(1, 100)], [(2, 200)], [(2, 200), (1, 100)]]

private def workflows : List SubmissionWorkflow :=
  [.idle, .submitting 20 (some 1), .submitting 20 none, .awaiting 1 100, .awaiting 1 101,
   .awaiting 2 200, .blocked .mutationRejected]

/-- Every recall, selected session and workflow the desktop can hold when the
selection moves. -/
@[conformance_family]
def select : Conformance.Family SelectInput Workflow where
  inputs := recalls.flatMap fun recall => [1, 2].flatMap fun selected =>
    workflows.map fun w =>
      { recall := entriesOf recall, selected, workflow := workflowOf w }
  model := fun i =>
    let recall := i.recall.map fun e => (e.session, e.request)
    let w := match i.workflow.kind, i.workflow.session, i.workflow.request with
      | "submittingRequest", sid, _ => SubmissionWorkflow.submitting 20 sid
      | "awaitingObservation", some sid, some req => .awaiting sid req
      | "blocked", _, _ => .blocked .mutationRejected
      | _, _, _ => .idle
    workflowOf (SentTurnRecall.select recall i.selected w)

/-- A snapshot of session 1 as the desktop reads it. -/
structure Observation where
  latest : Option RequestId
  queued : List RequestId
  pendingQueue : List RequestId
  folded : List RequestId
  deriving ToJson

structure RetireInput where
  recall : List Entry
  observation : Observation
  deriving ToJson

private def observations : List Observation :=
  [ { latest := none, queued := [], pendingQueue := [], folded := [] }
  , { latest := some 99, queued := [], pendingQueue := [], folded := [] }
  , { latest := some 100, queued := [], pendingQueue := [], folded := [] }
  , { latest := some 99, queued := [100], pendingQueue := [], folded := [] }
  , { latest := some 99, queued := [], pendingQueue := [100], folded := [] }
  , { latest := some 99, queued := [], pendingQueue := [], folded := [100] }
  , { latest := some 200, queued := [], pendingQueue := [], folded := [] } ]

/-- Every recall against snapshots of session 1 that show, or don't show, its
remembered turn; session 2's turn is never retired by them. -/
@[conformance_family]
def retire : Conformance.Family RetireInput (List Entry) where
  inputs := recalls.flatMap fun recall => observations.map fun observation =>
    { recall := entriesOf recall, observation }
  model := fun i =>
    let o := i.observation
    let store : LocalStore :=
      { sessions :=
          [{ sessionId := 1, nodeDid := 20, agentDid := none,
             latestObservedRequest := o.latest, latestTurn := none,
             queuedRequests := o.queued, pendingQueueRequests := o.pendingQueue,
             foldedRequests := o.folded }] }
    entriesOf (SentTurnRecall.retire (i.recall.map fun e => (e.session, e.request)) store)

end SentTurnRecall.Contracts
