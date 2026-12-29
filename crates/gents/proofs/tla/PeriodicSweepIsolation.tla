---- MODULE PeriodicSweepIsolation ----
\* lean: Recovery.recoveredRequestState, Recovery.periodicSweepLane
\* crates: gents-toolcalls, gents-session, gents
\* Periodic recovery splits sweeps across two scheduling lanes decided by Lean
\* `Recovery.periodicSweepLane`:
\*   - `request_lease`: `RequestLifecycle::repair_terminal_requests`
\*   - `sibling_sweeps`: all other periodic sweeps (including background
\*     completion side-effect redrive and parent-gated inference-call recovery).
\*
\* Isolation scope:
\*   - An active request's execution lease expires while a slow sibling sweep
\*     holds the `sibling_sweeps` lane for `SlowSiblingDuration` ticks.
\*   - An interrupt may arrive dynamically while the request is live or expired.
\*   - Request-lease repair is non-instantaneous: `StartRequestLeaseSweep` begins
\*     a repair attempt that takes `RepairDuration` ticks before
\*     `FinishRequestLeaseSweep` commits the terminal state decided by Lean
\*     `Recovery.recoveredRequestState(interruptPending)` and reschedules the
\*     next pass after `RepairCadence` ticks.
\*   - Parent-gated child recovery (`inference_call`, on `sibling_sweeps`) never
\*     closes the child until its parent request is terminal; it converges once
\*     the sibling lane completes and observes the terminal parent.
\*
\* Safeguards checked by independent red configs:
\*   1. `IsolatedRequestLeaseLane = TRUE` runs `request_lease` independently of
\*      `sibling_sweeps` so expired requests close within `CloseBound` ticks
\*      regardless of `SlowSiblingDuration`. `FALSE` models the shared sequential
\*      loop (`MC_PeriodicSweepIsolation_Red_SharedLoop`).
\*   2. `HonorInterruptOnClose = TRUE` closes expired requests with Lean
\*      `recoveredRequestState(interruptPending)`. `FALSE` ignores pending
\*      interrupts on close (`MC_PeriodicSweepIsolation_Red_IgnoreInterrupt`).
EXTENDS Naturals, LeanDecision_Recovery

CONSTANTS
  Horizon,                  \* total ticks modeled
  SlowSiblingDuration,      \* duration of the slow sibling sweep in ticks
  RepairCadence,            \* ticks between request-lease repair runs
  RepairDuration,           \* non-zero duration of one request-lease repair pass
  CloseBound,               \* maximum ticks an expired request stays open
  IsolatedRequestLeaseLane, \* TRUE = dedicated request_lease lane; FALSE = shared loop
  HonorInterruptOnClose     \* TRUE = use Lean recoveredRequestState; FALSE = ignore interrupt

ASSUME /\ Horizon \in Nat \ {0}
       /\ SlowSiblingDuration \in Nat \ {0}
       /\ RepairCadence \in Nat \ {0}
       /\ RepairDuration \in Nat \ {0}
       /\ CloseBound \in Nat \ {0}
       /\ IsolatedRequestLeaseLane \in BOOLEAN
       /\ HonorInterruptOnClose \in BOOLEAN

VARIABLES
  now,                   \* current wall-clock tick
  reqState,              \* "live" | "expired" | "failed" | "interrupted"
  childState,            \* "running" | "recovered" (parent-gated inference call)
  interruptPending,      \* TRUE once a client recorded an interrupt on the request
  expiredAt,             \* tick when the lease expired (0 while live)
  siblingBusy,           \* TRUE while a slow sibling sweep holds the sibling lane
  siblingStarted,        \* TRUE once the slow sibling episode began
  siblingEndAt,          \* tick when the active sibling sweep finishes
  leaseRepairInFlight,   \* TRUE while a request-lease repair pass is executing
  leaseRepairEndAt,      \* tick when the in-flight request-lease repair finishes
  nextLeaseSweepAt       \* next tick when the request-lease lane is due

vars == <<now, reqState, childState, interruptPending, expiredAt, siblingBusy,
          siblingStarted, siblingEndAt, leaseRepairInFlight, leaseRepairEndAt,
          nextLeaseSweepAt>>

RequestLeaseIsolated ==
  IsolatedRequestLeaseLane /\ periodicSweepLane("request_lease") = "request_lease"

ChildRunsOnSiblingLane ==
  periodicSweepLane("inference_call") = "sibling_sweeps"

ParentTerminal ==
  reqState \in {"failed", "interrupted"}

LeaseSweepStartDue ==
  /\ ~leaseRepairInFlight
  /\ now >= nextLeaseSweepAt
  /\ (RequestLeaseIsolated \/ ~siblingBusy)

LeaseSweepFinishDue ==
  /\ leaseRepairInFlight
  /\ now >= leaseRepairEndAt

SiblingFinishDue ==
  /\ siblingBusy
  /\ now >= siblingEndAt

TypeOK ==
  /\ now \in 0..Horizon
  /\ reqState \in {"live", "expired", "failed", "interrupted"}
  /\ childState \in {"running", "recovered"}
  /\ interruptPending \in BOOLEAN
  /\ expiredAt \in 0..Horizon
  /\ siblingBusy \in BOOLEAN
  /\ siblingStarted \in BOOLEAN
  /\ siblingEndAt \in 0..(Horizon + SlowSiblingDuration)
  /\ leaseRepairInFlight \in BOOLEAN
  /\ leaseRepairEndAt \in 0..(Horizon + RepairDuration)
  /\ nextLeaseSweepAt \in 0..(Horizon + RepairCadence)

