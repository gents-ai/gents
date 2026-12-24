---- MODULE GracefulShutdownResume ----
\* lean: RuntimeReconcile.InFlightSelection.ownedWorkFailureAction, RuntimeReconcile.InFlightSelection.wakeReady, RuntimeReconcile.InFlightSelection.wakeBackendAllowed, Runtime.ParkOutcome.parkDisposition, Runtime.ParkOutcome.shutdownParkErrorAction
\* crates: gents, gents-session
\* Interleaving of a graceful runtime shutdown during an in-flight inference
\* stream, background managed-process teardown, concurrent user interruption,
\* park transaction errors/reconciliation, delayed duplicate worker claim during
\* shutdown, and restart resume (including backend change and fallback timing)
\* on the new runtime process.
\*
\* Safeguards, each removed by one constant:
\*   ParkOnShutdown       classify a clean graceful shutdown drain as
\*                        `graceful_shutdown` (Lean `ownedWorkFailureAction` ->
\*                        `park_shutdown`) instead of `permanent` (#5063);
\*   ReconcileParkError   reconcile a shutdown park error via Lean
\*                        `shutdownParkErrorAction` instead of falling back to
\*                        generic `parkDisposition("errored", _)` (which leaves
\*                        a live lease to expire as `execution lease expired`);
\*   JoinBeforeBgStop     join request slots before `background_executions.shutdown()`
\*                        stops retained foreground processes so `park_in_txn`
\*                        never misses an active foreground tool call;
\*   RespectInterrupt     honor a concurrent durable user interrupt latch (even
\*                        after the local interrupt observer exited on shutdown)
\*                        before parking;
\*   FenceShutdownClaim   refuse waking a parked request at the claim boundary
\*                        while the old process is shutting down;
\*   AllowBackendRebind   use Lean `wakeBackendAllowed("shutdown", sameBackend)`
\*                        instead of requiring `sameBackend = TRUE`, so a config
\*                        change across restart never strands the session.
EXTENDS Naturals, LeanDecision_RuntimeReconcile_InFlightSelection, LeanDecision_Runtime_ParkOutcome

CONSTANTS
  ParkOnShutdown,
  ReconcileParkError,
  JoinBeforeBgStop,
  RespectInterrupt,
  FenceShutdownClaim,
  AllowBackendRebind

ASSUME /\ ParkOnShutdown \in BOOLEAN
       /\ ReconcileParkError \in BOOLEAN
       /\ JoinBeforeBgStop \in BOOLEAN
       /\ RespectInterrupt \in BOOLEAN
       /\ FenceShutdownClaim \in BOOLEAN
       /\ AllowBackendRebind \in BOOLEAN

VARIABLES
  proc,                   \* "old" | "restarting" | "new" | "done"
  reqState,               \* "processing" | "waitingForBackend" | "resumingBackend" | "completed" | "failed" | "interrupted"
  waitKind,               \* "none" | "shutdown"
  lease,                  \* "held" | "none" | "expired"
  reason,                 \* "none" | "shutdown" | "lease_expired" | "interrupted" | "deadline_expired"
  partialBuffered,        \* provider emitted partial chunks before shutdown
  partialDurable,         \* partial chunks were durably closed before parking
  fgToolStarted,          \* foreground tool call was active when shutdown began
  fgToolRowActive,        \* AgentToolCall row is still pending/running in store
  fgToolReplayed,         \* active foreground tool was improperly replayed after restart
  bgStopped,              \* background_executions.shutdown() has run
  userInterrupt,          \* durable user interrupt marker written
  observerOpen,           \* local interrupt observer watch channel still open
  interruptedAtPark,      \* durable interrupt existed when park/settle committed
  drainStatus,            \* "none" | "ok" | "failed"
  execPhase,              \* "streaming" | "shutdown_received" | "drained" | "park_errored" | "settled"
  parkErrorCommitted,     \* an errored park transaction had actually committed
  parkAborted,            \* park transaction aborted before committing
  reclaimedDuringShutdown,\* delayed worker in old process woke a parked request
  sameBackend,            \* restarted process runs the same backend as original claim
  healthyPresent,         \* healthy backend observation present on restart
  fallbackDue,            \* retry_at backoff is due
  newGenRan               \* restarted process resumed and completed the request

vars == <<proc, reqState, waitKind, lease, reason, partialBuffered, partialDurable,
          fgToolStarted, fgToolRowActive, fgToolReplayed, bgStopped,
          userInterrupt, observerOpen, interruptedAtPark, drainStatus,
          execPhase, parkErrorCommitted, parkAborted, reclaimedDuringShutdown,
          sameBackend, healthyPresent, fallbackDue, newGenRan>>

TypeOK ==
  /\ proc \in {"old", "restarting", "new", "done"}
  /\ reqState \in {"processing", "waitingForBackend", "resumingBackend",
                   "completed", "failed", "interrupted"}
  /\ waitKind \in {"none", "shutdown"}
  /\ lease \in {"held", "none", "expired"}
  /\ reason \in {"none", "shutdown", "lease_expired", "interrupted", "deadline_expired"}
  /\ partialBuffered \in BOOLEAN
  /\ partialDurable \in BOOLEAN
  /\ fgToolStarted \in BOOLEAN
  /\ fgToolRowActive \in BOOLEAN
  /\ fgToolReplayed \in BOOLEAN
  /\ bgStopped \in BOOLEAN
  /\ userInterrupt \in BOOLEAN
  /\ observerOpen \in BOOLEAN
  /\ interruptedAtPark \in BOOLEAN
  /\ drainStatus \in {"none", "ok", "failed"}
  /\ execPhase \in {"streaming", "shutdown_received", "drained", "park_errored", "settled"}
  /\ parkErrorCommitted \in BOOLEAN
  /\ parkAborted \in BOOLEAN
  /\ reclaimedDuringShutdown \in BOOLEAN
  /\ sameBackend \in BOOLEAN
  /\ healthyPresent \in BOOLEAN
  /\ fallbackDue \in BOOLEAN
  /\ newGenRan \in BOOLEAN

Init ==
  /\ proc = "old"
  /\ reqState = "processing"
  /\ waitKind = "none"
  /\ lease = "held"
  /\ reason = "none"
  /\ partialBuffered \in BOOLEAN
  /\ partialDurable = FALSE
  /\ fgToolStarted \in BOOLEAN
  /\ fgToolRowActive = fgToolStarted
  /\ fgToolReplayed = FALSE
  /\ bgStopped = FALSE
  /\ userInterrupt = FALSE
  /\ observerOpen = TRUE
  /\ interruptedAtPark = FALSE
  /\ drainStatus = "none"
  /\ execPhase = "streaming"
  /\ parkErrorCommitted = FALSE
  /\ parkAborted = FALSE
  /\ reclaimedDuringShutdown = FALSE
  /\ sameBackend \in BOOLEAN
  /\ healthyPresent \in BOOLEAN
  /\ fallbackDue = FALSE
  /\ newGenRan = FALSE

UserInterrupt ==
  /\ ~userInterrupt
  /\ reqState \in {"processing", "waitingForBackend", "resumingBackend"}
  /\ userInterrupt' = TRUE
  /\ UNCHANGED <<proc, reqState, waitKind, lease, reason, partialBuffered,
                 partialDurable, fgToolStarted, fgToolRowActive, fgToolReplayed,
                 bgStopped, observerOpen, interruptedAtPark, drainStatus,
                 execPhase, parkErrorCommitted, parkAborted,
                 reclaimedDuringShutdown, sameBackend, healthyPresent,
                 fallbackDue, newGenRan>>

ReceiveShutdown ==
  /\ proc = "old"
  /\ execPhase = "streaming"
  /\ execPhase' = "shutdown_received"
  /\ observerOpen' = FALSE
  /\ UNCHANGED <<proc, reqState, waitKind, lease, reason, partialBuffered,
                 partialDurable, fgToolStarted, fgToolRowActive, fgToolReplayed,
                 bgStopped, userInterrupt, interruptedAtPark, drainStatus,
                 parkErrorCommitted, parkAborted, reclaimedDuringShutdown,
                 sameBackend, healthyPresent, fallbackDue, newGenRan>>

\* Teardown's `background_executions.shutdown()` stops managed processes.
\* With `JoinBeforeBgStop = TRUE`, it only runs after request slots settle.
\* With `JoinBeforeBgStop = FALSE`, it races with `ParkTxn` and clears active
\* foreground tool rows before `park_in_txn` inspects them.
BackgroundProcessStop ==
  /\ proc = "old"
  /\ execPhase # "streaming"
  /\ ~bgStopped
  /\ (~JoinBeforeBgStop \/ execPhase = "settled")
  /\ bgStopped' = TRUE
  /\ fgToolRowActive' = FALSE
  /\ UNCHANGED <<proc, reqState, waitKind, lease, reason, partialBuffered,
                 partialDurable, fgToolStarted, fgToolReplayed, userInterrupt,
                 observerOpen, interruptedAtPark, drainStatus, execPhase,
                 parkErrorCommitted, parkAborted, reclaimedDuringShutdown,
                 sameBackend, healthyPresent, fallbackDue, newGenRan>>

DrainOk ==
  /\ proc = "old"
  /\ execPhase = "shutdown_received"
  /\ execPhase' = "drained"
  /\ drainStatus' = "ok"
  /\ partialDurable' = partialBuffered
  /\ UNCHANGED <<proc, reqState, waitKind, lease, reason, partialBuffered,
                 fgToolStarted, fgToolRowActive, fgToolReplayed, bgStopped,
                 userInterrupt, observerOpen, interruptedAtPark,
                 parkErrorCommitted, parkAborted, reclaimedDuringShutdown,
                 sameBackend, healthyPresent, fallbackDue, newGenRan>>

DrainFail ==
  /\ proc = "old"
  /\ execPhase = "shutdown_received"
  /\ execPhase' = "drained"
  /\ drainStatus' = "failed"
  /\ UNCHANGED <<proc, reqState, waitKind, lease, reason, partialBuffered,
                 partialDurable, fgToolStarted, fgToolRowActive, fgToolReplayed,
                 bgStopped, userInterrupt, observerOpen, interruptedAtPark,
                 parkErrorCommitted, parkAborted, reclaimedDuringShutdown,
                 sameBackend, healthyPresent, fallbackDue, newGenRan>>

\* Executor settles after drain using Lean `ownedWorkFailureAction` and `parkDisposition`.
\* A park transaction may succeed, be refused on an active foreground tool, observe a
\* durable user interrupt, or return an error (either committed or aborted).
ParkOrSettle ==
  /\ proc = "old"
  /\ execPhase = "drained"
  /\ interruptedAtPark' = userInterrupt
  /\ LET failure == IF ParkOnShutdown THEN "graceful_shutdown" ELSE "permanent"
         action == ownedWorkFailureAction(drainStatus = "failed", FALSE, failure)
     IN IF action = "drain_failed" THEN
          /\ execPhase' = "settled"
          /\ UNCHANGED <<reqState, waitKind, lease, reason, parkErrorCommitted, parkAborted>>
        ELSE IF RespectInterrupt /\ userInterrupt THEN
          /\ reqState' = "interrupted"
          /\ waitKind' = "none"
          /\ lease' = "none"
          /\ reason' = "interrupted"
          /\ execPhase' = "settled"
          /\ UNCHANGED <<parkErrorCommitted, parkAborted>>
        ELSE IF action = "fail" THEN
          /\ reqState' = "failed"
          /\ waitKind' = "none"
          /\ lease' = "none"
          /\ reason' = "shutdown"
          /\ execPhase' = "settled"
          /\ UNCHANGED <<parkErrorCommitted, parkAborted>>
        ELSE
          \E outcome \in {"normal", "err_committed", "err_aborted"} :
            IF outcome = "normal" THEN
              LET attempt == IF fgToolRowActive THEN "refused" ELSE "parked"
                  disp == parkDisposition(attempt, "owned")
              IN IF disp = "parked" THEN
                   /\ reqState' = "waitingForBackend"
                   /\ waitKind' = "shutdown"
                   /\ lease' = "none"
                   /\ reason' = "none"
                   /\ execPhase' = "settled"
                   /\ UNCHANGED <<parkErrorCommitted, parkAborted>>
                 ELSE
                   /\ reqState' = "failed"
                   /\ waitKind' = "none"
                   /\ lease' = "none"
                   /\ reason' = "shutdown"
                   /\ execPhase' = "settled"
                   /\ UNCHANGED <<parkErrorCommitted, parkAborted>>
            ELSE IF outcome = "err_committed" /\ ~fgToolRowActive THEN
              /\ reqState' = "waitingForBackend"
              /\ waitKind' = "shutdown"
              /\ lease' = "none"
              /\ reason' = "none"
              /\ parkErrorCommitted' = TRUE
              /\ parkAborted' = FALSE
              /\ execPhase' = "park_errored"
            ELSE
              /\ parkErrorCommitted' = FALSE
              /\ parkAborted' = TRUE
              /\ execPhase' = "park_errored"
              /\ UNCHANGED <<reqState, waitKind, lease, reason>>
  /\ UNCHANGED <<proc, partialBuffered, partialDurable, fgToolStarted,
                 fgToolRowActive, fgToolReplayed, bgStopped, userInterrupt,
                 observerOpen, drainStatus, reclaimedDuringShutdown,
                 sameBackend, healthyPresent, fallbackDue, newGenRan>>

\* Reconcile a shutdown park transaction error using Lean `shutdownParkErrorAction`
\* (or generic `parkDisposition("errored", _)` when `ReconcileParkError = FALSE`).
ReconcileErroredPark ==
  /\ proc = "old"
  /\ execPhase = "park_errored"
  /\ LET obsOwnership == IF parkErrorCommitted THEN "not_owned" ELSE "owned"
         disp ==
           IF ReconcileParkError
           THEN shutdownParkErrorAction(parkErrorCommitted, obsOwnership)
           ELSE parkDisposition("errored", obsOwnership)
     IN IF disp = "parked" THEN
          /\ execPhase' = "settled"
          /\ UNCHANGED <<reqState, waitKind, lease, reason>>
        ELSE IF disp = "failed" THEN
          /\ reqState' = IF userInterrupt THEN "interrupted" ELSE "failed"
          /\ waitKind' = "none"
          /\ lease' = "none"
          /\ reason' = IF userInterrupt THEN "interrupted" ELSE "shutdown"
          /\ execPhase' = "settled"
        ELSE
          \* uncertain_parking: leaves request `processing` with lease held
          /\ execPhase' = "settled"
          /\ UNCHANGED <<reqState, waitKind, lease, reason>>
  /\ UNCHANGED <<proc, partialBuffered, partialDurable, fgToolStarted,
                 fgToolRowActive, fgToolReplayed, bgStopped, userInterrupt,
                 observerOpen, interruptedAtPark, drainStatus,
                 parkErrorCommitted, parkAborted, reclaimedDuringShutdown,
                 sameBackend, healthyPresent, fallbackDue, newGenRan>>

\* A delayed duplicate worker already admitted in the shutting-down process
\* attempts to wake the newly parked request.
StaleWorkerWakeAttempt ==
  /\ proc = "old"
  /\ reqState = "waitingForBackend"
  /\ ~FenceShutdownClaim
  /\ ~reclaimedDuringShutdown
  /\ reclaimedDuringShutdown' = TRUE
  /\ UNCHANGED <<proc, reqState, waitKind, lease, reason, partialBuffered,
                 partialDurable, fgToolStarted, fgToolRowActive, fgToolReplayed,
                 bgStopped, userInterrupt, observerOpen, interruptedAtPark,
                 drainStatus, execPhase, parkErrorCommitted, parkAborted,
                 sameBackend, healthyPresent, fallbackDue, newGenRan>>

OldProcessExit ==
  /\ proc = "old"
  /\ execPhase = "settled"
  /\ bgStopped
  /\ proc' = "restarting"
  /\ UNCHANGED <<reqState, waitKind, lease, reason, partialBuffered,
                 partialDurable, fgToolStarted, fgToolRowActive, fgToolReplayed,
                 bgStopped, userInterrupt, observerOpen, interruptedAtPark,
                 drainStatus, execPhase, parkErrorCommitted, parkAborted,
                 reclaimedDuringShutdown, sameBackend, healthyPresent,
                 fallbackDue, newGenRan>>

NewProcessBoot ==
  /\ proc = "restarting"
  /\ proc' = "new"
  /\ UNCHANGED <<reqState, waitKind, lease, reason, partialBuffered,
                 partialDurable, fgToolStarted, fgToolRowActive, fgToolReplayed,
                 bgStopped, userInterrupt, observerOpen, interruptedAtPark,
                 drainStatus, execPhase, parkErrorCommitted, parkAborted,
                 reclaimedDuringShutdown, sameBackend, healthyPresent,
                 fallbackDue, newGenRan>>

FallbackTimerFires ==
  /\ proc = "new"
  /\ reqState = "waitingForBackend"
  /\ ~fallbackDue
  /\ fallbackDue' = TRUE
  /\ UNCHANGED <<proc, reqState, waitKind, lease, reason, partialBuffered,
                 partialDurable, fgToolStarted, fgToolRowActive, fgToolReplayed,
                 bgStopped, userInterrupt, observerOpen, interruptedAtPark,
                 drainStatus, execPhase, parkErrorCommitted, parkAborted,
                 reclaimedDuringShutdown, sameBackend, healthyPresent, newGenRan>>

NewProcessSettleInterruptedParked ==
  /\ proc = "new"
  /\ reqState = "waitingForBackend"
  /\ userInterrupt
  /\ reqState' = "interrupted"
  /\ waitKind' = "none"
  /\ reason' = "interrupted"
  /\ UNCHANGED <<proc, lease, partialBuffered, partialDurable, fgToolStarted,
                 fgToolRowActive, fgToolReplayed, bgStopped, userInterrupt,
                 observerOpen, interruptedAtPark, drainStatus, execPhase,
                 parkErrorCommitted, parkAborted, reclaimedDuringShutdown,
                 sameBackend, healthyPresent, fallbackDue, newGenRan>>

NewProcessWakeParked ==
  /\ proc = "new"
  /\ reqState = "waitingForBackend"
  /\ ~userInterrupt
  /\ waitKind = "shutdown"
  /\ (IF AllowBackendRebind THEN wakeBackendAllowed(waitKind, sameBackend) ELSE sameBackend)
  /\ wakeReady(waitKind, TRUE, fallbackDue, FALSE, healthyPresent)
  /\ reqState' = "resumingBackend"
  /\ waitKind' = "none"
  /\ lease' = "held"
  /\ UNCHANGED <<proc, reason, partialBuffered, partialDurable, fgToolStarted,
                 fgToolRowActive, fgToolReplayed, bgStopped, userInterrupt,
                 observerOpen, interruptedAtPark, drainStatus, execPhase,
                 parkErrorCommitted, parkAborted, reclaimedDuringShutdown,
                 sameBackend, healthyPresent, fallbackDue, newGenRan>>

NewProcessDeadlineExpireParked ==
  /\ proc = "new"
  /\ reqState = "waitingForBackend"
  /\ ~userInterrupt
  /\ ~(IF AllowBackendRebind THEN wakeBackendAllowed(waitKind, sameBackend) ELSE sameBackend)
  /\ reqState' = "failed"
  /\ waitKind' = "none"
  /\ reason' = "deadline_expired"
  /\ UNCHANGED <<proc, lease, partialBuffered, partialDurable, fgToolStarted,
                 fgToolRowActive, fgToolReplayed, bgStopped, userInterrupt,
                 observerOpen, interruptedAtPark, drainStatus, execPhase,
                 parkErrorCommitted, parkAborted, reclaimedDuringShutdown,
                 sameBackend, healthyPresent, fallbackDue, newGenRan>>

NewProcessCompleteResumed ==
  /\ proc = "new"
  /\ reqState = "resumingBackend"
  /\ reqState' = "completed"
  /\ lease' = "none"
  /\ newGenRan' = TRUE
  /\ fgToolReplayed' = fgToolStarted
  /\ UNCHANGED <<proc, waitKind, reason, partialBuffered, partialDurable,
                 fgToolStarted, fgToolRowActive, bgStopped, userInterrupt,
                 observerOpen, interruptedAtPark, drainStatus, execPhase,
                 parkErrorCommitted, parkAborted, reclaimedDuringShutdown,
                 sameBackend, healthyPresent, fallbackDue>>

NewProcessLeaseExpire ==
  /\ proc = "new"
  /\ reqState = "processing"
  /\ lease = "held"
  /\ lease' = "expired"
  /\ reqState' = "failed"
  /\ reason' = "lease_expired"
  /\ UNCHANGED <<proc, waitKind, partialBuffered, partialDurable, fgToolStarted,
                 fgToolRowActive, fgToolReplayed, bgStopped, userInterrupt,
                 observerOpen, interruptedAtPark, drainStatus, execPhase,
                 parkErrorCommitted, parkAborted, reclaimedDuringShutdown,
                 sameBackend, healthyPresent, fallbackDue, newGenRan>>

Finish ==
  /\ proc = "new"
  /\ reqState \in {"completed", "failed", "interrupted"}
  /\ proc' = "done"
  /\ UNCHANGED <<reqState, waitKind, lease, reason, partialBuffered,
                 partialDurable, fgToolStarted, fgToolRowActive, fgToolReplayed,
                 bgStopped, userInterrupt, observerOpen, interruptedAtPark,
                 drainStatus, execPhase, parkErrorCommitted, parkAborted,
                 reclaimedDuringShutdown, sameBackend, healthyPresent,
                 fallbackDue, newGenRan>>

Done ==
  /\ proc = "done"
  /\ UNCHANGED vars

Next ==
  \/ UserInterrupt
  \/ ReceiveShutdown
  \/ BackgroundProcessStop
  \/ DrainOk
  \/ DrainFail
  \/ ParkOrSettle
  \/ ReconcileErroredPark
  \/ StaleWorkerWakeAttempt
  \/ OldProcessExit
  \/ NewProcessBoot
  \/ FallbackTimerFires
  \/ NewProcessSettleInterruptedParked
  \/ NewProcessWakeParked
  \/ NewProcessDeadlineExpireParked
  \/ NewProcessCompleteResumed
  \/ NewProcessLeaseExpire
  \/ Finish
  \/ Done

Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ WF_vars(ReceiveShutdown)
  /\ WF_vars(BackgroundProcessStop)
  /\ WF_vars(DrainOk)
  /\ WF_vars(DrainFail)
  /\ WF_vars(ParkOrSettle)
  /\ WF_vars(ReconcileErroredPark)
  /\ WF_vars(OldProcessExit)
  /\ WF_vars(NewProcessBoot)
  /\ WF_vars(FallbackTimerFires)
  /\ WF_vars(NewProcessSettleInterruptedParked)
  /\ WF_vars(NewProcessWakeParked)
  /\ WF_vars(NewProcessDeadlineExpireParked)
  /\ WF_vars(NewProcessCompleteResumed)
  /\ WF_vars(NewProcessLeaseExpire)
  /\ WF_vars(Finish)

\* A cleanly drained graceful shutdown never ends as execution lease expired,
\* even when the park transaction encounters an error.
NeverExpiresAfterGracefulDrain ==
  (drainStatus = "ok") => (reason # "lease_expired")

\* A request whose foreground tool was active when shutdown began is never
\* parked and replayed on restart.
NoForegroundToolReplay == ~fgToolReplayed

\* A durable user interrupt present when park/settle ran never leaves the
\* request parked.
InterruptWinsOverShutdownPark ==
  ~(interruptedAtPark /\ reqState = "waitingForBackend")

\* A delayed worker in the shutting-down process never wakes a parked request.
NoReclaimDuringShutdown == ~reclaimedDuringShutdown

\* Resumed requests retain any partial output received before shutdown.
PartialOutputPreservedOnResume ==
  (newGenRan /\ partialBuffered) => partialDurable

\* Every cleanly drained, uninterrupted request without an active foreground
\* tool whose park succeeded (or committed despite an error) resumes and
\* completes on the restarted process, even if the backend changed.
ResumableShutdownResumes ==
  (proc = "done" /\ drainStatus = "ok" /\ ~fgToolStarted /\ ~userInterrupt /\ ~parkAborted) =>
    (reqState = "completed" /\ newGenRan)

EventualTermination == <>(proc = "done")

====
