---- MODULE StoreStallLeaseExpiry ----
\* lean: RequestExecutionLease.renewalAttemptDisposition
\* crates: gents-session, gents-loop, gents-store
\* models: RequestExecutionLease.renewalDue, RequestExecutionLease.renewalRetryDelayMs
\* Multiple concurrent active requests holding execution leases over a shared
\* embedded DefraDB store that experiences a bounded stall (#4916).
\*
\* Each request starts active with deadline = Lease and schedules its renewal
\* poll at `renewalDue = deadline - RenewalInterval` (`Lease \div 2`). When the
\* shared store stalls, renewal attempts return `transient_error`. The renewal
\* loop asks Lean `RequestExecutionLease.renewalAttemptDisposition` what to do:
\*   - while `now < deadline`, a transient error returns `retry_soon` rather
\*     than revoking ownership;
\*   - once `now >= deadline`, or when the store observes `lost`, it returns
\*     `revoke_owner`.
\*
\* `ShortBackoff` compares the fixed bounded short retry backoff (1 tick)
\* against the old `Lease \div 4` error sleep: a stall bounded by
\* `MaxStall + RetryBackoff < RenewalInterval` survives with short backoff,
\* whereas the old `Lease \div 4` sleep overshoots the deadline even after the
\* store recovers, expiring all concurrent leases at once
\* (`MCStoreStallLeaseExpiryLongBackoff`).
\*
\* `FenceOwnership` enforces the generation and live-deadline check at
\* publication and renewal so `SingleWriter` holds unconditionally even when
\* a stall exceeds the renewal margin (`MCStoreStallLeaseExpiryUnfenced`).
EXTENDS Naturals, LeanDecision_RequestExecutionLease

CONSTANTS
  Requests,       \* set of concurrent active requests
  Lease,          \* lease duration in ticks, a multiple of 4
  Horizon,        \* ticks modeled
  MaxStall,       \* longest shared store stall in ticks
  ShortBackoff,   \* TRUE = bounded short retry backoff; FALSE = old Lease \div 4 sleep
  FenceOwnership  \* TRUE = generation + live-deadline fence; FALSE = unfenced

ASSUME /\ Lease \in Nat \ {0}
       /\ Lease % 4 = 0
       /\ Horizon \in Nat
       /\ MaxStall \in Nat \ {0}
       /\ ShortBackoff \in BOOLEAN
       /\ FenceOwnership \in BOOLEAN

RenewalInterval == Lease \div 2
RetryBackoff == IF ShortBackoff THEN 1 ELSE (Lease \div 4)

VARIABLES
  now,          \* wall clock
  stalled,      \* shared store is currently stalled
  stallUsed,    \* the modeled stall episode has started
  stallTicks,   \* ticks elapsed in the current stall
  pc,           \* r -> "active" | "published" | "revoked"
  gen,          \* r -> 1 (owner) | 2 (recovered)
  deadline,     \* r -> execution_lease_expires_at
  nextPoll,     \* r -> next scheduled renewal wake
  renewing,     \* r -> renewal loop is still running
  outcome,      \* r -> "none" | "accepted" | "rejected"
  liveAtAccept  \* r -> ghost: lease was owned and live at acceptance

vars == <<now, stalled, stallUsed, stallTicks, pc, gen, deadline, nextPoll,
          renewing, outcome, liveAtAccept>>

LeaseLive(r) == gen[r] = 1 /\ now < deadline[r]
PollDue(r) == renewing[r] /\ now >= nextPoll[r]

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
  /\ outcome = [r \in Requests |-> "none"]
  /\ liveAtAccept = [r \in Requests |-> FALSE]

StallBegin ==
  /\ ~stalled
  /\ ~stallUsed
  /\ stalled' = TRUE
  /\ stallUsed' = TRUE
  /\ stallTicks' = 0
  /\ UNCHANGED <<now, pc, gen, deadline, nextPoll, renewing, outcome, liveAtAccept>>

StallEnd ==
  /\ stalled
  /\ stalled' = FALSE
  /\ UNCHANGED <<now, stallUsed, stallTicks, pc, gen, deadline, nextPoll,
                 renewing, outcome, liveAtAccept>>

Renew(r) ==
  /\ PollDue(r)
  /\ IF stalled
       THEN LET action == renewalAttemptDisposition("transient_error", now < deadline[r])
            IN IF action = "revoke_owner"
                 THEN /\ renewing' = [renewing EXCEPT ![r] = FALSE]
                      /\ pc' = [pc EXCEPT ![r] = IF pc[r] = "active" THEN "revoked" ELSE pc[r]]
                      /\ UNCHANGED <<deadline, nextPoll>>
                 ELSE /\ nextPoll' = [nextPoll EXCEPT ![r] = now + RetryBackoff]
                      /\ UNCHANGED <<pc, deadline, renewing>>
       ELSE IF FenceOwnership /\ ~LeaseLive(r)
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
  /\ UNCHANGED <<now, stalled, stallUsed, stallTicks, gen, outcome, liveAtAccept>>

Recover(r) ==
  /\ ~stalled
  /\ gen[r] = 1
  /\ now >= deadline[r]
  /\ gen' = [gen EXCEPT ![r] = 2]
  /\ UNCHANGED <<now, stalled, stallUsed, stallTicks, pc, deadline, nextPoll,
                 renewing, outcome, liveAtAccept>>

Publish(r) ==
  /\ ~stalled
  /\ pc[r] = "active"
  /\ pc' = [pc EXCEPT ![r] = "published"]
  /\ outcome' = [outcome EXCEPT ![r] =
       IF gen[r] = 1 /\ (FenceOwnership => now < deadline[r])
         THEN "accepted"
         ELSE "rejected"]
  /\ liveAtAccept' = [liveAtAccept EXCEPT ![r] = LeaseLive(r)]
  /\ UNCHANGED <<now, stalled, stallUsed, stallTicks, gen, deadline, nextPoll, renewing>>

Tick ==
  /\ now < Horizon
  /\ ~(\E r \in Requests : PollDue(r))
  /\ stalled => stallTicks < MaxStall
  /\ now' = now + 1
  /\ stallTicks' = IF stalled THEN stallTicks + 1 ELSE stallTicks
  /\ UNCHANGED <<stalled, stallUsed, pc, gen, deadline, nextPoll, renewing, outcome, liveAtAccept>>

Next ==
  \/ StallBegin
  \/ StallEnd
  \/ \E r \in Requests : Renew(r)
  \/ \E r \in Requests : Recover(r)
  \/ \E r \in Requests : Publish(r)
  \/ Tick

Spec == Init /\ [][Next]_vars

\* Unconditional safety: no producer publication is accepted without a live lease.
SingleWriter ==
  \A r \in Requests : outcome[r] = "accepted" => liveAtAccept[r]

\* Resilience under a bounded store stall (MaxStall < RenewalInterval): every
\* active request keeps its lease live and is never spuriously revoked.
LeasesSurviveBoundedStall ==
  \A r \in Requests : (pc[r] # "revoked") /\ (pc[r] = "active" => LeaseLive(r))

====
