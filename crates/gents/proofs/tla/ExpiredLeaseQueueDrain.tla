---- MODULE ExpiredLeaseQueueDrain ----
\* lean: Triggers.Durable.sessionFollowupAllowed
\* crates: gents-session, gents
\* models: RequestExecutionLease.step?
\* An active request A on a session expires its execution lease while a pending
\* follow-up B (and an optional `--continue` message C) wait behind it (#4897).
\*
\* Recovery transitions A to `failed` (`execution lease expired`) and must
\* release A's active workspace writer binding (`ReleaseWriterBinding`) in the
\* same transaction. When the watcher observes the session leave its blocked
\* set, it clears any stale cooldown mark on B (`ReleaseSessionCooldown`) so
\* pending follow-ups are immediately claimed without waiting out a cooldown or
\* stranding behind a leaked binding.
EXTENDS Naturals, LeanDecision_Triggers_Durable

CONSTANTS
  ReleaseWriterBinding,   \* TRUE = recovery releases A's writer binding
  ReleaseSessionCooldown  \* TRUE = unblocking a session clears its stale cooldown marks

ASSUME /\ ReleaseWriterBinding \in BOOLEAN
       /\ ReleaseSessionCooldown \in BOOLEAN

VARIABLES
  stateA,             \* "processing" | "failed"
  leaseExpired,       \* A's execution lease deadline passed
  writerBinding,      \* "A" | "none" | "B"
  stateB,             \* "none" | "pending" | "claimed"
  stateC,             \* "none" | "pending" (optional --continue follow-up)
  cooldownB,          \* B holds a stale watcher cooldown mark from a race while blocked
  sessionBlockedSeen  \* watcher previously observed A blocking the session

vars == <<stateA, leaseExpired, writerBinding, stateB, stateC, cooldownB,
          sessionBlockedSeen>>

TypeOK ==
  /\ stateA \in {"processing", "failed"}
  /\ leaseExpired \in BOOLEAN
  /\ writerBinding \in {"A", "none", "B"}
  /\ stateB \in {"none", "pending", "claimed"}
  /\ stateC \in {"none", "pending"}
  /\ cooldownB \in BOOLEAN
  /\ sessionBlockedSeen \in BOOLEAN

Init ==
  /\ stateA = "processing"
  /\ leaseExpired = FALSE
  /\ writerBinding = "A"
  /\ stateB = "none"
  /\ stateC = "none"
  /\ cooldownB = FALSE
  /\ sessionBlockedSeen = FALSE

\* Follow-up B arrives on the session before or after A's lease expires.
AdmitB ==
  /\ stateB = "none"
  /\ stateB' = "pending"
  /\ UNCHANGED <<stateA, leaseExpired, writerBinding, stateC, cooldownB,
                 sessionBlockedSeen>>

\* Optional `--continue` follow-up C arrives behind B.
AdmitContinueC ==
  /\ stateB = "pending"
  /\ stateC = "none"
  /\ stateC' = "pending"
  /\ UNCHANGED <<stateA, leaseExpired, writerBinding, stateB, cooldownB,
                 sessionBlockedSeen>>

\* While A is live, a concurrent watcher scan may observe the session blocked
\* and leave B with a cooldown mark from a `Queued` claim race.
RaceOfferBWhileBlocked ==
  /\ stateA = "processing"
  /\ stateB = "pending"
  /\ ~cooldownB
  /\ cooldownB' = TRUE
  /\ sessionBlockedSeen' = TRUE
  /\ UNCHANGED <<stateA, leaseExpired, writerBinding, stateB, stateC>>

\* A's execution lease expires.
ExpireLeaseA ==
  /\ stateA = "processing"
  /\ ~leaseExpired
  /\ leaseExpired' = TRUE
  /\ UNCHANGED <<stateA, writerBinding, stateB, stateC, cooldownB,
                 sessionBlockedSeen>>

\* Expired-lease recovery transitions A to `failed` and releases A's writer binding.
RecoverExpiredA ==
  /\ stateA = "processing"
  /\ leaseExpired
  /\ stateA' = "failed"
  /\ writerBinding' = IF ReleaseWriterBinding THEN "none" ELSE writerBinding
  /\ UNCHANGED <<leaseExpired, stateB, stateC, cooldownB, sessionBlockedSeen>>

\* Watcher observes the session leave its blocked set and clears stale cooldowns.
WatcherClearUnblockedCooldown ==
  /\ stateA = "failed"
  /\ sessionBlockedSeen
  /\ ReleaseSessionCooldown
  /\ cooldownB' = FALSE
  /\ sessionBlockedSeen' = FALSE
  /\ UNCHANGED <<stateA, leaseExpired, writerBinding, stateB, stateC>>

\* Claim B once A is terminal (`sessionFollowupAllowed`), writer binding is free,
\* and B is not suppressed by a stale cooldown mark.
ClaimB ==
  /\ stateB = "pending"
  /\ sessionFollowupAllowed(stateA)
  /\ writerBinding = "none"
  /\ ~cooldownB
  /\ stateB' = "claimed"
  /\ writerBinding' = "B"
  /\ UNCHANGED <<stateA, leaseExpired, stateC, cooldownB, sessionBlockedSeen>>

Next ==
  \/ AdmitB
  \/ AdmitContinueC
  \/ RaceOfferBWhileBlocked
  \/ ExpireLeaseA
  \/ RecoverExpiredA
  \/ WatcherClearUnblockedCooldown
  \/ ClaimB

Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ WF_vars(AdmitB)
  /\ WF_vars(ExpireLeaseA)
  /\ WF_vars(RecoverExpiredA)
  /\ WF_vars(WatcherClearUnblockedCooldown)
  /\ WF_vars(ClaimB)

\* B is never claimed while A is still live or still owns the workspace binding.
ExclusiveWriter ==
  (stateB = "claimed") => (stateA = "failed" /\ writerBinding = "B")

\* Pending follow-up B is always eventually claimed after A's lease expires.
PendingDrainsAfterExpiry ==
  <>(stateB = "claimed")

====
