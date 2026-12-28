---- MODULE PeriodicSweepIsolation ----
\* lean: none
\* crates: gents-toolcalls, gents
\* models: Recovery.periodicRecoveryLane
\* Periodic recovery runs two classes of sweeps: expired-request lease repair
\* (`RequestLifecycle::repair_terminal_requests`) and sibling sweeps (such as
\* `reconcile_background_completion_side_effects`).
\*
\* An active request's execution lease expires while a sibling sweep is holding
\* its pass for `SlowSiblingDuration` ticks. Under `IsolatedRequestLeaseLane = TRUE`
\* (Lean `Recovery.periodicRecoveryLane`), expired-request repair runs on its own
\* periodic lane and closes the expired request (recording `interrupted` if an
\* interrupt was pending, else `failed`) within `RepairCadence` ticks, regardless
\* of how long the sibling sweep takes. Under `IsolatedRequestLeaseLane = FALSE`
\* (the pre-#5186 single sequential loop), the expired request stays open until
\* the slow sibling sweep finishes, violating `ExpiredRequestClosedWithinBound`.
EXTENDS Naturals

CONSTANTS
  Horizon,                  \* total ticks modeled
  SlowSiblingDuration,      \* duration of the slow sibling sweep in ticks
  RepairCadence,            \* ticks between request-lease repair runs
  CloseBound,               \* maximum acceptable ticks an expired request stays open
  IsolatedRequestLeaseLane  \* TRUE = dedicated request_lease lane; FALSE = shared sequential loop

ASSUME /\ Horizon \in Nat \ {0}
       /\ SlowSiblingDuration \in Nat \ {0}
       /\ RepairCadence \in Nat \ {0}
       /\ CloseBound \in Nat \ {0}
       /\ IsolatedRequestLeaseLane \in BOOLEAN

VARIABLES
  now,               \* current wall-clock tick
  reqState,          \* "live" | "expired" | "failed" | "interrupted"
  interruptPending,  \* TRUE if a client recorded an interrupt on the request
  expiredAt,         \* tick when the lease expired (0 while live)
  siblingBusy,       \* TRUE while a slow sibling sweep is executing
  siblingStarted,    \* TRUE once the slow sibling sweep episode began
  siblingEndAt,      \* tick when the active sibling sweep will finish
  nextLeaseSweepAt   \* next tick when the request-lease lane is due

vars == <<now, reqState, interruptPending, expiredAt, siblingBusy,
          siblingStarted, siblingEndAt, nextLeaseSweepAt>>

LeaseSweepDue ==
  /\ now >= nextLeaseSweepAt
  /\ (IsolatedRequestLeaseLane \/ ~siblingBusy)

SiblingFinishDue ==
  /\ siblingBusy
  /\ now >= siblingEndAt

TypeOK ==
  /\ now \in 0..Horizon
  /\ reqState \in {"live", "expired", "failed", "interrupted"}
  /\ interruptPending \in BOOLEAN
  /\ expiredAt \in 0..Horizon
  /\ siblingBusy \in BOOLEAN
  /\ siblingStarted \in BOOLEAN
  /\ siblingEndAt \in 0..(Horizon + SlowSiblingDuration)
  /\ nextLeaseSweepAt \in 0..(Horizon + RepairCadence)

Init ==
  /\ now = 0
  /\ reqState = "live"
  /\ interruptPending \in BOOLEAN
  /\ expiredAt = 0
  /\ siblingBusy = FALSE
  /\ siblingStarted = FALSE
  /\ siblingEndAt = 0
  /\ nextLeaseSweepAt = RepairCadence

StartSlowSiblingSweep ==
  /\ ~siblingBusy
  /\ ~siblingStarted
  /\ siblingBusy' = TRUE
  /\ siblingStarted' = TRUE
  /\ siblingEndAt' = now + SlowSiblingDuration
  /\ UNCHANGED <<now, reqState, interruptPending, expiredAt, nextLeaseSweepAt>>

FinishSlowSiblingSweep ==
  /\ SiblingFinishDue
  /\ siblingBusy' = FALSE
  /\ UNCHANGED <<now, reqState, interruptPending, expiredAt, siblingStarted,
                 siblingEndAt, nextLeaseSweepAt>>

LeaseExpires ==
  /\ reqState = "live"
  /\ siblingBusy
  /\ reqState' = "expired"
  /\ expiredAt' = now
  /\ UNCHANGED <<now, interruptPending, siblingBusy, siblingStarted,
                 siblingEndAt, nextLeaseSweepAt>>

RunRequestLeaseSweep ==
  /\ LeaseSweepDue
  /\ reqState' =
       IF reqState = "expired" THEN
         IF interruptPending THEN "interrupted" ELSE "failed"
       ELSE reqState
  /\ nextLeaseSweepAt' = now + RepairCadence
  /\ UNCHANGED <<now, interruptPending, expiredAt, siblingBusy, siblingStarted,
                 siblingEndAt>>

Tick ==
  /\ now < Horizon
  /\ ~LeaseSweepDue
  /\ ~SiblingFinishDue
  /\ now' = now + 1
  /\ UNCHANGED <<reqState, interruptPending, expiredAt, siblingBusy, siblingStarted,
                 siblingEndAt, nextLeaseSweepAt>>

Done ==
  /\ now = Horizon
  /\ ~LeaseSweepDue
  /\ ~SiblingFinishDue
  /\ UNCHANGED vars

Next ==
  \/ StartSlowSiblingSweep
  \/ FinishSlowSiblingSweep
  \/ LeaseExpires
  \/ RunRequestLeaseSweep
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
  (reqState = "failed" => ~interruptPending)

====
