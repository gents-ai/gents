---- MODULE PluginJobCrashObservation ----
\* lean: none
\* crates: gents, gents-toolcalls, gents-session, gents-loop
\* models: Recovery.pluginJobStepCommitAllowed, PluginJob.Step.wakes, RequestExecutionLease.effectiveExpiry, RequestExecutionLease.renewalAttemptDisposition
(***************************************************************************)
(* `plugin_job_survives_a_restart_mid_panel` kills a worker runtime after  *)
(* at least one job child is processing, then reboots on the retained      *)
(* store and asserts every child that was still pending at the crash runs  *)
(* to completion.                                                          *)
(*                                                                         *)
(* Actors. The worker runtime runs the parent turn's step 0 (`AdoptJob`),  *)
(* spawning three pending job children, and its live child agent loop      *)
(* claims pending children into `processing` as long as the worker process *)
(* is alive. The worker observer runs `wait_job` (waiting for all three    *)
(* children to be `Live`, i.e. `pending` or `processing`), then waits      *)
(* until at least one child is `processing`, sends a readiness frame over  *)
(* a Unix socket (`SignalReady`), and blocks until `SIGKILL`. The parent   *)
(* test receives the frame, kills and reaps the worker (`KillWorker`),     *)
(* opens the retained store, snapshots the crashed child states, expires   *)
(* crashed active leases when `DrivePostCrashLeaseExpiry = TRUE`, and      *)
(* boots the recovery runtime. On reboot, startup recovery reclaims every  *)
(* expired active child into a terminal state (`failed`) and runs every    *)
(* `pending` child to `completed`.                                         *)
(*                                                                         *)
(* `PendingEndsCompleted`: every child observed as `pending` ends          *)
(* `completed` after reboot.                                               *)
(*                                                                         *)
(* `OnlyDeliveredTerminals`: the rebooted job driver never acknowledges a  *)
(* terminal child that was not delivered to the waiting guest.             *)
(*                                                                         *)
(* `WorkerReachesReady`: the pre-crash worker always reaches readiness and *)
(* is killed by the parent without stalling on an unexercised lease cut.   *)
(*                                                                         *)
(* `RebootCompletes`: the rebooted recovery runtime always reclaims        *)
(* crashed active children and completes the panel.                        *)
(*                                                                         *)
(* GREEN (`MCPluginJobCrashObservation.cfg`): `SampleAfterKill = TRUE`,    *)
(* `ValidatePanel = TRUE`, `ShortPreCrashLease = FALSE` (the pre-crash     *)
(* worker binds `UNREACHED_DEADLINE` so host contention cannot cut the     *)
(* parent or any child before `SignalReady`), and                          *)
(* `DrivePostCrashLeaseExpiry = TRUE` (after `SIGKILL` and before reboot,  *)
(* crashed active children have their leases expired so startup recovery   *)
(* reclaims them deterministically).                                       *)
(*                                                                         *)
(* RED (`SampleAfterKill = FALSE`): the worker snapshots `child_states`    *)
(* before sending the Unix socket frame (PR #4239). Another child can      *)
(* transition from `pending` to `processing` before `SIGKILL` and violate  *)
(* `PendingEndsCompleted`.                                                 *)
(*                                                                         *)
(* RED (`ValidatePanel = FALSE`): without panel validation, a child can    *)
(* finish after a waiting guest reads its input and violate                *)
(* `OnlyDeliveredTerminals`.                                               *)
(*                                                                         *)
(* RED (`ShortPreCrashLease = TRUE`): the recurring 600 s CI timeout       *)
(* (`job crash worker readiness: Elapsed(())` on PRs #4866, #4908, #4948,  *)
(* #4949). Binding a 4 s execution lease on the pre-crash worker lets a    *)
(* >= 2 s host stall expire the parent lease before `AdoptJob` or a child  *)
(* lease before `WaitJob` / `SignalReady`, permanently falsifying the      *)
(* observer predicates and violating `WorkerReachesReady`.                 *)
(*                                                                         *)
(* RED (`ShortPreCrashLease = FALSE`, `DrivePostCrashLeaseExpiry = FALSE`):*)
(* removing the short pre-crash lease without expiring crashed active      *)
(* children's leases after `SIGKILL` leaves crashed `processing` children  *)
(* unreclaimable on reboot, violating `RebootCompletes`.                   *)
(***************************************************************************)

EXTENDS Naturals

CONSTANTS
  ValidatePanel,
  SampleAfterKill,           \* TRUE: parent reads store after SIGKILL; FALSE: worker snapshots pre-IPC
  ShortPreCrashLease,        \* TRUE: 4 s wall-clock lease can expire while worker is alive
  DrivePostCrashLeaseExpiry  \* TRUE: parent expires crashed active leases after SIGKILL before reboot

Children == {1, 2, 3}

VARIABLES
  worker,         \* running | signalled | killed
  parent,         \* waiting | killing | rebooting | done
  jobAdopted,     \* parent request committed adopt_step0
  parentDead,     \* parent request lost its short pre-crash lease before AdoptJob
  waitJobPassed,  \* worker's wait_job observed 3 Live children
  store,          \* per child: pending | processing | completed | failed | dead
  leaseExpired,   \* per child: execution lease is past expiry
  delivered, acknowledged, stepping,
  observed        \* per child: none | pending | processing | dead

panel == <<delivered, acknowledged, stepping>>
readiness == <<jobAdopted, parentDead, waitJobPassed, leaseExpired>>
vars == <<worker, parent, store, observed, panel, readiness>>

TypeOK ==
  /\ delivered \subseteq Children /\ acknowledged \subseteq Children
  /\ stepping \in BOOLEAN
  /\ worker \in {"running", "signalled", "killed"}
  /\ parent \in {"waiting", "killing", "rebooting", "done"}
  /\ jobAdopted \in BOOLEAN
  /\ parentDead \in BOOLEAN
  /\ waitJobPassed \in BOOLEAN
  /\ store \in [Children -> {"pending", "processing", "completed", "failed", "dead"}]
  /\ leaseExpired \in [Children -> BOOLEAN]
  /\ observed \in [Children -> {"none", "pending", "processing", "dead"}]

Init ==
  /\ delivered = {} /\ acknowledged = {} /\ stepping = FALSE
  /\ worker = "running"
  /\ parent = "waiting"
  /\ jobAdopted = FALSE
  /\ parentDead = FALSE
  /\ waitJobPassed = FALSE
  /\ store = [c \in Children |-> "pending"]
  /\ leaseExpired = [c \in Children |-> FALSE]
  /\ observed = [c \in Children |-> "none"]

\* Parent request commits `plugin_job.adopt_step0`, making the 3 children
\* observable in `pending`.
AdoptJob ==
  /\ worker = "running"
  /\ ~jobAdopted
  /\ ~parentDead
  /\ jobAdopted' = TRUE
  /\ UNCHANGED <<worker, parent, parentDead, waitJobPassed, store, leaseExpired, observed, panel>>

\* With a short pre-crash wall-clock lease (`stream_liveness_timeout_secs = 4`),
\* host scheduling/store contention >= Lease/2 can expire the parent request
\* before `adopt_step0` commits.
ExpireParentLease ==
  /\ ShortPreCrashLease
  /\ worker = "running"
  /\ ~jobAdopted
  /\ ~parentDead
  /\ parentDead' = TRUE
  /\ UNCHANGED <<worker, parent, jobAdopted, waitJobPassed, store, leaseExpired, observed, panel>>

\* While the worker process is alive (including after sending the socket
\* frame and before SIGKILL lands), its live agent loop may claim any
\* pending child into processing.
ClaimChild(c) ==
  /\ jobAdopted
  /\ worker \in {"running", "signalled"}
  /\ store[c] = "pending"
  /\ store' = [store EXCEPT ![c] = "processing"]
  /\ leaseExpired' = [leaseExpired EXCEPT ![c] = FALSE]
  /\ UNCHANGED <<worker, parent, jobAdopted, parentDead, waitJobPassed, observed, panel>>

\* With a short pre-crash wall-clock lease, a paused `processing` child can
\* lose its lease under host contention and be swept to `dead` (terminal).
ExpireChildLease(c) ==
  /\ ShortPreCrashLease
  /\ jobAdopted
  /\ worker \in {"running", "signalled"}
  /\ store[c] = "processing"
  /\ store' = [store EXCEPT ![c] = "dead"]
  /\ leaseExpired' = [leaseExpired EXCEPT ![c] = TRUE]
  /\ UNCHANGED <<worker, parent, jobAdopted, parentDead, waitJobPassed, observed, panel>>

\* Worker's `wait_job`: observes 3 children all in `JobChildState::Live`
\* (`pending` or `processing`).
WaitJob ==
  /\ worker = "running"
  /\ jobAdopted
  /\ ~waitJobPassed
  /\ \A c \in Children : store[c] \in {"pending", "processing"}
  /\ waitJobPassed' = TRUE
  /\ UNCHANGED <<worker, parent, jobAdopted, parentDead, store, leaseExpired, observed, panel>>

\* Once `wait_job` has passed and at least one child is processing, the worker
\* signals readiness to the parent over the Unix socket. With
\* `SampleAfterKill = FALSE`, it also ships its pre-IPC snapshot of `store`.
SignalReady ==
  /\ worker = "running"
  /\ waitJobPassed
  /\ \E c \in Children : store[c] = "processing"
  /\ worker' = "signalled"
  /\ parent' = "killing"
  /\ observed' = IF SampleAfterKill THEN observed ELSE store
  /\ UNCHANGED <<jobAdopted, parentDead, waitJobPassed, store, leaseExpired, panel>>

\* Parent kills and reaps the worker. With `SampleAfterKill = TRUE`, it
\* opens the retained store with zero live writers and snapshots `store`
\* before booting the recovery runtime. With `DrivePostCrashLeaseExpiry`,
\* it expires every crashed active child's lease before recovery boots.
KillWorker ==
  /\ parent = "killing"
  /\ worker = "signalled"
  /\ worker' = "killed"
  /\ parent' = "rebooting"
  /\ observed' = IF SampleAfterKill THEN store ELSE observed
  /\ leaseExpired' =
       IF DrivePostCrashLeaseExpiry
         THEN [c \in Children |-> leaseExpired[c] \/ store[c] = "processing"]
         ELSE leaseExpired
  /\ UNCHANGED <<jobAdopted, parentDead, waitJobPassed, store, panel>>

Terminals == {c \in Children : store[c] \in {"completed", "failed", "dead"}}

RecoverChild(c) ==
  /\ parent = "rebooting"
  /\ c \notin Terminals
  /\ store[c] = "processing" => (leaseExpired[c] \/ ShortPreCrashLease)
  /\ store' = [store EXCEPT ![c] = IF @ = "processing" THEN "failed" ELSE "completed"]
  /\ UNCHANGED <<worker, parent, jobAdopted, parentDead, waitJobPassed, leaseExpired, observed, panel>>

\* At a fixed revision children only finish. The guest waits for the panel
\* if any child is live. A rejected step has no effects and reads again.
ReadPanel ==
  /\ parent = "rebooting" /\ ~stepping
  /\ Terminals # acknowledged
  /\ delivered' = Terminals /\ stepping' = TRUE
  /\ UNCHANGED <<worker, parent, store, observed, acknowledged, readiness>>

CommitPanel ==
  /\ stepping
  /\ stepping' = FALSE
  /\ acknowledged' = IF ValidatePanel /\ delivered # Terminals
                      THEN acknowledged ELSE Terminals
  /\ parent' = IF delivered = Children THEN "done" ELSE parent
  /\ UNCHANGED <<worker, store, observed, delivered, readiness>>

Next ==
  \/ AdoptJob
  \/ ExpireParentLease
  \/ \E c \in Children : ClaimChild(c)
  \/ \E c \in Children : ExpireChildLease(c)
  \/ WaitJob
  \/ SignalReady
  \/ KillWorker
  \/ \E c \in Children : RecoverChild(c)
  \/ ReadPanel
  \/ CommitPanel

Spec ==
  /\ Init /\ [][Next]_vars
  /\ WF_vars(AdoptJob)
  /\ WF_vars(WaitJob)
  /\ WF_vars(SignalReady)
  /\ WF_vars(KillWorker)
  /\ \A c \in Children : WF_vars(ClaimChild(c)) /\ WF_vars(RecoverChild(c))
  /\ WF_vars(ReadPanel)
  /\ WF_vars(CommitPanel)

OnlyDeliveredTerminals == acknowledged \subseteq delivered

PendingEndsCompleted ==
  parent = "done" =>
    \A c \in Children : observed[c] = "pending" => store[c] = "completed"

WorkerReachesReady == <>(worker = "killed")

RebootCompletes == <>(parent = "done")

====
