import Proofs.Session.RequestExecutionLease.State

namespace RequestExecutionLease

/-!
`step?` models authorization-time policy: ordinary writes hold the local mutation
gate, renewal may use a native validated transaction, and the observed-transaction
owner exposes delay and native OCC separately — no shared-mutex claim with other
processes or remote merges. Raw output append is the only producer write that does
not rewrite the request's explicit deadline; exact replay is identity. `progress`
extends that deadline exactly like `renew` does, without `renewalDue`'s lower
bound, because the owner renews on finished work rather than on the timer. Canonical
source closure, header publication, pending tool rows, and exact recovery extent
are composition obligations outside this machine, which only authorizes the
generation-fenced request CAS.
-/

inductive ProducerDecision where
  | closeOrRetract
  | acceptAndPublish
  | dispatch
  deriving DecidableEq, Repr

inductive Action (Generation : Type) where
  | claim (boundary : Boundary) (generation : Generation)
      (duration explicitDeadline : Time)
  /-- The output owner must close the current attempt in the same transaction. -/
  | parkBackend (boundary : Boundary) (generation : Generation) (durablyClosed : Bool)
  /-- Reclaim a parked request with a fresh, fenced execution generation. -/
  | resumeBackend (boundary : Boundary) (generation : Generation)
      (duration explicitDeadline : Time) (wake : Bool)
  /-- A resumed generation which expires before begin has produced no output. -/
  | reparkExpiredResume (boundary : Boundary) (generation : Generation) (expectedDeadline : Time)
  /-- Cancellation, deadline expiry or policy supersession terminalizes the
  parked request once. A parked request holds no lease, so a newer latest-only
  fire cannot reach it through `policyRevoke`; this is its only terminal owner. -/
  | finalizeParked (boundary : Boundary) (generation : Generation) (outcome : Outcome)
  | begin (boundary : Boundary) (generation : Generation)
  | appendOutput (boundary : Boundary) (generation : Generation)
  | renew (boundary : Boundary) (generation : Generation) (expectedDeadline : Time)
  /-- Committed progress evidence extends the owner's deadline like `renew`
  does, without the `renewalDue` lower bound: the owner renews because it
  finished work, not because the timer came due. It still CASes the observed
  deadline and only ever moves it forward. -/
  | progress (boundary : Boundary) (generation : Generation) (expectedDeadline : Time)
  /-- Authorizes the request-side CAS for a producer transaction; canonical output/publication effects are deliberately outside this world. -/
  | authorizeProducerDecision (boundary : Boundary) (generation : Generation)
      (decision : ProducerDecision)
  | socketTraffic (generation : Generation)
  | noOp (generation : Generation)
  | advanceTime (now : Time)
  /-- Voluntary relinquishment, not expiry recovery. -/
  | drop (boundary : Boundary) (generation : Generation)
  | recoverExpired (boundary : Boundary) (expected fresh : Generation)
      (duration explicitDeadline : Time)
  /-- Reclaims explicitly dropped work. -/
  | recoverDropped (boundary : Boundary) (expected fresh : Generation)
      (duration explicitDeadline : Time)
  | finalize (boundary : Boundary) (generation : Generation) (outcome : Outcome)
  /-- External policy authority: not inactivity recovery, and recent output is intentionally not a veto. -/
  | policyRevoke (boundary : Boundary) (expected fresh : Generation) (outcome : Outcome)
  /-- Atomic expiry recovery that elects the fresh terminal winner. -/
  | recoverExpiredAndFail (boundary : Boundary) (expected fresh : Generation)
  | recoverExpiredTerminal (boundary : Boundary) (expected fresh : Generation)
      (outcome : Outcome)
  /-- Terminal recovery after an explicit drop. -/
  | recoverDroppedAndFail (boundary : Boundary) (expected fresh : Generation)
  deriving DecidableEq, Repr

/-- Every explicit renewal advances the prior deadline by at least one tick. -/
def renewalInterval (duration : Time) : Time := max 1 (duration / 2)

def renewalDue (duration deadline : Time) : Time :=
  deadline - renewalInterval duration

def renewDeadline {Generation : Type}
    (pre : World Generation) (duration : Time) : Time := pre.now + duration