Init ==
  /\ now = 0
  /\ reqState = "live"
  /\ childState = "running"
  /\ interruptPending = FALSE
  /\ expiredAt = 0
  /\ siblingBusy = FALSE
  /\ siblingStarted = FALSE
  /\ siblingEndAt = 0
  /\ leaseRepairInFlight = FALSE
  /\ leaseRepairEndAt = 0
  /\ nextLeaseSweepAt = RepairCadence

RecordInterrupt ==
  /\ reqState \in {"live", "expired"}
  /\ ~interruptPending
  /\ interruptPending' = TRUE
  /\ UNCHANGED <<now, reqState, childState, expiredAt, siblingBusy, siblingStarted,
                 siblingEndAt, leaseRepairInFlight, leaseRepairEndAt, nextLeaseSweepAt>>

StartSlowSiblingSweep ==
  /\ ~siblingBusy
  /\ ~siblingStarted
  /\ siblingBusy' = TRUE
  /\ siblingStarted' = TRUE
  /\ siblingEndAt' = now + SlowSiblingDuration
  /\ UNCHANGED <<now, reqState, childState, interruptPending, expiredAt,
                 leaseRepairInFlight, leaseRepairEndAt, nextLeaseSweepAt>>

FinishSlowSiblingSweep ==
  /\ SiblingFinishDue
  /\ siblingBusy' = FALSE
  /\ childState' =
       IF ChildRunsOnSiblingLane /\ ParentTerminal THEN "recovered" ELSE childState
  /\ UNCHANGED <<now, reqState, interruptPending, expiredAt, siblingStarted,
                 siblingEndAt, leaseRepairInFlight, leaseRepairEndAt, nextLeaseSweepAt>>

RecoverChildAfterParent ==
  /\ ChildRunsOnSiblingLane
  /\ ~siblingBusy
  /\ ParentTerminal
  /\ childState = "running"
  /\ childState' = "recovered"
  /\ UNCHANGED <<now, reqState, interruptPending, expiredAt, siblingBusy, siblingStarted,
                 siblingEndAt, leaseRepairInFlight, leaseRepairEndAt, nextLeaseSweepAt>>

LeaseExpires ==
  /\ reqState = "live"
  /\ siblingBusy
  /\ reqState' = "expired"
  /\ expiredAt' = now
  /\ UNCHANGED <<now, childState, interruptPending, siblingBusy, siblingStarted,
                 siblingEndAt, leaseRepairInFlight, leaseRepairEndAt, nextLeaseSweepAt>>

StartRequestLeaseSweep ==
  /\ LeaseSweepStartDue
  /\ leaseRepairInFlight' = TRUE
  /\ leaseRepairEndAt' = now + RepairDuration
  /\ UNCHANGED <<now, reqState, childState, interruptPending, expiredAt, siblingBusy,
                 siblingStarted, siblingEndAt, nextLeaseSweepAt>>

FinishRequestLeaseSweep ==
  /\ LeaseSweepFinishDue
  /\ leaseRepairInFlight' = FALSE
  /\ reqState' =
       IF reqState = "expired" THEN
         IF HonorInterruptOnClose THEN recoveredRequestState(interruptPending)
         ELSE "failed"
       ELSE reqState
  /\ nextLeaseSweepAt' = now + RepairCadence
  /\ UNCHANGED <<now, childState, interruptPending, expiredAt, siblingBusy,
                 siblingStarted, siblingEndAt, leaseRepairEndAt>>

Tick ==
  /\ now < Horizon
  /\ ~LeaseSweepStartDue
  /\ ~LeaseSweepFinishDue
  /\ ~SiblingFinishDue
  /\ now' = now + 1
  /\ UNCHANGED <<reqState, childState, interruptPending, expiredAt, siblingBusy,
                 siblingStarted, siblingEndAt, leaseRepairInFlight, leaseRepairEndAt,
                 nextLeaseSweepAt>>

Done ==
  /\ now = Horizon
  /\ ~LeaseSweepStartDue
  /\ ~LeaseSweepFinishDue
  /\ ~SiblingFinishDue
  /\ UNCHANGED vars

Next ==
  \/ RecordInterrupt
  \/ StartSlowSiblingSweep
  \/ FinishSlowSiblingSweep
  \/ RecoverChildAfterParent
  \/ LeaseExpires
  \/ StartRequestLeaseSweep
  \/ FinishRequestLeaseSweep
  \/ Tick
  \/ Done

Spec == Init /\ [][Next]_vars

\* An expired request never stays open longer than CloseBound ticks, regardless
\* of how long a sibling sweep runs.
ExpiredRequestClosedWithinBound ==
  reqState = "expired" => (now - expiredAt) <= CloseBound

\* An expired request with a pending interrupt is always closed as interrupted,
\* never silently failed.
InterruptAcknowledgedOnClose ==
  reqState = "failed" => ~interruptPending

\* Parent-gated child recovery never closes the child before its parent request
\* is terminal.
ChildRecoveredOnlyAfterTerminalParent ==
  childState = "recovered" => ParentTerminal

====
