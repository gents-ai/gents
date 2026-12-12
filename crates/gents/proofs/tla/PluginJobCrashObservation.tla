---- MODULE PluginJobCrashObservation ----
\* lean: none
\* crates: gents, gents-toolcalls
\* models: Recovery.pluginJobStepCommitAllowed, PluginJob.Step.wakes
(***************************************************************************)
(* `plugin_job_survives_a_restart_mid_panel` kills a worker runtime after  *)
(* at least one job child is processing, then reboots on the retained      *)
(* store and asserts every child that was still pending at the crash runs  *)
(* to completion.                                                          *)
(*                                                                         *)
(* Actors. The worker runtime spawns three pending job children and its    *)
(* live request loop claims pending children into `processing` as long as  *)
(* the worker process is alive. Once any child is `processing`, the worker *)
(* sends a readiness frame over a Unix socket and blocks until `SIGKILL`.  *)
(* The parent test receives the frame, kills and reaps the worker, opens   *)
(* the retained store, and boots the recovery runtime. On reboot, startup  *)
(* recovery fails every `processing` child that died mid-inference and     *)
(* runs every `pending` child to `completed`.                              *)
(*                                                                         *)
(* `PendingEndsCompleted`: every child observed as `pending` ends          *)
(* `completed` after reboot.                                               *)
(*                                                                         *)
(* GREEN (`SampleAfterKill = TRUE`): the parent snapshots `AgentRequest`   *)
(* rows from the retained store after the worker is reaped and before the  *)
(* recovery runtime boots, so no writer can advance a child between the    *)
(* observation and the kill.                                               *)
(*                                                                         *)
(* RED (`SampleAfterKill = FALSE`): the worker snapshots `child_states`    *)
(* before sending the Unix socket frame (the CI failure of 2026-11-25 on   *)
(* PR #4239). Another child can transition from `pending` to `processing`  *)
(* during the IPC round-trip before `SIGKILL`, get recovered as `failed`,  *)
(* and break the stale-snapshot assertion.                                *)
(*                                                                         *)
(* OnlyDeliveredTerminals checks the rebooted job driver. Without panel    *)
(* validation, a child can finish after a waiting guest reads its input.    *)
(* The commit then acknowledges that result and loses the last wake.       *)
(***************************************************************************)

EXTENDS Naturals

CONSTANTS
  ValidatePanel,
  SampleAfterKill    \* TRUE: parent reads store after SIGKILL; FALSE: worker snapshots pre-IPC

Children == {1, 2, 3}

VARIABLES
  worker,    \* running | signalled | killed
  parent,    \* waiting | killing | rebooting | done
  store,     \* per child: pending | processing | completed | failed
  delivered, acknowledged, stepping,
  observed   \* per child: none | pending | processing

panel == <<delivered, acknowledged, stepping>>
vars == <<worker, parent, store, observed, panel>>

TypeOK ==
  /\ delivered \subseteq Children /\ acknowledged \subseteq Children
  /\ stepping \in BOOLEAN
  /\ worker \in {"running", "signalled", "killed"}
  /\ parent \in {"waiting", "killing", "rebooting", "done"}
  /\ store \in [Children -> {"pending", "processing", "completed", "failed"}]
  /\ observed \in [Children -> {"none", "pending", "processing"}]

Init ==
  /\ delivered = {} /\ acknowledged = {} /\ stepping = FALSE
  /\ worker = "running"
  /\ parent = "waiting"
  /\ store = [c \in Children |-> "pending"]
  /\ observed = [c \in Children |-> "none"]

\* While the worker process is alive (including after sending the socket
\* frame and before SIGKILL lands), its live agent loop may claim any
\* pending child into processing.
ClaimChild(c) ==
  /\ worker \in {"running", "signalled"}
  /\ store[c] = "pending"
  /\ store' = [store EXCEPT ![c] = "processing"]
  /\ UNCHANGED <<worker, parent, observed, panel>>

\* Once at least one child is processing, the worker signals readiness to
\* the parent over the Unix socket. With `SampleAfterKill = FALSE`, it also
\* ships its pre-IPC snapshot of `store`.
SignalReady ==
  /\ worker = "running"
  /\ \E c \in Children : store[c] = "processing"
  /\ worker' = "signalled"
  /\ parent' = "killing"
  /\ observed' = IF SampleAfterKill THEN observed ELSE store
  /\ UNCHANGED <<store, panel>>

\* Parent kills and reaps the worker. With `SampleAfterKill = TRUE`, it
\* opens the retained store with zero live writers and snapshots `store`
\* before booting the recovery runtime.
KillWorker ==
  /\ parent = "killing"
  /\ worker = "signalled"
  /\ worker' = "killed"
  /\ parent' = "rebooting"
  /\ observed' = IF SampleAfterKill THEN store ELSE observed
  /\ UNCHANGED <<store, panel>>

Terminals == {c \in Children : store[c] \in {"completed", "failed"}}

RecoverChild(c) ==
  /\ parent = "rebooting"
  /\ c \notin Terminals
  /\ store' = [store EXCEPT ![c] = IF @ = "processing" THEN "failed" ELSE "completed"]
  /\ UNCHANGED <<worker, parent, observed, panel>>

\* At a fixed revision children only finish. The guest waits for the panel
\* if any child is live. A rejected step has no effects and reads again.
ReadPanel ==
  /\ parent = "rebooting" /\ ~stepping
  /\ Terminals # acknowledged
  /\ delivered' = Terminals /\ stepping' = TRUE
  /\ UNCHANGED <<worker, parent, store, observed, acknowledged>>

CommitPanel ==
  /\ stepping
  /\ stepping' = FALSE
  /\ acknowledged' = IF ValidatePanel /\ delivered # Terminals
                      THEN acknowledged ELSE Terminals
  /\ parent' = IF delivered = Children THEN "done" ELSE parent
  /\ UNCHANGED <<worker, store, observed, delivered>>

Next ==
  \/ \E c \in Children : ClaimChild(c)
  \/ SignalReady
  \/ KillWorker
  \/ \E c \in Children : RecoverChild(c)
  \/ ReadPanel
  \/ CommitPanel

Spec == Init /\ [][Next]_vars

OnlyDeliveredTerminals == acknowledged \subseteq delivered

PendingEndsCompleted ==
  parent = "done" =>
    \A c \in Children : observed[c] = "pending" => store[c] = "completed"

====