def installFresh {Generation : Type}
    (pre : World Generation) (generation : Generation)
    (duration explicitDeadline : Time) : World Generation :=
  { pre with
    lease := .active generation duration explicitDeadline
    usedGenerations := generation :: pre.usedGenerations }

def recoveryTerminal {Generation : Type}
    (pre : World Generation) (generation : Generation)
    (outcome : Outcome := .failed) : World Generation :=
  terminalize
    { pre with usedGenerations := generation :: pre.usedGenerations }
    generation outcome

def step? {Generation : Type} [DecidableEq Generation]
    (pre : World Generation) : Action Generation → Option (World Generation)
  | .claim boundary generation duration explicitDeadline =>
      match pre.lease with
      | .vacant =>
          if boundary = .mutationWriteGate ∧ pre.request = .pending ∧ duration > 0 ∧
              fresh pre generation ∧ pre.now < explicitDeadline then
            some
              { pre with
                request := .claimed
                lease := .active generation duration explicitDeadline
                usedGenerations := generation :: pre.usedGenerations }
          else none
      | _ => none
  | .parkBackend boundary generation durablyClosed =>
      if admitted pre boundary generation ∧ pre.request = .processing ∧ durablyClosed = true then
        some { pre with request := .waitingForBackend, lease := .vacant }
      else none
  | .resumeBackend boundary generation duration explicitDeadline wake =>
      match pre.lease with
      | .vacant =>
          if boundary = .mutationWriteGate ∧ pre.request = .waitingForBackend ∧ wake = true ∧
              duration > 0 ∧ fresh pre generation ∧ pre.now < explicitDeadline then
            some { pre with
              request := .resumingBackend
              lease := .active generation duration explicitDeadline
              usedGenerations := generation :: pre.usedGenerations }
          else none
      | _ => none
  | .reparkExpiredResume boundary generation expectedDeadline =>
      match pre.lease with
      | .active owner _ deadline =>
          if boundary = .mutationWriteGate ∧ pre.request = .resumingBackend ∧
              owner = generation ∧ deadline = expectedDeadline ∧ deadline ≤ pre.now then
            some { pre with request := .waitingForBackend, lease := .vacant }
          else none
      | _ => none
  | .finalizeParked boundary generation outcome =>
      match pre.lease with
      | .vacant =>
          if boundary = .mutationWriteGate ∧ pre.request = .waitingForBackend ∧
              (outcome = .failed ∨ outcome = .interrupted ∨ outcome = .superseded) ∧ fresh pre generation ∧
              pre.continuationCount = 0 ∧ pre.tokenChargeCount = 0 then
            some (recoveryTerminal pre generation outcome)
          else none
      | _ => none
  | .begin boundary generation =>
      if admitted pre boundary generation ∧ (pre.request = .claimed ∨ pre.request = .resumingBackend) then
        some { pre with request := .processing }
      else none
  | .appendOutput boundary generation =>
      if admitted pre boundary generation ∧ pre.request = .processing then some pre else none
  | .renew boundary generation expectedDeadline =>
      match pre.lease with
      | .active owner duration explicitDeadline =>
          if (boundary = .mutationWriteGate ∨ boundary = .validatedTransaction) ∧
              admitted pre .mutationWriteGate generation ∧ explicitDeadline = expectedDeadline ∧
              renewalDue duration explicitDeadline ≤ pre.now ∧
              explicitDeadline < renewDeadline pre duration ∧
              renewableLifecycle pre.request then
            some { pre with lease :=
              (.active owner duration (renewDeadline pre duration)) }
          else none
      | _ => none
  | .progress boundary generation expectedDeadline =>
      match pre.lease with
      | .active owner duration explicitDeadline =>
          if (boundary = .mutationWriteGate ∨ boundary = .validatedTransaction) ∧
              admitted pre .mutationWriteGate generation ∧ explicitDeadline = expectedDeadline ∧
              explicitDeadline < renewDeadline pre duration ∧
              renewableLifecycle pre.request then
            some { pre with lease :=
              (.active owner duration (renewDeadline pre duration)) }
          else none
      | _ => none
  | .authorizeProducerDecision boundary generation _ =>
      match pre.lease with
      | .active _ _ _ =>
          if admitted pre boundary generation ∧ pre.request = .processing then
            some pre
          else none
      | _ => none
  | .socketTraffic generation =>
      match pre.lease with
      | .active owner _ _ => if owner = generation then some pre else none
      | _ => none
  | .noOp generation =>
      match pre.lease with
      | .active owner _ _ => if owner = generation then some pre else none
      | _ => none
  | .advanceTime now =>
      if pre.now ≤ now then some { pre with now := now } else none
  | .drop boundary generation =>
      match pre.lease with
      | .active owner duration explicitDeadline =>
          if boundary = .mutationWriteGate ∧ owner = generation then
            if explicitDeadline ≤ pre.now then some pre
            else some { pre with lease := .recoverable owner duration explicitDeadline }
          else none
      | _ => none
  | .recoverExpired boundary expected generation duration explicitDeadline =>
      match pre.lease with
      | .active owner _ _ =>
          if boundary = .mutationWriteGate ∧ owner = expected ∧
              effectiveExpiry pre ≤ pre.now ∧ duration > 0 ∧
              fresh pre generation ∧ pre.now < explicitDeadline then
            some (installFresh pre generation duration explicitDeadline)
          else none
      | _ => none
  | .recoverDropped boundary expected generation duration explicitDeadline =>
      match pre.lease with
      | .recoverable owner _ _ =>
          if boundary = .mutationWriteGate ∧ owner = expected ∧ duration > 0 ∧
              fresh pre generation ∧ pre.now < explicitDeadline then
            some (installFresh pre generation duration explicitDeadline)
          else none
      | _ => none
  | .finalize boundary generation outcome =>
      match pre.lease with
      | .active owner _ _ =>
          if admitted pre boundary generation ∧ canFinalize pre outcome ∧
              pre.continuationCount = 0 ∧ pre.tokenChargeCount = 0 then
            some (terminalize pre owner outcome)
          else none
      | _ => none
  | .policyRevoke boundary expected generation outcome =>
      match pre.lease with
      | .active owner _ _ =>
          if boundary = .mutationWriteGate ∧ owner = expected ∧ fresh pre generation ∧
              (outcome = .dead ∨ outcome = .superseded) ∧ canFinalize pre outcome ∧
              pre.continuationCount = 0 ∧ pre.tokenChargeCount = 0 then
            some (terminalize
              { pre with usedGenerations := generation :: pre.usedGenerations }
              generation outcome)
          else none
      | _ => none
  | .recoverExpiredAndFail boundary expected generation =>
      match pre.lease with
      | .active owner _ _ =>
          if boundary = .mutationWriteGate ∧ owner = expected ∧
              effectiveExpiry pre ≤ pre.now ∧ fresh pre generation ∧
              canFinalize pre .failed ∧ pre.continuationCount = 0 ∧
              pre.tokenChargeCount = 0 then
            some (recoveryTerminal pre generation)
          else none
      | _ => none
  | .recoverExpiredTerminal boundary expected generation outcome =>
      match pre.lease with
      | .active owner _ _ =>
          if boundary = .mutationWriteGate ∧ owner = expected ∧
              effectiveExpiry pre ≤ pre.now ∧ fresh pre generation ∧
              (outcome = .failed ∨ outcome = .interrupted) ∧
              canFinalize pre outcome ∧ pre.continuationCount = 0 ∧
              pre.tokenChargeCount = 0 then
            some (recoveryTerminal pre generation outcome)
          else none
      | _ => none
  | .recoverDroppedAndFail boundary expected generation =>
      match pre.lease with
      | .recoverable owner _ _ =>
          if boundary = .mutationWriteGate ∧ owner = expected ∧ fresh pre generation ∧
              canFinalize pre .failed ∧ pre.continuationCount = 0 ∧
              pre.tokenChargeCount = 0 then
            some (recoveryTerminal pre generation)
          else none
      | _ => none

def replay? {Generation : Type} [DecidableEq Generation] :
    World Generation → List (Action Generation) → Option (World Generation)
  | world, [] => some world
  | world, action :: rest =>
      match step? world action with
      | none => none
      | some next => replay? next rest

end RequestExecutionLease
