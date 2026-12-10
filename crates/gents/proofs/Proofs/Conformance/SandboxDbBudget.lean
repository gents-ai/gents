import Proofs.Pack.SandboxDbBudget
import Proofs.Conformance.Family

deriving instance Lean.ToJson for Pack.SandboxDbBudget.OperationKind
deriving instance Lean.ToJson for Pack.SandboxDbBudget.AdmissionDecision
deriving instance Lean.ToJson for Pack.SandboxDbBudget.ResponseDecision
deriving instance Lean.ToJson for Pack.SandboxDbBudget.Limits

attribute [conformance_function]
  Pack.SandboxDbBudget.admitOperationGate

namespace Conformance.SandboxDbBudget

open Lean Pack.SandboxDbBudget

structure DeadlineInput where
  name : String
  defaultMs : Nat
  maxMs : Nat
  requestedMs : Option Nat
  deriving ToJson

structure DeadlineOutput where
  effectiveMs : Option Nat
  deriving ToJson

def deadlineCases : List DeadlineInput :=
  [ ⟨"default-used-when-omitted", 10000, 30000, none⟩
  , ⟨"default-clamped-to-max", 60000, 30000, none⟩
  , ⟨"requested-within-max", 10000, 30000, some 5000⟩
  , ⟨"requested-at-exact-max", 10000, 30000, some 30000⟩
  , ⟨"requested-clamped-to-max", 10000, 30000, some 90000⟩
  , ⟨"requested-zero-refused", 10000, 30000, some 0⟩
  , ⟨"zero-max-refused", 10000, 0, some 5000⟩
  , ⟨"zero-default-omitted-refused", 0, 30000, none⟩ ]

@[conformance_family]
def deadline : Family DeadlineInput DeadlineOutput where
  inputs := deadlineCases
  model := fun i => { effectiveMs := resolveDeadline i.defaultMs i.maxMs i.requestedMs }

structure AdmissionInput where
  name : String
  limits : Limits
  operation : OperationKind
  packBound : Bool
  activeSubscriptions : Nat
  recentMutationsMs : List Nat
  nowMs : Nat
  deriving ToJson

structure AdmissionOutput where
  decision : AdmissionDecision
  mutationsInWindow : Nat
  deriving ToJson

def sampleLimits : Limits :=
  { defaultDeadlineMs := 10000
    maxDeadlineMs := 30000
    maxResultBytes := 1048576
    maxSubscriptionsPerPage := 4
    maxMutationsPerWindow := 3
    mutationWindowMs := 1000 }

def u64Max : Nat := 18446744073709551615

def admissionCases : List AdmissionInput :=
  [ ⟨"unbound-query-refused", sampleLimits, .query, false, 0, [], 5000⟩
  , ⟨"unbound-mutation-refused", sampleLimits, .mutation, false, 0, [], 5000⟩
  , ⟨"unbound-subscription-refused", sampleLimits, .subscription, false, 0, [], 5000⟩
  , ⟨"query-admitted-even-when-subs-and-mutations-full", sampleLimits, .query, true,
      4, [4100, 4500, 4900], 5000⟩
  , ⟨"subscription-admitted-below-cap", sampleLimits, .subscription, true, 3, [], 5000⟩
  , ⟨"subscription-refused-at-cap", sampleLimits, .subscription, true, 4, [], 5000⟩
  , ⟨"subscription-refused-above-cap", sampleLimits, .subscription, true, 5, [], 5000⟩
  , ⟨"mutation-admitted-with-empty-window", sampleLimits, .mutation, true, 0, [], 5000⟩
  , ⟨"mutation-admitted-below-rate-limit", sampleLimits, .mutation, true, 0, [4100, 4500], 5000⟩
  , ⟨"mutation-refused-at-rate-limit", sampleLimits, .mutation, true, 0, [4001, 4500, 4999], 5000⟩
  , ⟨"mutation-admitted-after-exact-window-expiry", sampleLimits, .mutation, true,
      0, [4000, 4500, 4999], 5000⟩
  , ⟨"mutation-refused-one-ms-before-expiry", sampleLimits, .mutation, true,
      0, [4001, 4500, 4999], 5000⟩
  , ⟨"mutation-zero-rate-limit-refuses", { sampleLimits with maxMutationsPerWindow := 0 },
      .mutation, true, 0, [], 5000⟩
  , ⟨"mutation-zero-window-fails-closed", { sampleLimits with mutationWindowMs := 0 },
      .mutation, true, 0, [4999, 5000, 5000], 5000⟩
  , ⟨"mutation-u64-max-stays-in-window",
      { sampleLimits with maxMutationsPerWindow := 1, mutationWindowMs := 1 },
      .mutation, true, 0, [u64Max], u64Max⟩ ]

@[conformance_family]
def admission : Family AdmissionInput AdmissionOutput where
  inputs := admissionCases
  model := fun i =>
    { decision := admitOperation i.limits i.operation i.packBound i.activeSubscriptions
        i.recentMutationsMs i.nowMs
      mutationsInWindow := countMutationsInWindow i.recentMutationsMs i.limits.mutationWindowMs
        i.nowMs }

structure ResponseInput where
  name : String
  effectiveDeadlineMs : Nat
  maxResultBytes : Nat
  elapsedMs : Nat
  resultBytes : Nat
  deriving ToJson

structure ResponseOutput where
  decision : ResponseDecision
  deriving ToJson

