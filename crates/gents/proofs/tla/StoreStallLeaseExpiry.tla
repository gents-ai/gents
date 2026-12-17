---- MODULE StoreStallLeaseExpiry ----
\* lean: RequestExecutionLease.renewalAttemptDisposition
\* crates: gents-session, gents-loop
\* models: RequestExecutionLease.renewalDue, RequestExecutionLease.renewalRetryDelayMs
\* Multiple concurrent active requests holding execution leases over a shared
\* embedded DefraDB store that experiences a bounded stall.
\*
\* Each request starts active with deadline = Lease and schedules its renewal
\* poll at `renewalDue = deadline - RenewalInterval` (`Lease \div 2`). When a
\* renewal poll starts (`StartRenew`), the attempt enters an in-flight state.
\* If the store is stalled at any point during the attempt, the query blocks
\* until either the store unblocks (`FinishRenewSuccess`) or `QueryTimeout`
\* ticks elapse (`FinishRenewTimeout`, returning `transient_error`).
\*
\* On completion or timeout, the renewal loop asks Lean
\* `RequestExecutionLease.renewalAttemptDisposition` what to do:
\*   - while `now < deadline`, a transient error returns `retry_soon` rather
\*     than revoking ownership;
\*   - once `now >= deadline`, or when the store observes `lost`, it returns
\*     `revoke_owner`.
\*
\* Three safeguards are checked independently:
\*   1. `ShortBackoff = TRUE` keeps bounded retry delay (1 tick) so a renewal
\*      that times out after `QueryTimeout` (< `RenewalInterval`) retries and
\*      commits before the deadline; `ShortBackoff = FALSE` models the old
\*      `Lease \div 4` error sleep, which exhausts the remaining margin
\*      (`MCStoreStallLeaseExpiryLongBackoff`).
\*   2. `QueryTimeout < RenewalInterval` ensures a stalled query fails with
\*      margin remaining for the retry; setting `QueryTimeout = RenewalInterval`
\*      holds the in-flight call until the deadline, going straight to
\*      `revoke_owner` (`MCStoreStallLeaseExpiryLongTimeout`).
\*   3. `FenceOwnership = TRUE` enforces the generation and live-deadline check
\*      at publication and renewal so `SingleWriter` holds unconditionally
\*      (`MCStoreStallLeaseExpiryUnfenced`).
EXTENDS Naturals, LeanDecision_RequestExecutionLease

CONSTANTS
  Requests,       \* set of concurrent active requests
  Lease,          \* lease duration in ticks, a multiple of 4
  Horizon,        \* ticks modeled
  MaxStall,       \* longest shared store stall in ticks
  QueryTimeout,   \* in-flight store query timeout in ticks
  ShortBackoff,   \* TRUE = bounded short retry backoff; FALSE = old Lease \div 4 sleep
  FenceOwnership  \* TRUE = generation + live-deadline fence; FALSE = unfenced

ASSUME /\ Lease \in Nat \ {0}
       /\ Lease % 4 = 0
       /\ Horizon \in Nat
       /\ MaxStall \in Nat \ {0}
       /\ QueryTimeout \in Nat \ {0}
       /\ ShortBackoff \in BOOLEAN
       /\ FenceOwnership \in BOOLEAN

RenewalInterval == Lease \div 2
RetryBackoff == IF ShortBackoff THEN 1 ELSE (Lease \div 4)

VARIABLES
  now,            \* wall clock
  stalled,        \* shared store is currently stalled
  stallUsed,      \* the modeled stall episode has started
  stallTicks,     \* ticks elapsed in the current stall
  pc,             \* r -> "active" | "published" | "revoked"
  gen,            \* r -> 1 (owner) | 2 (recovered)
  deadline,       \* r -> execution_lease_expires_at
  nextPoll,       \* r -> next scheduled renewal wake
  renewing,       \* r -> renewal loop is still running
  inFlight,       \* r -> renewal query is currently in flight
  attemptStart,   \* r -> tick when the current in-flight attempt started
  attemptStalled, \* r -> current in-flight attempt encountered the store stall
  outcome,        \* r -> "none" | "accepted" | "rejected"
  liveAtAccept    \* r -> ghost: lease was owned and live at acceptance

vars == <<now, stalled, stallUsed, stallTicks, pc, gen, deadline, nextPoll,
          renewing, inFlight, attemptStart, attemptStalled, outcome, liveAtAccept>>

