/-! Deterministic lifecycle decisions for pack-owned native services
(`PluginService`). Mirrors the application's own managed-runtime service
lifecycle (`ServiceLifecycle`): owned processes are started on demand only while
the runtime is active, proactively retired when their owner pack is uninstalled,
revoked, upgraded or reconfigured, explicitly recycled through authenticated
runtime control (for example when Desktop reopens and reconnects to a running
runtime), and gracefully torn down on runtime shutdown without letting an
in-flight startup publish an orphaned or invalidated process.

External premises:
- macOS caches per-process Screen Recording TCC grants at process launch;
  recycling a long-lived child service so the runtime spawns a fresh PID picks
  up newly approved permissions without restarting the runtime daemon.
- Process-group termination (`SIGTERM`, grace wait, `SIGKILL`, reap) is owned
  by `gents_session::exec::ManagedProcess`.
- Ephemeral `plugin-services/run-*` directories are staged under `.staging-*`,
  locked with an exclusive advisory file lock held by the runtime for the
  lifetime of the owning `Service`, and atomically renamed into `run-*`, so a
  startup sweep never removes directories owned by an active startup or a live
  runtime instance. -/

namespace ToolPolicy.PluginServiceLifecycle

/-- Runtime lifecycle phase observed by the pack-service supervisor. -/
inductive RuntimePhase where
  | active
  | shuttingDown
  deriving DecidableEq, Repr

/-- Cached process state for the requested service key. -/
inductive CachedEntry where
  | absent
  | live
  | exited
  deriving DecidableEq, Repr

/-- Decision made by `Services::prepare` before starting or reusing a process. -/
inductive PrepareAction where
  | rejectShuttingDown
  | reuse
  | reportExited
  | start
  | rejectCapacity
  deriving DecidableEq, Repr

/-- Pure lifecycle admission for a tool call needing a pack-owned service.
A shutting-down runtime never hands out or spawns a service. A live entry
matching the current pack digest and spec is reused even when the cache is full.
An unexpectedly exited matching entry is retired and reported once rather than
silently restarted, because prior side effects may have executed. Any absent or
superseded entry starts a fresh process when capacity allows. -/
def prepareDecision
    (phase : RuntimePhase)
    (cached : CachedEntry)
    (specMatches hasCapacity : Bool) : PrepareAction :=
  match phase with
  | .shuttingDown => .rejectShuttingDown
  | .active =>
    match cached, specMatches with
    | .live, true => .reuse
    | .exited, true => .reportExited
    | _, _ => if hasCapacity then .start else .rejectCapacity

theorem shutdown_never_starts_or_reuses
    (cached : CachedEntry) (specMatches hasCapacity : Bool) :
    prepareDecision .shuttingDown cached specMatches hasCapacity = .rejectShuttingDown := rfl

theorem live_matching_entry_is_reused_even_at_capacity (hasCapacity : Bool) :
    prepareDecision .active .live true hasCapacity = .reuse := rfl

theorem exited_matching_entry_is_never_blindly_restarted (hasCapacity : Bool) :
    prepareDecision .active .exited true hasCapacity = .reportExited := rfl

theorem stale_entry_replaces_when_capacity_allows (cached : CachedEntry) :
    prepareDecision .active cached false true = .start := by
  cases cached <;> rfl

theorem capacity_refuses_new_start (cached : CachedEntry) :
    prepareDecision .active cached false false = .rejectCapacity := by
  cases cached <;> rfl

/-- What proactive pack reconciliation observes for an already-cached or
in-flight service against the currently published plugin records on disk. -/
inductive InstalledState where
  | missing
  | unauthorized
  | changed
  | current
  deriving DecidableEq, Repr

inductive ReconcileAction where
  | keep
  | retire
  deriving DecidableEq, Repr

/-- Proactive reconciliation retires any service whose runtime is shutting down
or whose installed pack was removed, revoked, upgraded, or reconfigured. A
service whose installation is unchanged is kept so healthy processes remain warm
and unexpected crashes are still reported to the next caller. -/
def reconcileDecision (phase : RuntimePhase) (installed : InstalledState) : ReconcileAction :=
  match phase, installed with
  | .shuttingDown, _ => .retire
  | .active, .current => .keep
  | .active, .missing | .active, .unauthorized | .active, .changed => .retire

theorem shutdown_retires_every_entry (installed : InstalledState) :
    reconcileDecision .shuttingDown installed = .retire := rfl

theorem uninstalled_or_changed_entry_is_retired (phase : RuntimePhase)
    (installed : InstalledState) (h : installed ≠ .current) :
    reconcileDecision phase installed = .retire := by
  cases phase <;> cases installed <;> simp_all [reconcileDecision]

theorem current_entry_survives_active_reconcile :
    reconcileDecision .active .current = .keep := rfl

/-- Decision made after an out-of-lock service startup finishes readiness,
before publishing the process handle into the supervisor table. -/
inductive PublishAction where
  | publish
  | discardAndTerminate
  deriving DecidableEq, Repr

/-- An in-flight startup may publish its process only if the runtime is still
active and its reservation was not invalidated by a targeted recycle,
reconciliation retirement, or shutdown while it was starting. Otherwise the
freshly spawned process group is terminated immediately before waking waiters. -/
def publishDecision (phase : RuntimePhase) (reservationValid : Bool) : PublishAction :=
  if phase == .active && reservationValid then .publish else .discardAndTerminate

