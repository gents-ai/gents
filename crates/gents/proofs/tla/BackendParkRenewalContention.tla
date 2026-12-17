---- MODULE BackendParkRenewalContention ----
\* lean: TransactionReplay.disposition
\* crates: gents-session, gents-store
\* Interleaving of an execution owner's `lifecycle.park_backend_wait`
\* transaction (`RequestLifecycle::park_for_backend` / `park_for_configuration`)
\* and its own background `lifecycle.renew_execution_lease` task
\* (`RenewalTask`) on the same `AgentRequest` document.
\*
\* Both transactions read and update `AgentRequest`. DefraDB MVCC aborts the
\* park transaction at commit whenever a concurrent renewal commits after the
\* park opened its snapshot. If the renewal cadence overlaps every park
\* attempt, parking exhausts its bounded attempt budget and the caller sees a
\* store conflict instead of a durable `WaitingForBackend` transition.
\*
\* `RenewalGate` models the leaf mutex shared between `RenewalTask` and the
\* park entry points:
\*   - TRUE: `park_for_backend` drains any in-flight renewal by acquiring the
\*     gate before opening its transaction and holds the gate across every
\*     attempt. On a committed park it stops `RenewalTask`; when parking cannot
\*     be written, it releases the gate with `RenewalTask` still live.
\*   - FALSE: `RenewalTask` runs concurrently with parking without coordination
\*     (the behavior before the fix).
EXTENDS Naturals, LeanDecision_TransactionReplay

CONSTANTS
  ParkAttempts,    \* bounded attempt budget of park_owned_execution
  MaxRenewals,     \* renewal commits allowed in the trace
  RenewalGate      \* TRUE = shared renewal gate; FALSE = ungated

ASSUME /\ ParkAttempts \in Nat \ {0}
       /\ MaxRenewals \in Nat
       /\ RenewalGate \in BOOLEAN

VARIABLES
  ver,        \* committed version of AgentRequest
  gate,       \* "free" | "park" | "renew"
  pPhase,     \* "idle" | "open" | "retry" | "done" | "exhausted"
  pSnap,      \* AgentRequest version observed by the open park attempt
  pTries,     \* attempts spent by park_owned_execution
  rOpen,      \* a renewal attempt is in flight
  rSnap,      \* AgentRequest version observed by the open renewal attempt
  rCommits,   \* number of committed renewals
  rStopped    \* RenewalTask has been stopped after parking

vars == <<ver, gate, pPhase, pSnap, pTries, rOpen, rSnap, rCommits, rStopped>>

Replays(spent, budget) ==
  disposition("idempotent", "commit", "conflict", FALSE, TRUE,
              spent < budget) = "retry"

TypeOK ==
  /\ ver \in Nat
  /\ gate \in {"free", "park", "renew"}
  /\ pPhase \in {"idle", "open", "retry", "done", "exhausted"}
  /\ pSnap \in Nat
  /\ pTries \in 0..ParkAttempts
  /\ rOpen \in BOOLEAN
  /\ rSnap \in Nat
  /\ rCommits \in 0..MaxRenewals
  /\ rStopped \in BOOLEAN

Init ==
  /\ ver = 0
  /\ gate = "free"
  /\ pPhase = "idle"
  /\ pSnap = 0
  /\ pTries = 0
  /\ rOpen = FALSE
  /\ rSnap = 0
  /\ rCommits = 0
  /\ rStopped = FALSE

\* Parking acquires the renewal gate (when enabled) and opens attempt 1.
ParkStart ==
  /\ pPhase = "idle"
  /\ (~RenewalGate \/ gate = "free")
  /\ gate' = IF RenewalGate THEN "park" ELSE gate
  /\ pPhase' = "open"
  /\ pSnap' = ver
  /\ pTries' = 1
  /\ UNCHANGED <<ver, rOpen, rSnap, rCommits, rStopped>>

\* Retry after a conflict while holding the gate (within transact_idempotent).
ParkRetry ==
  /\ pPhase = "retry"
  /\ pPhase' = "open"
  /\ pSnap' = ver
  /\ pTries' = pTries + 1
  /\ UNCHANGED <<ver, gate, rOpen, rSnap, rCommits, rStopped>>

\* Conflict at commit: ver changed since pSnap.
ParkAbort ==
  /\ pPhase = "open"
  /\ ver # pSnap
  /\ IF Replays(pTries, ParkAttempts)
       THEN /\ pPhase' = "retry"
            /\ UNCHANGED gate
       ELSE /\ pPhase' = "exhausted"
            /\ gate' = IF RenewalGate THEN "free" ELSE gate
  /\ UNCHANGED <<ver, pSnap, pTries, rOpen, rSnap, rCommits, rStopped>>

\* Successful park commit: bumps AgentRequest, stops RenewalTask, releases gate.
ParkCommit ==
  /\ pPhase = "open"
  /\ ver = pSnap
  /\ ver' = ver + 1
  /\ pPhase' = "done"
  /\ gate' = IF RenewalGate THEN "free" ELSE gate
  /\ rStopped' = TRUE
  /\ UNCHANGED <<pSnap, pTries, rOpen, rSnap, rCommits>>

\* RenewalTask begins an attempt while not stopped.
RenewBegin ==
  /\ ~rStopped
  /\ ~rOpen
  /\ rCommits < MaxRenewals
  /\ (~RenewalGate \/ gate = "free")
  /\ gate' = IF RenewalGate THEN "renew" ELSE gate
  /\ rOpen' = TRUE
  /\ rSnap' = ver
  /\ UNCHANGED <<ver, pPhase, pSnap, pTries, rCommits, rStopped>>

\* Renewal commits if AgentRequest did not change since rSnap.
RenewCommit ==
  /\ rOpen
  /\ ver = rSnap
  /\ ver' = ver + 1
  /\ rOpen' = FALSE
  /\ rCommits' = rCommits + 1
  /\ gate' = IF RenewalGate THEN "free" ELSE gate
  /\ UNCHANGED <<pPhase, pSnap, pTries, rSnap, rStopped>>

\* Renewal aborts if AgentRequest changed since rSnap.
RenewAbort ==
  /\ rOpen
  /\ ver # rSnap
  /\ rOpen' = FALSE
  /\ gate' = IF RenewalGate THEN "free" ELSE gate
  /\ UNCHANGED <<ver, pPhase, pSnap, pTries, rSnap, rCommits, rStopped>>

Next ==
  \/ ParkStart
  \/ ParkRetry
  \/ ParkAbort
  \/ ParkCommit
  \/ RenewBegin
  \/ RenewCommit
  \/ RenewAbort

Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ WF_vars(ParkStart)
  /\ WF_vars(ParkRetry)
  /\ WF_vars(ParkAbort)
  /\ WF_vars(ParkCommit)
  /\ WF_vars(RenewCommit)
  /\ WF_vars(RenewAbort)

\* Parking never exhausts its retry budget due to renewal conflicts.
NoParkExhaustion == pPhase # "exhausted"

\* A committed park stops the renewal task.
ParkedStopsRenewal == (pPhase = "done") => rStopped

\* A park that cannot be written leaves the renewal task alive.
ExhaustedKeepsRenewal == (pPhase = "exhausted") => ~rStopped

\* Parking always finishes, either durably parked or with its owner still live.
ParkTerminates == <>(pPhase \in {"done", "exhausted"})

====