LeaseLive(r) == gen[r] = 1 /\ now < deadline[r]
PollDue(r) == renewing[r] /\ ~inFlight[r] /\ now >= nextPoll[r]
TimeoutDue(r) == inFlight[r] /\ attemptStalled[r] /\ (now - attemptStart[r] >= QueryTimeout)
UnblockedReady(r) == inFlight[r] /\ ~stalled /\ ~attemptStalled[r]

TypeOK ==
  /\ now \in 0..Horizon
  /\ stalled \in BOOLEAN
  /\ stallUsed \in BOOLEAN
  /\ stallTicks \in 0..MaxStall
  /\ pc \in [Requests -> {"active", "published", "revoked"}]
  /\ gen \in [Requests -> 1..2]
  /\ deadline \in [Requests -> 0..(Horizon + Lease)]
  /\ nextPoll \in [Requests -> 0..(Horizon + Lease)]
  /\ renewing \in [Requests -> BOOLEAN]
  /\ inFlight \in [Requests -> BOOLEAN]
  /\ attemptStart \in [Requests -> 0..Horizon]
  /\ attemptStalled \in [Requests -> BOOLEAN]
  /\ outcome \in [Requests -> {"none", "accepted", "rejected"}]
  /\ liveAtAccept \in [Requests -> BOOLEAN]

Init ==
  /\ now = 0
  /\ stalled = FALSE
  /\ stallUsed = FALSE
  /\ stallTicks = 0
  /\ pc = [r \in Requests |-> "active"]
  /\ gen = [r \in Requests |-> 1]
  /\ deadline = [r \in Requests |-> Lease]
  /\ nextPoll = [r \in Requests |-> Lease - RenewalInterval]
  /\ renewing = [r \in Requests |-> TRUE]
  /\ inFlight = [r \in Requests |-> FALSE]
  /\ attemptStart = [r \in Requests |-> 0]
  /\ attemptStalled = [r \in Requests |-> FALSE]
  /\ outcome = [r \in Requests |-> "none"]
  /\ liveAtAccept = [r \in Requests |-> FALSE]

StallBegin ==
  /\ ~stalled
  /\ ~stallUsed
  /\ stalled' = TRUE
  /\ stallUsed' = TRUE
  /\ stallTicks' = 0
  /\ attemptStalled' = [r \in Requests |-> attemptStalled[r] \/ inFlight[r]]
  /\ UNCHANGED <<now, pc, gen, deadline, nextPoll, renewing, inFlight,
                 attemptStart, outcome, liveAtAccept>>

StallEnd ==
  /\ stalled
  /\ stalled' = FALSE
  /\ UNCHANGED <<now, stallUsed, stallTicks, pc, gen, deadline, nextPoll,
                 renewing, inFlight, attemptStart, attemptStalled, outcome, liveAtAccept>>

StartRenew(r) ==
  /\ PollDue(r)
  /\ inFlight' = [inFlight EXCEPT ![r] = TRUE]
  /\ attemptStart' = [attemptStart EXCEPT ![r] = now]
  /\ attemptStalled' = [attemptStalled EXCEPT ![r] = stalled]
  /\ UNCHANGED <<now, stalled, stallUsed, stallTicks, pc, gen, deadline, nextPoll,
                 renewing, outcome, liveAtAccept>>

FinishRenewTimeout(r) ==
  /\ TimeoutDue(r)
  /\ inFlight' = [inFlight EXCEPT ![r] = FALSE]
  /\ attemptStalled' = [attemptStalled EXCEPT ![r] = FALSE]
  /\ LET action == renewalAttemptDisposition("transient_error", now < deadline[r])
     IN IF action = "revoke_owner"
          THEN /\ renewing' = [renewing EXCEPT ![r] = FALSE]
               /\ pc' = [pc EXCEPT ![r] = IF pc[r] = "active" THEN "revoked" ELSE pc[r]]
               /\ UNCHANGED <<deadline, nextPoll>>
          ELSE /\ nextPoll' = [nextPoll EXCEPT ![r] = now + RetryBackoff]
               /\ UNCHANGED <<pc, deadline, renewing>>
  /\ UNCHANGED <<now, stalled, stallUsed, stallTicks, gen, attemptStart,
                 outcome, liveAtAccept>>