theorem shutdown_never_publishes_in_flight_start (reservationValid : Bool) :
    publishDecision .shuttingDown reservationValid = .discardAndTerminate := by
  cases reservationValid <;> rfl

theorem invalidated_reservation_never_publishes (phase : RuntimePhase) :
    publishDecision phase false = .discardAndTerminate := by
  cases phase <;> rfl

/-- Whether a retired service's materialized run directory should be deleted or
kept on disk for crash/startup diagnostics. -/
inductive StateDirDisposition where
  | remove
  | retainForDiagnostics
  deriving DecidableEq, Repr

/-- Clean retirements (shutdown, recycle, upgrade, uninstall, reconfigure) remove
their ephemeral `run-*` directory immediately; unexpected exits and startup
failures retain it so `service.stderr.log` stays inspectable until next boot. -/
def stateDirDisposition (cleanRetirement : Bool) : StateDirDisposition :=
  if cleanRetirement then .remove else .retainForDiagnostics

theorem crash_or_startup_failure_retains_diagnostics :
    stateDirDisposition false = .retainForDiagnostics := rfl

theorem clean_retirement_removes_state_dir :
    stateDirDisposition true = .remove := rfl

/-- Admission for authenticated `RuntimeOperation::RecyclePackServices` on the
runtime operator control endpoint. -/
inductive ControlRecycleAction where
  | recycle
  | rejectUnauthorized
  | rejectStarting
  | rejectStopping
  deriving DecidableEq, Repr

def controlRecycleDecision (operatorAuthorized ready retiring : Bool) : ControlRecycleAction :=
  if !operatorAuthorized then .rejectUnauthorized
  else if retiring then .rejectStopping
  else if !ready then .rejectStarting
  else .recycle

theorem recycle_requires_operator_auth (ready retiring : Bool) :
    controlRecycleDecision false ready retiring = .rejectUnauthorized := by
  cases ready <;> cases retiring <;> rfl

theorem retiring_runtime_rejects_recycle (ready : Bool) :
    controlRecycleDecision true ready true = .rejectStopping := by
  cases ready <;> rfl

theorem starting_runtime_rejects_recycle :
    controlRecycleDecision true false false = .rejectStarting := rfl

/-- Action taken by startup stale-run-dir sweeping and diagnostic pruning for
each `run-*` directory on disk. A directory whose advisory `.owner.lock` is
held belongs to a live runtime and is never touched. An unlocked directory
whose daemon-owned `HostRecordStore` entry names an isolated process group
(`pid == pgid`, distinct from the daemon's own PID/PGID) whose OS start
identity still matches a live process terminates that orphaned group before
removing the directory; PID reuse or an unsafe group never signals any process. -/
inductive StaleRunDirAction where
  | skipLocked
  | skipUnsafeProcess
  | terminateProcessAndRemove
  | removeOnly
  deriving DecidableEq, Repr

def staleRunDirAction
    (lockAcquired hasRecordedProcess processMatchesIdentity safeOwnGroup : Bool) :
    StaleRunDirAction :=
  if !lockAcquired then .skipLocked
  else if hasRecordedProcess && processMatchesIdentity then
    if safeOwnGroup then .terminateProcessAndRemove
    else .skipUnsafeProcess
  else .removeOnly

theorem locked_run_dir_is_never_touched (hasRecorded matchesIdentity safeOwnGroup : Bool) :
    staleRunDirAction false hasRecorded matchesIdentity safeOwnGroup = .skipLocked := rfl

theorem matching_orphan_is_terminated_before_removal :
    staleRunDirAction true true true true = .terminateProcessAndRemove := rfl

theorem mismatched_pid_is_never_signalled (hasRecorded safeOwnGroup : Bool) :
    staleRunDirAction true hasRecorded false safeOwnGroup = .removeOnly := by
  cases hasRecorded <;> cases safeOwnGroup <;> rfl

theorem unsafe_group_is_never_signalled (hasRecorded matchesIdentity : Bool) :
    staleRunDirAction true hasRecorded matchesIdentity false ≠ .terminateProcessAndRemove := by
  cases hasRecorded <;> cases matchesIdentity <;> decide

theorem live_matching_process_is_never_removed_without_reap (safeOwnGroup : Bool) :
    staleRunDirAction true true true safeOwnGroup ≠ .removeOnly := by
  cases safeOwnGroup <;> decide

/-- Maximum number of unlocked diagnostic `run-*` directories retained after
startup failures or unexpected crashes so repeated bind failures cannot leak
unbounded run directories while keeping recent stderr logs inspectable. -/
def diagnosticRunDirLimit : Nat := 4

def retainedDiagnosticRunDirsWithin (limit : Nat) (newestFirst : List Nat) : List Nat :=
  newestFirst.take limit

def retainedDiagnosticRunDirs (newestFirst : List Nat) : List Nat :=
  retainedDiagnosticRunDirsWithin diagnosticRunDirLimit newestFirst

theorem diagnostic_run_dirs_bounded (limit : Nat) (newestFirst : List Nat) :
    (retainedDiagnosticRunDirsWithin limit newestFirst).length ≤ limit :=
  List.length_take_le limit newestFirst

theorem newest_diagnostic_run_dir_retained (newest : Nat) (older : List Nat) :
    newest ∈ retainedDiagnosticRunDirs (newest :: older) := by
  simp [retainedDiagnosticRunDirs, retainedDiagnosticRunDirsWithin, diagnosticRunDirLimit]

end ToolPolicy.PluginServiceLifecycle
