import Proofs.Automation.Triggers.Types

/-! A command Task's fire runs a host command on the Node, with no Agent and
no request: the trigger engine decides from the Trigger's concurrency mode and
whether one of its runs is still going what that fire does. -/

namespace Triggers.CommandRun

inductive Admission where
  /-- Launch the command. -/
  | start
  /-- A run is going and the Trigger is `serial`: this fire is skipped. -/
  | skipBusy
  /-- A run is going and the Trigger is `latest_only`: interrupt it, then launch. -/
  | supersedeThenStart
  /-- `queued_serial` persists every fire for its Agent; a command has no queue. -/
  | refuseQueued
  deriving DecidableEq, Repr

/-- External premise: the processes a fire launches live only as long as the
runtime that launched them, so whether a run is going is the runtime's own
in-memory knowledge, not a document. -/
def admit (concurrency : ConcurrencyMode) (running : Bool) : Admission :=
  match concurrency, running with
  | .queuedSerial, _ => .refuseQueued
  | .serial, true => .skipBusy
  | .latestOnly, true => .supersedeThenStart
  | .parallel, _ => .start
  | .serial, false => .start
  | .latestOnly, false => .start

/-- A command Task's fire has no Agent and no session: an event source reads
documents as the Task's Agent, and a session key names the session a fire
delivers to. Publication refuses a Trigger every fire of which this refuses
(#2080). -/
def deliveryAllowed (kind : TriggerKind) (targetExisting : Bool) : Bool :=
  kind != .event && !targetExisting

/-- A published schedule of a command Task is never `queued_serial`: that mode
needs the session key a command Task refuses. -/
theorem published_schedule_never_queued (emit target : Bool)
    (options : deliveryOptionsAllowed .schedule emit .queuedSerial target = true)
    (command : deliveryAllowed .schedule target = true) : False := by
  cases emit <;> cases target <;> simp_all [deliveryOptionsAllowed, deliveryAllowed]

/-- A `serial` Trigger never runs two of its commands at once. -/
theorem serial_never_overlaps :
    admit .serial true = .skipBusy := rfl

/-- A `latest_only` fire never leaves an older run going beside its own. -/
theorem latest_only_interrupts_before_start (running : Bool)
    (h : admit .latestOnly running ≠ .start) : admit .latestOnly running = .supersedeThenStart := by
  cases running <;> simp_all [admit]

/-- An idle Trigger launches its command unless it asks for a queue. -/
theorem idle_starts (concurrency : ConcurrencyMode) (h : concurrency ≠ .queuedSerial) :
    admit concurrency false = .start := by
  cases concurrency <;> simp_all [admit]

/-- Only `parallel` launches beside a run that is still going. -/
theorem overlap_only_when_parallel (concurrency : ConcurrencyMode)
    (h : admit concurrency true = .start) : concurrency = .parallel := by
  cases concurrency <;> simp_all [admit]

/-- Lifecycle state of a manual `CommandTaskRun` document. -/
inductive ManualRunState where
  | pending
  | running
  | succeeded
  | failed
  | timedOut
  | interrupted
  deriving DecidableEq, Repr

/-- State of the `Task` named by a manual `CommandTaskRun` when the Node
attempts to claim it. -/
inductive ManualTaskState where
  | missing
  | disabled
  | notCommand
  | enabledCommand
  deriving DecidableEq, Repr

/-- What the Node runtime does when it observes a `CommandTaskRun` document. -/
inductive ManualClaimDecision where
  /-- Already claimed/terminal or not bound to this Node's own `Node` document. -/
  | ignore
  /-- Pending on this Node, but the named Task cannot run as a command Task. -/
  | fail
  /-- Pending on this Node with an enabled command Task: transition to `running`
  and launch the command. -/
  | claimAndRun
  deriving DecidableEq, Repr

/-- A Node claims and launches a `CommandTaskRun` only when it is `pending`,
bound to this Node's physical `Node` document (`matchesLocalNode`), and names an
enabled command Task. Non-pending runs are never re-claimed (preventing
double-execution on restart), and foreign-Node runs are ignored. -/
def manualClaimDecision (state : ManualRunState) (matchesLocalNode : Bool)
    (task : ManualTaskState) : ManualClaimDecision :=
  match state, matchesLocalNode, task with
  | .pending, true, .enabledCommand => .claimAndRun
  | .pending, true, _ => .fail
  | _, _, _ => .ignore

theorem only_pending_local_enabled_command_runs (state : ManualRunState)
    (matchesLocalNode : Bool) (task : ManualTaskState)
    (h : manualClaimDecision state matchesLocalNode task = .claimAndRun) :
    state = .pending ∧ matchesLocalNode = true ∧ task = .enabledCommand := by
  cases state <;> cases matchesLocalNode <;> cases task <;> simp_all [manualClaimDecision]

theorem non_pending_never_reclaimed (state : ManualRunState) (matchesLocalNode : Bool)
    (task : ManualTaskState) (h : state ≠ .pending) :
    manualClaimDecision state matchesLocalNode task = .ignore := by
  cases state <;> cases matchesLocalNode <;> cases task <;> simp_all [manualClaimDecision]

theorem foreign_node_run_is_ignored (state : ManualRunState) (task : ManualTaskState) :
    manualClaimDecision state false task = .ignore := by
  cases state <;> cases task <;> rfl

theorem unavailable_local_pending_fails_cleanly (task : ManualTaskState)
    (h : task ≠ .enabledCommand) :
    manualClaimDecision .pending true task = .fail := by
  cases task <;> simp_all [manualClaimDecision]

/-- What the Node runtime does at startup for an existing `CommandTaskRun` row:
any `running` row bound to this Node's physical `Node` document belonged to a
prior runtime incarnation — no active runtime instance owns it or can record its
result anymore — so it transitions to `interrupted`; `pending`, terminal, and
foreign-Node rows are untouched. -/
inductive BootRecoveryDecision where
  | ignore
  | markInterrupted
  deriving DecidableEq, Repr

def bootRecoveryDecision (state : ManualRunState) (matchesLocalNode : Bool) :
    BootRecoveryDecision :=
  match state, matchesLocalNode with
  | .running, true => .markInterrupted
  | _, _ => .ignore

theorem only_local_running_is_interrupted_on_boot (state : ManualRunState)
    (matchesLocalNode : Bool)
    (h : bootRecoveryDecision state matchesLocalNode = .markInterrupted) :
    state = .running ∧ matchesLocalNode = true := by
  cases state <;> cases matchesLocalNode <;> simp_all [bootRecoveryDecision]

theorem pending_and_terminal_survive_boot (state : ManualRunState) (matchesLocalNode : Bool)
    (h : state ≠ .running) :
    bootRecoveryDecision state matchesLocalNode = .ignore := by
  cases state <;> cases matchesLocalNode <;> simp_all [bootRecoveryDecision]

end Triggers.CommandRun