FinishRenewSuccess(r) ==
  /\ inFlight[r]
  /\ ~stalled
  /\ inFlight' = [inFlight EXCEPT ![r] = FALSE]
  /\ attemptStalled' = [attemptStalled EXCEPT ![r] = FALSE]
  /\ IF FenceOwnership /\ ~LeaseLive(r)
       THEN LET action == renewalAttemptDisposition("lost", now < deadline[r])
            IN /\ action = "revoke_owner"
               /\ renewing' = [renewing EXCEPT ![r] = FALSE]
               /\ pc' = [pc EXCEPT ![r] = IF pc[r] = "active" THEN "revoked" ELSE pc[r]]
               /\ UNCHANGED <<deadline, nextPoll>>
       ELSE IF now + RenewalInterval >= deadline[r]
              THEN LET action == renewalAttemptDisposition("committed", TRUE)
                       newDeadline == now + Lease
                   IN /\ action = "wait_until_due"
                      /\ deadline' = [deadline EXCEPT ![r] = newDeadline]
                      /\ nextPoll' = [nextPoll EXCEPT ![r] = newDeadline - RenewalInterval]
                      /\ UNCHANGED <<pc, renewing>>
              ELSE LET action == renewalAttemptDisposition("skipped", now < deadline[r])
                   IN IF action = "revoke_owner"
                        THEN /\ renewing' = [renewing EXCEPT ![r] = FALSE]
                             /\ pc' = [pc EXCEPT ![r] = IF pc[r] = "active" THEN "revoked" ELSE pc[r]]
                             /\ UNCHANGED <<deadline, nextPoll>>
                        ELSE /\ nextPoll' = [nextPoll EXCEPT ![r] = deadline[r] - RenewalInterval]
                             /\ UNCHANGED <<pc, deadline, renewing>>
  /\ UNCHANGED <<now, stalled, stallUsed, stallTicks, gen, attemptStart,
                 outcome, liveAtAccept>>

Recover(r) ==
  /\ ~stalled
  /\ gen[r] = 1
  /\ now >= deadline[r]
  /\ gen' = [gen EXCEPT ![r] = 2]
  /\ UNCHANGED <<now, stalled, stallUsed, stallTicks, pc, deadline, nextPoll,
                 renewing, inFlight, attemptStart, attemptStalled, outcome, liveAtAccept>>

Publish(r) ==
  /\ ~stalled
  /\ pc[r] = "active"
  /\ pc' = [pc EXCEPT ![r] = "published"]
  /\ outcome' = [outcome EXCEPT ![r] =
       IF gen[r] = 1 /\ (FenceOwnership => now < deadline[r])
         THEN "accepted"
         ELSE "rejected"]
  /\ liveAtAccept' = [liveAtAccept EXCEPT ![r] = LeaseLive(r)]
  /\ UNCHANGED <<now, stalled, stallUsed, stallTicks, gen, deadline, nextPoll,
                 renewing, inFlight, attemptStart, attemptStalled>>

Tick ==
  /\ now < Horizon
  /\ ~(\E r \in Requests : PollDue(r))
  /\ ~(\E r \in Requests : TimeoutDue(r))
  /\ ~(\E r \in Requests : UnblockedReady(r))
  /\ stalled => stallTicks < MaxStall
  /\ now' = now + 1
  /\ stallTicks' = IF stalled THEN stallTicks + 1 ELSE stallTicks
  /\ UNCHANGED <<stalled, stallUsed, pc, gen, deadline, nextPoll, renewing,
                 inFlight, attemptStart, attemptStalled, outcome, liveAtAccept>>

Next ==
  \/ StallBegin
  \/ StallEnd
  \/ \E r \in Requests : StartRenew(r)
  \/ \E r \in Requests : FinishRenewTimeout(r)
  \/ \E r \in Requests : FinishRenewSuccess(r)
  \/ \E r \in Requests : Recover(r)
  \/ \E r \in Requests : Publish(r)
  \/ Tick

Spec == Init /\ [][Next]_vars

\* Unconditional safety: no producer publication is accepted without a live lease.
SingleWriter ==
  \A r \in Requests : outcome[r] = "accepted" => liveAtAccept[r]

\* Resilience under a bounded store stall: every active request keeps its lease
\* live and is never spuriously revoked.
LeasesSurviveBoundedStall ==
  \A r \in Requests : (pc[r] # "revoked") /\ (pc[r] = "active" => LeaseLive(r))

====
