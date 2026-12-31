---- MODULE ReplicaOwedObservation ----
\* lean: none
\* crates: gents-store, gents-tools
(***************************************************************************)
(* Observing settlement of replica ACP entries staged without an explicit  *)
(* transaction handle, by a Vera home that registers a foreign node's       *)
(* document and preserves its writer (`Household::owed_until`).             *)
(*                                                                          *)
(* Actors and real atomic steps.                                            *)
(* 1. Receiver merge (`ExternalDocumentAcp::record_replica_unit` in         *)
(*    DefraDB): commits the replicated genesis with a `PendingRegistration` *)
(*    and two `ReplicaGrant` outbox entries (`reader_manager`, `writer`),   *)
(*    all with `txn = None` and `sendable = TRUE`.                          *)
(* 2. Replica settler (`SettleReplicaAction` -> `settle_replica_unit`):     *)
(*    registers the object on Vera, clears `PendingRegistration`, acquires  *)
(*    `settling` lock, submits `reader_manager` then `writer` one at a time *)
(*    (because `txn = None` disables request batching), and clears each     *)
(*    outbox record in a separate commit (`settle_applied`) after Vera has  *)
(*    already applied the grant on-chain and its light client observer has  *)
(*    published `AcpCacheInvalidated`.                                      *)
(* 3. Background drainer (`drain_owed_changes`): after a transient provider *)
(*    outage aborts `SettleReplicaAction`, retries remaining owed entries   *)
(*    once the provider recovers.                                           *)
(* 4. Observer (`device_group.rs` + `Household::owed_until`): subscribes to *)
(*    collection + `AcpCacheInvalidated`, exits its grant-wait loop as soon *)
(*    as Vera reports `owner` and `writer`, and then calls `settled`        *)
(*    (`owed_until(..., Vec::is_empty)`).                                   *)
(*                                                                          *)
(* Because Vera applies `writer` and emits `AcpCacheInvalidated` BEFORE     *)
(* `settle_applied` commits deletion of `writer`'s outbox record, the       *)
(* observer can enter `owed_until` while `writer` is still `Staged` with    *)
(* `txn = None`.                                                            *)
(*                                                                          *)
(* Safeguards:                                                              *)
(* - `SendWhenNoTxn`: when sendable owed entries have no `txn` handle,      *)
(*   `owed_until` calls `send_owed_acp_as` (which serializes on `settling`  *)
(*   and drives any remaining entries) instead of bailing on missing `txn`. *)
(* - `RetryOnUnavailable`: when `send_owed_acp_as` leaves entries unchanged *)
(*   during a transient provider outage, `owed_until` waits on its          *)
(*   pre-subscribed ACP event channel and retries instead of stopping.      *)
(*                                                                          *)
(* GREEN (`MCReplicaOwedObservation`): both safeguards hold; no missing-txn *)
(* failure, `settled` implies empty outbox and provider grants held, and    *)
(* the observer always eventually reaches `settled`.                        *)
(* RED (`MCReplicaOwedObservationRequireTxn`): drops `SendWhenNoTxn` —      *)
(* reproduces the exact CI failure, violating `NoMissingTxnFailure`.        *)
(* RED (`MCReplicaOwedObservationNoRetry`): drops `RetryOnUnavailable` —    *)
(* violates `EventuallySettled`.                                            *)
(***************************************************************************)

EXTENDS Naturals

CONSTANTS
  SendWhenNoTxn,       \* drive/serialize via `send_owed_acp_as` when `txn = None`
  RetryOnUnavailable,  \* await ACP event and retry if `send_owed_acp_as` hits outage
  DirectEntry          \* also allow callers entering `owed_until` directly without `wait_grants`

Grants == {"reader_manager", "writer"}

VARIABLES
  providerAvail,   \* Vera accepts submissions
  outages,         \* bounded transient outages (0..1)
  providerOwner,   \* Vera holds the replica registration
  providerGrant,   \* Vera holds each replica grant
  owedReg,         \* local PendingRegistration (txn = None) still present
  owedGrant,       \* local OwedChange (txn = None, sendable = TRUE) still present
  obsEventQueued,  \* AcpCacheInvalidated / AcpHeightAdvanced queued for observer
  settlingLock,    \* "none" | "replica" | "observer"
  replicaPc,       \* SettleReplicaAction step
  obsPc            \* test observer + Household::owed_until step

vars == <<providerAvail, outages, providerOwner, providerGrant,
          owedReg, owedGrant, obsEventQueued, settlingLock, replicaPc, obsPc>>

TypeOK ==
  /\ providerAvail \in BOOLEAN
  /\ outages \in 0..1
  /\ providerOwner \in BOOLEAN
  /\ providerGrant \in [Grants -> BOOLEAN]
  /\ owedReg \in BOOLEAN
  /\ owedGrant \in [Grants -> BOOLEAN]
  /\ obsEventQueued \in BOOLEAN
  /\ settlingLock \in {"none", "replica", "observer"}
  /\ replicaPc \in {"reg_submit", "reg_clear", "pass_lock", "rm_apply",
                    "rm_clear", "writer_apply", "writer_clear", "done_unlock", "done"}
  /\ obsPc \in {"wait_grants", "owed_read", "owed_send_lock", "owed_send_run",
                "owed_wait_event", "settled", "failed", "gave_up"}

AnyOwed == owedReg \/ \E g \in Grants : owedGrant[g]

Init ==
  /\ providerAvail = TRUE
  /\ outages = 0
  /\ providerOwner = FALSE
  /\ providerGrant = [g \in Grants |-> FALSE]
  /\ owedReg = TRUE
  /\ owedGrant = [g \in Grants |-> TRUE]
  /\ obsEventQueued = FALSE
  /\ settlingLock = "none"
  /\ replicaPc = "reg_submit"
  /\ obsPc \in IF DirectEntry THEN {"wait_grants", "owed_read"} ELSE {"wait_grants"}

\* Transient Vera unavailability (bounded to 1 outage) and recovery.
ProviderOutage ==
  /\ providerAvail
  /\ outages < 1
  /\ providerAvail' = FALSE
  /\ outages' = outages + 1
  /\ UNCHANGED <<providerOwner, providerGrant, owedReg, owedGrant,
                 obsEventQueued, settlingLock, replicaPc, obsPc>>

ProviderRecover ==
  /\ ~providerAvail
  /\ providerAvail' = TRUE
  /\ obsEventQueued' = TRUE
  /\ UNCHANGED <<outages, providerOwner, providerGrant, owedReg, owedGrant,
                 settlingLock, replicaPc, obsPc>>

\* `SettleReplicaAction` -> `settle_replica_unit` atomic steps.
ReplicaRegisterOnProvider ==
  /\ replicaPc = "reg_submit"
  /\ providerAvail
  /\ providerOwner' = TRUE
  /\ obsEventQueued' = TRUE
  /\ replicaPc' = "reg_clear"
  /\ UNCHANGED <<providerAvail, outages, providerGrant, owedReg, owedGrant,
                 settlingLock, obsPc>>

ReplicaClearRegistration ==
  /\ replicaPc = "reg_clear"
  /\ owedReg' = FALSE
  /\ replicaPc' = "pass_lock"
  /\ UNCHANGED <<providerAvail, outages, providerOwner, providerGrant,
                 owedGrant, obsEventQueued, settlingLock, obsPc>>

ReplicaAcquireLock ==
  /\ replicaPc = "pass_lock"
  /\ settlingLock = "none"
  /\ settlingLock' = "replica"
  /\ replicaPc' = IF owedGrant["reader_manager"] THEN "rm_apply"
                  ELSE IF owedGrant["writer"] THEN "writer_apply"
                  ELSE "done_unlock"
  /\ UNCHANGED <<providerAvail, outages, providerOwner, providerGrant,
                 owedReg, owedGrant, obsEventQueued, obsPc>>

ReplicaApplyReaderManager ==
  /\ replicaPc = "rm_apply"
  /\ providerAvail
  /\ providerGrant' = [providerGrant EXCEPT !["reader_manager"] = TRUE]
  /\ obsEventQueued' = TRUE
  /\ replicaPc' = "rm_clear"
  /\ UNCHANGED <<providerAvail, outages, providerOwner, owedReg, owedGrant,
                 settlingLock, obsPc>>

ReplicaClearReaderManager ==
  /\ replicaPc = "rm_clear"
  /\ owedGrant' = [owedGrant EXCEPT !["reader_manager"] = FALSE]
  /\ replicaPc' = IF owedGrant["writer"] THEN "writer_apply" ELSE "done_unlock"
  /\ UNCHANGED <<providerAvail, outages, providerOwner, providerGrant,
                 owedReg, obsEventQueued, settlingLock, obsPc>>

ReplicaApplyWriter ==
  /\ replicaPc = "writer_apply"
  /\ providerAvail
  /\ providerGrant' = [providerGrant EXCEPT !["writer"] = TRUE]
  /\ obsEventQueued' = TRUE
  /\ replicaPc' = "writer_clear"
  /\ UNCHANGED <<providerAvail, outages, providerOwner, owedReg, owedGrant,
                 settlingLock, obsPc>>

ReplicaClearWriter ==
  /\ replicaPc = "writer_clear"
  /\ owedGrant' = [owedGrant EXCEPT !["writer"] = FALSE]
  /\ replicaPc' = "done_unlock"
  /\ UNCHANGED <<providerAvail, outages, providerOwner, providerGrant,
                 owedReg, obsEventQueued, settlingLock, obsPc>>

ReplicaReleaseLock ==
  /\ replicaPc = "done_unlock"
  /\ settlingLock = "replica"
  /\ settlingLock' = "none"
  /\ replicaPc' = "done"
  /\ UNCHANGED <<providerAvail, outages, providerOwner, providerGrant,
                 owedReg, owedGrant, obsEventQueued, obsPc>>

\* `settle_replica_unit` exits with `ProviderUnavailable` and drops `_pass`.
ReplicaAbortUnavailable ==
  /\ ~providerAvail
  /\ replicaPc \in {"reg_submit", "rm_apply", "writer_apply"}
  /\ settlingLock' = IF settlingLock = "replica" THEN "none" ELSE settlingLock
  /\ replicaPc' = "done"
  /\ UNCHANGED <<providerAvail, outages, providerOwner, providerGrant,
                 owedReg, owedGrant, obsEventQueued, obsPc>>

\* Background drainer (`drain_owed_changes`) settles remaining owed work once
\* `SettleReplicaAction` stopped and the provider is available again.
DrainerPass ==
  /\ replicaPc = "done"
  /\ providerAvail
  /\ AnyOwed
  /\ settlingLock = "none"
  /\ providerOwner' = TRUE
  /\ providerGrant' = [g \in Grants |-> TRUE]
  /\ owedReg' = FALSE
  /\ owedGrant' = [g \in Grants |-> FALSE]
  /\ obsEventQueued' = TRUE
  /\ UNCHANGED <<providerAvail, outages, settlingLock, replicaPc, obsPc>>

\* Test observer: `device_group.rs` grant-wait loop.
ObsWaitGrantsExit ==
  /\ obsPc = "wait_grants"
  /\ providerOwner
  /\ providerGrant["writer"]
  /\ obsPc' = "owed_read"
  /\ UNCHANGED <<providerAvail, outages, providerOwner, providerGrant,
                 owedReg, owedGrant, obsEventQueued, settlingLock, replicaPc>>

ObsWaitGrantsConsumeEvent ==
  /\ obsPc = "wait_grants"
  /\ ~(providerOwner /\ providerGrant["writer"])
  /\ obsEventQueued
  /\ obsEventQueued' = FALSE
  /\ UNCHANGED <<providerAvail, outages, providerOwner, providerGrant,
                 owedReg, owedGrant, settlingLock, replicaPc, obsPc>>

\* `Household::owed_until`: drain stale events, read `owed_acp_as`.
ObsOwedRead ==
  /\ obsPc = "owed_read"
  /\ obsEventQueued' = FALSE
  /\ obsPc' = IF ~AnyOwed THEN "settled"
              ELSE IF SendWhenNoTxn THEN "owed_send_lock"
              ELSE "failed"
  /\ UNCHANGED <<providerAvail, outages, providerOwner, providerGrant,
                 owedReg, owedGrant, settlingLock, replicaPc>>

\* `send_owed_acp_as` acquires `settling` lock (waiting for any in-flight pass).
ObsSendAcquireLock ==
  /\ obsPc = "owed_send_lock"
  /\ settlingLock = "none"
  /\ settlingLock' = "observer"
  /\ obsPc' = "owed_send_run"
  /\ UNCHANGED <<providerAvail, outages, providerOwner, providerGrant,
                 owedReg, owedGrant, obsEventQueued, replicaPc>>

\* `send_owed_acp_as` executes `redrive_registrations` + `settle_owed_changes`
\* and returns the updated `owed_entries`.
ObsSendRun ==
  /\ obsPc = "owed_send_run"
  /\ settlingLock = "observer"
  /\ settlingLock' = "none"
  /\ IF ~AnyOwed THEN
       /\ obsPc' = "settled"
       /\ UNCHANGED <<providerOwner, providerGrant, owedReg, owedGrant, obsEventQueued>>
     ELSE IF providerAvail THEN
       /\ providerOwner' = TRUE
       /\ providerGrant' = [g \in Grants |-> TRUE]
       /\ owedReg' = FALSE
       /\ owedGrant' = [g \in Grants |-> FALSE]
       /\ obsEventQueued' = TRUE
       /\ obsPc' = "settled"
     ELSE
       /\ obsPc' = IF RetryOnUnavailable THEN "owed_wait_event" ELSE "gave_up"
       /\ UNCHANGED <<providerOwner, providerGrant, owedReg, owedGrant, obsEventQueued>>
  /\ UNCHANGED <<providerAvail, outages, replicaPc>>

\* `Household::owed_until`: wake on `AcpCacheInvalidated` / `AcpHeightAdvanced`.
ObsWaitAccessEvent ==
  /\ obsPc = "owed_wait_event"
  /\ obsEventQueued
  /\ obsEventQueued' = FALSE
  /\ obsPc' = "owed_read"
  /\ UNCHANGED <<providerAvail, outages, providerOwner, providerGrant,
                 owedReg, owedGrant, settlingLock, replicaPc>>

Next ==
  \/ ProviderOutage
  \/ ProviderRecover
  \/ ReplicaRegisterOnProvider
  \/ ReplicaClearRegistration
  \/ ReplicaAcquireLock
  \/ ReplicaApplyReaderManager
  \/ ReplicaClearReaderManager
  \/ ReplicaApplyWriter
  \/ ReplicaClearWriter
  \/ ReplicaReleaseLock
  \/ ReplicaAbortUnavailable
  \/ DrainerPass
  \/ ObsWaitGrantsExit
  \/ ObsWaitGrantsConsumeEvent
  \/ ObsOwedRead
  \/ ObsSendAcquireLock
  \/ ObsSendRun
  \/ ObsWaitAccessEvent

Fairness ==
  /\ WF_vars(ProviderRecover)
  /\ WF_vars(ReplicaRegisterOnProvider)
  /\ WF_vars(ReplicaClearRegistration)
  /\ WF_vars(ReplicaAcquireLock)
  /\ WF_vars(ReplicaApplyReaderManager)
  /\ WF_vars(ReplicaClearReaderManager)
  /\ WF_vars(ReplicaApplyWriter)
  /\ WF_vars(ReplicaClearWriter)
  /\ WF_vars(ReplicaReleaseLock)
  /\ WF_vars(ReplicaAbortUnavailable)
  /\ WF_vars(DrainerPass)
  /\ WF_vars(ObsWaitGrantsExit)
  /\ WF_vars(ObsWaitGrantsConsumeEvent)
  /\ WF_vars(ObsOwedRead)
  /\ WF_vars(ObsSendAcquireLock)
  /\ WF_vars(ObsSendRun)
  /\ WF_vars(ObsWaitAccessEvent)

Spec == Init /\ [][Next]_vars /\ Fairness

NoMissingTxnFailure == obsPc # "failed"

SettledImpliesEmptyOutbox ==
  (obsPc = "settled") =>
    (/\ ~owedReg
     /\ \A g \in Grants : ~owedGrant[g]
     /\ providerOwner
     /\ \A g \in Grants : providerGrant[g])

EventuallySettled == <>(obsPc = "settled")
====