def responseCases : List ResponseInput :=
  [ ⟨"within-deadline-and-size", 10000, 1024, 250, 512⟩
  , ⟨"exact-deadline-and-exact-size", 10000, 1024, 10000, 1024⟩
  , ⟨"elapsed-one-ms-over-deadline", 10000, 1024, 10001, 512⟩
  , ⟨"result-one-byte-over-cap", 10000, 1024, 250, 1025⟩
  , ⟨"both-exceeded-prefers-deadline", 10000, 1024, 10001, 2048⟩
  , ⟨"zero-deadline-refuses", 0, 1024, 0, 0⟩
  , ⟨"zero-size-cap-allows-empty", 10000, 0, 10, 0⟩
  , ⟨"zero-size-cap-refuses-nonempty", 10000, 0, 10, 1⟩ ]

@[conformance_family]
def response : Family ResponseInput ResponseOutput where
  inputs := responseCases
  model := fun i =>
    { decision := admitResponse i.effectiveDeadlineMs i.maxResultBytes i.elapsedMs i.resultBytes }

structure SubscriptionFrameInput where
  name : String
  maxResultBytes : Nat
  frameBytes : Nat
  deriving ToJson

def subscriptionFrameCases : List SubscriptionFrameInput :=
  [ ⟨"within-cap", 1024, 512⟩
  , ⟨"exact-cap", 1024, 1024⟩
  , ⟨"one-byte-over-cap", 1024, 1025⟩
  , ⟨"zero-cap-empty-frame", 0, 0⟩
  , ⟨"zero-cap-nonempty-frame", 0, 1⟩ ]

@[conformance_family]
def subscriptionFrame : Family SubscriptionFrameInput ResponseOutput where
  inputs := subscriptionFrameCases
  model := fun i =>
    { decision := admitSubscriptionFrame i.maxResultBytes i.frameBytes }

inductive TrackerStepKind where
  | admitQuery
  | admitMutation
  | admitSubscription
  | releaseSubscription
  | sweepExpired
  deriving ToJson

structure TrackerStepInput where
  kind : TrackerStepKind
  pageId : String
  packBound : Bool
  nowMs : Nat
  deriving ToJson

def TrackerStepInput.toAction (s : TrackerStepInput) : TrackerAction :=
  match s.kind with
  | .admitQuery => .admitQuery s.pageId s.packBound s.nowMs
  | .admitMutation => .admitMutation s.pageId s.packBound s.nowMs
  | .admitSubscription => .admitSubscription s.pageId s.packBound s.nowMs
  | .releaseSubscription => .releaseSubscription s.pageId
  | .sweepExpired => .sweepExpired s.nowMs

structure TrackerStepObservation where
  decision : AdmissionDecision
  pageActiveSubscriptions : Nat
  trackedPages : Nat
  deriving ToJson

structure TrackerTraceInput where
  name : String
  limits : Limits
  steps : List TrackerStepInput
  deriving ToJson

structure TrackerTraceOutput where
  observations : List TrackerStepObservation
  deriving ToJson

def runTrackerTrace (limits : Limits) (steps : List TrackerStepInput) :
    List TrackerStepObservation :=
  let rec go (state : TrackerState) : List TrackerStepInput → List TrackerStepObservation
    | [] => []
    | step :: rest =>
      let (nextState, decision) := stepTracker limits state step.toAction
      let obs : TrackerStepObservation :=
        { decision
          pageActiveSubscriptions := (lookupPage nextState step.pageId).activeSubscriptions
          trackedPages := nextState.length }
      obs :: go nextState rest
  go [] steps

def tightLimits : Limits :=
  { defaultDeadlineMs := 5000
    maxDeadlineMs := 10000
    maxResultBytes := 512
    maxSubscriptionsPerPage := 2
    maxMutationsPerWindow := 2
    mutationWindowMs := 1000 }

def trackerTraceCases : List TrackerTraceInput :=
  [ { name := "subscription-cap-release-and-page-reclamation"
      limits := tightLimits
      steps :=
        [ ⟨.admitSubscription, "page/notes", false, 1000⟩
        , ⟨.admitSubscription, "page/notes", true, 1000⟩
        , ⟨.admitSubscription, "page/notes", true, 1000⟩
        , ⟨.admitSubscription, "page/notes", true, 1000⟩
        , ⟨.admitSubscription, "page/calendar", true, 1000⟩
        , ⟨.releaseSubscription, "page/notes", true, 1000⟩
        , ⟨.admitSubscription, "page/notes", true, 1000⟩
        , ⟨.releaseSubscription, "page/notes", true, 1000⟩
        , ⟨.releaseSubscription, "page/notes", true, 1000⟩
        , ⟨.releaseSubscription, "page/calendar", true, 1000⟩ ] }
  , { name := "mutation-window-expiry-queries-and-ephemeral-page-sweep"
      limits := tightLimits
      steps :=
        [ ⟨.admitMutation, "page/notes", false, 1000⟩
        , ⟨.admitMutation, "page/notes", true, 1000⟩
        , ⟨.admitMutation, "page/notes", true, 1200⟩
        , ⟨.admitMutation, "page/notes", true, 1999⟩
        , ⟨.admitQuery, "page/notes", true, 1999⟩
        , ⟨.admitMutation, "page/notes", true, 2000⟩
        , ⟨.admitMutation, "page/ephemeral", true, 2000⟩
        , ⟨.admitQuery, "page/other", true, 3500⟩ ] }
  , { name := "permit-outlives-expired-mutation-until-drop"
      limits := tightLimits
      steps :=
        [ ⟨.admitSubscription, "page/notes", true, 1000⟩
        , ⟨.admitMutation, "page/notes", true, 1000⟩
        , ⟨.sweepExpired, "page/notes", true, 2500⟩
        , ⟨.releaseSubscription, "page/notes", true, 2500⟩ ] } ]

@[conformance_family]
def trackerTrace : Family TrackerTraceInput TrackerTraceOutput where
  inputs := trackerTraceCases
  model := fun i => { observations := runTrackerTrace i.limits i.steps }

end Conformance.SandboxDbBudget
