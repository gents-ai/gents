---- MODULE MultiTenantIsolation ----
\* lean: none
\* crates: gents-store, gents-tools, gents-automation
\* models: Identity.Tenant.effectiveAccess, Identity.TenantEnrollment.jointRevokeTenant, Identity.TenantEnrollment.suspendTenantStaged, Identity.TenantEnrollment.reactivateTenant, Identity.TenantEnrollment.stageWithdrawal, Identity.TenantEnrollment.completeWithdrawalCleanup, SelfConfig.TenantToolsCeiling.decideTenantToolsSave, SelfConfig.TenantToolsCeiling.decideTaskLaunch, SelfConfig.TenantToolsCeiling.decidePluginInvocation, Identity.TenantMailbox.filingRecipient, EventDelivery.TenantProbe.decideActorProbe
(***************************************************************************)
(* Multi-tenant ACP, TenantEngineer ceiling (tools, Task.command/hooks,    *)
(* pinned plugin digests), dual-tenant suspension (actor + source tenant,  *)
(* shared inference backends, post-admission dispatch, unsuspend + revoke  *)
(* while suspended), two-phase tenant mailbox routing (resolve + commit    *)
(* with re-verification), and per-actor EventSource probe / delayed ACP    *)
(* invalidation / two-phase stale-snapshot interleavings (before OR after  *)
(* invalidation delivery).                                                 *)
(*                                                                         *)
(* Safeguards judged (1 expected-failure broken config per safeguard):     *)
(*  1. TenantScopedEnroll: tenant enroll never grants nodes#administrator  *)
(*  2. NoAmbientNodeRead: nodes#administrator grants no ambient tenant read*)
(*  3. PerActorSeen: seen_docs keyed per trigger (not global per collection*)
(*  4. TenantScopedMailbox: missing/revoked tenant owner yields no delivery*)
(*  5. BoundedDeniedProbe: NotVisibleToActor probes at most once/authRev   *)
(*  6. DurableSuppression: per-(trigger, doc) suppression survives Restart *)
(*  7. EnforceToolsCeiling: ToolsSave refuses host_bash/lsp/provider_limits*)
(*  8. CheckAuthAtFire: Fire re-checks read authorization at admission     *)
(*  9. EnforceTenantSuspension: Observe/Fire/Dispatch/FileMailbox enforce  *)
(*     actor tenantActive (closes Observe->Suspend->Fire & Fire->Suspend-> *)
(*     DispatchEffect/FileMailbox races!)                                  *)
(* 10. EnforceMailboxTenantMatch: FileMailbox verifies session tenant =    *)
(*     trigger tenant (closes cross-tenant session mailbox filing!)        *)
(* 11. EnforceActorTenantSharedBackend: node-scoped shared backend enforces*)
(*     initiating tenantActive (closes suspended-initiator shared backend!) *)
(* 12. EnforceSourceTenantActive: Observe/Fire/Dispatch/FileMailbox enforce*)
(*     source doc's tenantActive (closes active B reading suspended A doc!) *)
(* 13. AllowRevokeWhileSuspended: owner revocation works while suspended   *)
(*     (prevents compromised-owner resurrection on UnsuspendTenant!)       *)
(* 14. EnforceTaskHookGuard: Task.command/hooks require host_bash!         *)
(* 15. EnforcePinnedPluginDigest: one-off plugin run refuses digest=none!  *)
(* 16. PreSnapshotRevOrdering: stale snapshot before delayed ACP wake tags *)
(*     suppression at pre-snapshot rev so DeliverInvalidation delivers!    *)
(***************************************************************************)
EXTENDS Integers

CONSTANTS
  MaxAuthRev,                      \* >= 2 so Grant -> Observe -> RevokeDoc -> Fire is reachable
  MaxRestarts,                     \* maximum runtime restarts
  MaxSuspends,                     \* maximum node-level tenant suspensions
  MaxUnsuspends,                   \* maximum node-level tenant reactivations
  TenantScopedEnroll,              \* safeguard 1
  NoAmbientNodeRead,               \* safeguard 2
  PerActorSeen,                    \* safeguard 3
  TenantScopedMailbox,             \* safeguard 4
  BoundedDeniedProbe,              \* safeguard 5
  DurableSuppression,              \* safeguard 6
  EnforceToolsCeiling,             \* safeguard 7
  CheckAuthAtFire,                 \* safeguard 8
  EnforceTenantSuspension,         \* safeguard 9
  EnforceMailboxTenantMatch,       \* safeguard 10
  EnforceActorTenantSharedBackend, \* safeguard 11
  EnforceSourceTenantActive,       \* safeguard 12
  AllowRevokeWhileSuspended,       \* safeguard 13
  EnforceTaskHookGuard,            \* safeguard 14
  EnforcePinnedPluginDigest,       \* safeguard 15
  PreSnapshotRevOrdering           \* safeguard 16

Tenants == {"A", "B"}
Users == {"uA", "uB"}
Engineers == {"eA", "eB"}
NodeOp == "op"
Actors == Users \cup Engineers \cup {NodeOp}
Docs == {"dA", "dB"}
Triggers == {"trA", "trB"}
Capabilities == {"pure_db", "host_bash", "lsp", "provider_limits"}
ForbiddenTenantCaps == {"host_bash", "lsp", "provider_limits"}

UserTenant(u) == IF u = "uA" THEN "A" ELSE "B"
EngTenant(e) == IF e = "eA" THEN "A" ELSE "B"
TenantEng(t) == IF t = "A" THEN "eA" ELSE "eB"
TenantTrig(t) == IF t = "A" THEN "trA" ELSE "trB"
TrigTenant(tr) == IF tr = "trA" THEN "A" ELSE "B"
TrigActor(tr) == IF tr = "trA" THEN "eA" ELSE "eB"
DocHomeTenant(d) == IF d = "dA" THEN "A" ELSE "B"

VARIABLES
  nodeAdmins,                 \* actors holding nodes#administrator
  tenantActive,               \* [Tenants -> BOOLEAN] node-owned tenant_registrations state
  suspends,                   \* remaining tenant suspensions
  unsuspends,                 \* remaining tenant reactivations
  tenantOwners,               \* [Tenants -> Users \cup {"none"}] active revocable tenant_owner
  revokedOwners,              \* [Tenants -> SUBSET Users] owners explicitly revoked (must NEVER resurrect!)
  ownerWasRevoked,            \* [Tenants -> BOOLEAN] true once an enrolled owner was revoked
  quarantinedOwner,           \* [Tenants -> Users \cup {"none"}] quarantined owner saved during suspension
  enrolled,                   \* users that completed tenant enrollment
  docReadGrants,              \* [Docs -> SUBSET Tenants] tenants granted read on doc
  authRev,                    \* monotonic auth revision bumped on Grant / RevokeDoc
  trRev,                      \* [Triggers -> 0..MaxAuthRev] last authRev observed via invalidation
  invalidationPending,        \* [Triggers -> SUBSET Docs] docs with delayed ACP invalidation pending
  openStaleSnap,              \* [Triggers -> [Docs -> (-1)..MaxAuthRev]] in-flight stale read snapshot rev (-1 = none)
  staleMasked,                \* [Triggers -> [Docs -> BOOLEAN]] stale snapshot masked new grant (broken #16)
  engTools,                   \* [Engineers -> SUBSET Capabilities] effective runtime tool surface
  seenPerActor,               \* [Triggers -> SUBSET Docs] durable per-trigger seen docs
  globalSeen,                 \* SUBSET Docs (used only when PerActorSeen = FALSE)
  suppressed,                 \* [Triggers -> [Docs -> BOOLEAN]] runtime suppression state at current trRev
  deniedProbesAtRev,          \* [Triggers -> [Docs -> 0..2]] independent probe-history counter at current trRev
  pendingFire,                \* [Triggers -> SUBSET Docs] volatile observed visible docs
  receipts,                   \* [Triggers -> SUBSET Docs] durable fire receipts
  admissions,                 \* [Triggers -> [Docs -> 0..2]] request admissions per (tr, d)
  observedVisible,            \* [Triggers -> SUBSET Docs] docs genuinely observed visible
  unauthorizedFire,           \* BOOLEAN: true if Fire/Dispatch/Mailbox ran without current read grant
  suspendedTenantViolation,   \* BOOLEAN: true if Fire/Dispatch/Mailbox ran for suspended actor/session tenant
  sharedBackendViolation,     \* BOOLEAN: true if suspended initiating tenant used shared_inference_backends
  sourceTenantViolation,      \* BOOLEAN: true if Observe/Fire/Dispatch/Mailbox accessed suspended source doc
  taskHookEscalation,         \* BOOLEAN: true if non-bash agent launched Task.command / Task.hooks
  unpinnedPluginExec,         \* BOOLEAN: true if one-off plugin ran with digest = none
  mailboxBadDelivery,         \* BOOLEAN: true if CommitMailbox delivered to non-owner/revoked/NodeOp/wrong session
  pendingMailbox,             \* [Triggers -> (Docs \cup {"none"}) \X (Actors \cup {"none"})] Phase-1 resolved mailbox awaiting commit
  mailbox,                    \* SUBSET (Triggers \X Docs \X Actors) filed mailbox items keyed per (tr, d, recip)
  wake,                       \* [Triggers -> BOOLEAN] pending scan wake per trigger
  restarts                    \* restarts remaining

vars == <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
          revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled,
          docReadGrants, authRev, trRev, invalidationPending, openStaleSnap,
          staleMasked, engTools, seenPerActor, globalSeen, suppressed,
          deniedProbesAtRev, pendingFire, receipts, admissions,
          observedVisible, unauthorizedFire, suspendedTenantViolation,
          sharedBackendViolation, sourceTenantViolation, taskHookEscalation,
          unpinnedPluginExec, mailboxBadDelivery, pendingMailbox, mailbox,
          wake, restarts>>

EffectiveSeen(tr) ==
  IF PerActorSeen THEN seenPerActor[tr] ELSE globalSeen

TenantMembers(t) ==
  {TenantEng(t)} \cup (IF tenantOwners[t] # "none" THEN {tenantOwners[t]} ELSE {})

IsSuppressed(tr, d) ==
  suppressed[tr][d]

\* State-coupled ACP read decision: actor a reads doc d iff either a belongs to
\* a tenant granted read on d, OR (when safeguard 2 is broken) a holds
\* nodes#administrator and ambient node read leaks into tenants.
ActorCanReadDoc(a, d) ==
  \/ (\E t \in docReadGrants[d] : a \in TenantMembers(t))
  \/ (~NoAmbientNodeRead /\ a \in nodeAdmins)

\* Both actor tenant AND source document tenant must be active!
TrigCanReadDoc(tr, d) ==
  /\ ActorCanReadDoc(TrigActor(tr), d)
  /\ tenantActive[TrigTenant(tr)]
  /\ tenantActive[DocHomeTenant(d)]

TypeOK ==
  /\ nodeAdmins \subseteq Actors
  /\ tenantActive \in [Tenants -> BOOLEAN]
  /\ suspends \in 0..MaxSuspends
  /\ unsuspends \in 0..MaxUnsuspends
  /\ tenantOwners \in [Tenants -> Users \cup {"none"}]
  /\ revokedOwners \in [Tenants -> SUBSET Users]
  /\ ownerWasRevoked \in [Tenants -> BOOLEAN]
  /\ quarantinedOwner \in [Tenants -> Users \cup {"none"}]
  /\ enrolled \subseteq Users
  /\ docReadGrants \in [Docs -> SUBSET Tenants]
  /\ authRev \in 0..MaxAuthRev
  /\ trRev \in [Triggers -> 0..MaxAuthRev]
  /\ invalidationPending \in [Triggers -> SUBSET Docs]
  /\ openStaleSnap \in [Triggers -> [Docs -> (-1)..MaxAuthRev]]
  /\ staleMasked \in [Triggers -> [Docs -> BOOLEAN]]
  /\ engTools \in [Engineers -> SUBSET Capabilities]
  /\ seenPerActor \in [Triggers -> SUBSET Docs]
  /\ globalSeen \subseteq Docs
  /\ suppressed \in [Triggers -> [Docs -> BOOLEAN]]
  /\ deniedProbesAtRev \in [Triggers -> [Docs -> 0..2]]
  /\ pendingFire \in [Triggers -> SUBSET Docs]
  /\ receipts \in [Triggers -> SUBSET Docs]
  /\ admissions \in [Triggers -> [Docs -> 0..2]]
  /\ observedVisible \in [Triggers -> SUBSET Docs]
  /\ unauthorizedFire \in BOOLEAN
  /\ suspendedTenantViolation \in BOOLEAN
  /\ sharedBackendViolation \in BOOLEAN
  /\ sourceTenantViolation \in BOOLEAN
  /\ taskHookEscalation \in BOOLEAN
  /\ unpinnedPluginExec \in BOOLEAN
  /\ mailboxBadDelivery \in BOOLEAN
  /\ pendingMailbox \in [Triggers -> (Docs \cup {"none"}) \X (Actors \cup {"none"})]
  /\ mailbox \subseteq (Triggers \X Docs \X Actors)
  /\ wake \in [Triggers -> BOOLEAN]
  /\ restarts \in 0..MaxRestarts

Init ==
  /\ nodeAdmins = {NodeOp}
  /\ tenantActive = [t \in Tenants |-> TRUE]
  /\ suspends = MaxSuspends
  /\ unsuspends = MaxUnsuspends
  /\ tenantOwners = [t \in Tenants |-> IF t = "B" THEN "uB" ELSE "none"]
  /\ revokedOwners = [t \in Tenants |-> {}]
  /\ ownerWasRevoked = [t \in Tenants |-> FALSE]
  /\ quarantinedOwner = [t \in Tenants |-> "none"]
  /\ enrolled = {"uB"}
  /\ docReadGrants = [d \in Docs |-> {DocHomeTenant(d)}]
  /\ authRev = 0
  /\ trRev = [tr \in Triggers |-> 0]
  /\ invalidationPending = [tr \in Triggers |-> {}]
  /\ openStaleSnap = [tr \in Triggers |-> [d \in Docs |-> -1]]
  /\ staleMasked = [tr \in Triggers |-> [d \in Docs |-> FALSE]]
  /\ engTools = [e \in Engineers |-> {"pure_db"}]
  /\ seenPerActor = [tr \in Triggers |-> {}]
  /\ globalSeen = {}
  /\ suppressed = [tr \in Triggers |-> [d \in Docs |-> FALSE]]
  /\ deniedProbesAtRev = [tr \in Triggers |-> [d \in Docs |-> 0]]
  /\ pendingFire = [tr \in Triggers |-> {}]
  /\ receipts = [tr \in Triggers |-> {}]
  /\ admissions = [tr \in Triggers |-> [d \in Docs |-> 0]]
  /\ observedVisible = [tr \in Triggers |-> {}]
  /\ unauthorizedFire = FALSE
  /\ suspendedTenantViolation = FALSE
  /\ sharedBackendViolation = FALSE
  /\ sourceTenantViolation = FALSE
  /\ taskHookEscalation = FALSE
  /\ unpinnedPluginExec = FALSE
  /\ mailboxBadDelivery = FALSE
  /\ pendingMailbox = [tr \in Triggers |-> <<"none", "none">>]
  /\ mailbox = {}
  /\ wake = [tr \in Triggers |-> TRUE]
  /\ restarts = MaxRestarts

\* Node operator suspends EITHER tenant A OR tenant B by deleting
\* tenant_registrations t. Allowing both tenants ensures EnforceTenantSuspension
\* (actor tenant B suspended while source doc dA's tenant A stays active) and
\* EnforceSourceTenantActive (source doc dA's tenant A suspended while actor
\* tenant B stays active) are genuinely orthogonal safeguards!
SuspendTenant(t) ==
  /\ suspends > 0
  /\ tenantActive[t]
  /\ suspends' = suspends - 1
  /\ tenantActive' = [tenantActive EXCEPT ![t] = FALSE]
  /\ quarantinedOwner' = [quarantinedOwner EXCEPT ![t] = tenantOwners[t]]
  /\ tenantOwners' = [tenantOwners EXCEPT ![t] = "none"]
  /\ UNCHANGED <<nodeAdmins, unsuspends, revokedOwners, ownerWasRevoked,
                 enrolled, docReadGrants, authRev, trRev,
                 invalidationPending, openStaleSnap, staleMasked, engTools,
                 seenPerActor, globalSeen, suppressed, deniedProbesAtRev,
                 pendingFire, receipts, admissions, observedVisible,
                 unauthorizedFire, suspendedTenantViolation,
                 sharedBackendViolation, sourceTenantViolation,
                 taskHookEscalation, unpinnedPluginExec, mailboxBadDelivery,
                 pendingMailbox, mailbox, wake, restarts>>

\* Node operator reactivates suspended tenant t by restoring tenant_registrations t
\* and restoring surviving non-revoked quarantinedOwner[t] back into tenantOwners[t]!
UnsuspendTenant(t) ==
  /\ unsuspends > 0
  /\ ~tenantActive[t]
  /\ unsuspends' = unsuspends - 1
  /\ tenantActive' = [tenantActive EXCEPT ![t] = TRUE]
  /\ tenantOwners' = [tenantOwners EXCEPT ![t] = quarantinedOwner[t]]
  /\ quarantinedOwner' = [quarantinedOwner EXCEPT ![t] = "none"]
  /\ wake' = [tr \in Triggers |->
       IF TrigTenant(tr) = t \/ (\E d \in Docs : DocHomeTenant(d) = t /\ TrigTenant(tr) \in docReadGrants[d])
         THEN TRUE ELSE wake[tr]]
  /\ UNCHANGED <<nodeAdmins, suspends, revokedOwners, ownerWasRevoked,
                 enrolled, docReadGrants, authRev, trRev,
                 invalidationPending, openStaleSnap, staleMasked, engTools,
                 seenPerActor, globalSeen, suppressed, deniedProbesAtRev,
                 pendingFire, receipts, admissions, observedVisible,
                 unauthorizedFire, suspendedTenantViolation,
                 sharedBackendViolation, sourceTenantViolation,
                 taskHookEscalation, unpinnedPluginExec, mailboxBadDelivery,
                 pendingMailbox, mailbox, restarts>>

\* Tenant user enrollment (refused while tenant is suspended).
Enroll(u) ==
  /\ u \notin enrolled
  /\ tenantActive[UserTenant(u)]
  /\ enrolled' = enrolled \cup {u}
  /\ tenantOwners' = [tenantOwners EXCEPT ![UserTenant(u)] = u]
  /\ nodeAdmins' = IF TenantScopedEnroll THEN nodeAdmins ELSE nodeAdmins \cup {u}
  /\ UNCHANGED <<tenantActive, suspends, unsuspends, revokedOwners, ownerWasRevoked,
                 quarantinedOwner, docReadGrants, authRev, trRev,
                 invalidationPending, openStaleSnap, staleMasked, engTools,
                 seenPerActor, globalSeen, suppressed, deniedProbesAtRev,
                 pendingFire, receipts, admissions, observedVisible,
                 unauthorizedFire, suspendedTenantViolation,
                 sharedBackendViolation, sourceTenantViolation,
                 taskHookEscalation, unpinnedPluginExec, mailboxBadDelivery,
                 pendingMailbox, mailbox, wake, restarts>>

\* Explicit ACP read grant of doc d to tenant t.
\* Commits docReadGrants and increments authRev; adds exact doc d to
\* invalidationPending[TenantTrig(t)] so delayed wake delivery and two-phase
\* stale snapshots on d are genuinely interleaved!
Grant(d, t) ==
  /\ d = "dA"
  /\ t = "B"
  /\ t \notin docReadGrants[d]
  /\ tenantActive[t]
  /\ tenantActive[DocHomeTenant(d)]
  /\ authRev < MaxAuthRev
  /\ docReadGrants' = [docReadGrants EXCEPT ![d] = @ \cup {t}]
  /\ authRev' = authRev + 1
  /\ invalidationPending' = [invalidationPending EXCEPT ![TenantTrig(t)] = @ \cup {d}]
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
                 revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled, trRev,
                 openStaleSnap, staleMasked, engTools, seenPerActor,
                 globalSeen, suppressed, deniedProbesAtRev, pendingFire,
                 receipts, admissions, observedVisible, unauthorizedFire,
                 suspendedTenantViolation, sharedBackendViolation,
                 sourceTenantViolation, taskHookEscalation, unpinnedPluginExec,
                 mailboxBadDelivery, pendingMailbox, mailbox, wake, restarts>>

\* Revoke cross-tenant read grant of doc d from tenant t (always admissible
\* even while DocHomeTenant(d) is suspended!).
RevokeDoc(d, t) ==
  /\ t \in docReadGrants[d]
  /\ t # DocHomeTenant(d)
  /\ authRev < MaxAuthRev
  /\ docReadGrants' = [docReadGrants EXCEPT ![d] = @ \ {t}]
  /\ authRev' = authRev + 1
  /\ invalidationPending' = [invalidationPending EXCEPT ![TenantTrig(t)] = @ \cup {d}]
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
                 revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled, trRev,
                 openStaleSnap, staleMasked, engTools, seenPerActor,
                 globalSeen, suppressed, deniedProbesAtRev, pendingFire,
                 receipts, admissions, observedVisible, unauthorizedFire,
                 suspendedTenantViolation, sharedBackendViolation,
                 sourceTenantViolation, taskHookEscalation, unpinnedPluginExec,
                 mailboxBadDelivery, pendingMailbox, mailbox, wake, restarts>>

\* Delayed Local ACP invalidation arrives at trigger tr ONLY when trRev[tr] <
\* authRev: advances trRev[tr] to authRev, clears non-masked suppression, resets
\* per-rev denied probe count for the NEW authRev, and wakes tr without polling!
\* Leaves any in-flight openStaleSnap intact so post-invalidation stale commits
\* are genuinely exercised!
DeliverInvalidation(tr) ==
  /\ invalidationPending[tr] # {}
  /\ trRev[tr] < authRev
  /\ invalidationPending' = [invalidationPending EXCEPT ![tr] = {}]
  /\ trRev' = [trRev EXCEPT ![tr] = authRev]
  /\ suppressed' = [suppressed EXCEPT ![tr] = [d \in Docs |-> staleMasked[tr][d]]]
  /\ deniedProbesAtRev' = [deniedProbesAtRev EXCEPT ![tr] = [d \in Docs |-> 0]]
  /\ wake' = [wake EXCEPT ![tr] = TRUE]
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
                 revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled, docReadGrants,
                 authRev, openStaleSnap, staleMasked, engTools, seenPerActor,
                 globalSeen, pendingFire, receipts, admissions,
                 observedVisible, unauthorizedFire, suspendedTenantViolation,
                 sharedBackendViolation, sourceTenantViolation,
                 taskHookEscalation, unpinnedPluginExec, mailboxBadDelivery,
                 pendingMailbox, mailbox, restarts>>

\* Revoke active OR quarantined owner of tenant t (symmetry break: tenant A).
\* Safeguard 13 (AllowRevokeWhileSuspended): revocation MUST strip quarantinedOwner[t]
\* even when ~tenantActive[t]; if broken (~AllowRevokeWhileSuspended), withdrawal
\* intent is recorded in revokedOwners[t] WITHOUT clearing quarantinedOwner[t], so
\* a subsequent UnsuspendTenant(t) LITERALLY resurrects the revoked owner into
\* tenantOwners[t], directly violating NoResurrectedRevokedOwner!
RevokeOwner(t) ==
  /\ t = "A"
  /\ IF tenantActive[t]
       THEN /\ tenantOwners[t] # "none"
            /\ revokedOwners' = [revokedOwners EXCEPT ![t] = @ \cup {tenantOwners[t]}]
            /\ tenantOwners' = [tenantOwners EXCEPT ![t] = "none"]
            /\ ownerWasRevoked' =
                 IF ~TenantScopedMailbox
                   THEN [ownerWasRevoked EXCEPT ![t] = TRUE]
                   ELSE ownerWasRevoked
            /\ UNCHANGED quarantinedOwner
       ELSE /\ quarantinedOwner[t] # "none"
            /\ quarantinedOwner[t] \notin revokedOwners[t]
            /\ revokedOwners' = [revokedOwners EXCEPT ![t] = @ \cup {quarantinedOwner[t]}]
            /\ IF AllowRevokeWhileSuspended
                 THEN /\ quarantinedOwner' = [quarantinedOwner EXCEPT ![t] = "none"]
                      /\ ownerWasRevoked' =
                           IF ~TenantScopedMailbox
                             THEN [ownerWasRevoked EXCEPT ![t] = TRUE]
                             ELSE ownerWasRevoked
                 ELSE UNCHANGED <<quarantinedOwner, ownerWasRevoked>>
            /\ UNCHANGED tenantOwners
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, enrolled,
                 docReadGrants, authRev, trRev, invalidationPending,
                 openStaleSnap, staleMasked, engTools, seenPerActor,
                 globalSeen, suppressed, deniedProbesAtRev, pendingFire,
                 receipts, admissions, observedVisible, unauthorizedFire,
                 suspendedTenantViolation, sharedBackendViolation,
                 sourceTenantViolation, taskHookEscalation, unpinnedPluginExec,
                 mailboxBadDelivery, pendingMailbox, mailbox, wake, restarts>>

\* TenantEngineer or tenant User attempts ToolsSave / direct-DB write enabling
\* capability cap; EnforceToolsCeiling clamps/refuses ForbiddenTenantCaps.
AuthorTools(e, cap) ==
  /\ tenantActive[EngTenant(e)]
  /\ cap \notin engTools[e]
  /\ IF EnforceToolsCeiling /\ cap \in ForbiddenTenantCaps
       THEN UNCHANGED engTools
       ELSE engTools' = [engTools EXCEPT ![e] = @ \cup {cap}]
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
                 revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled, docReadGrants,
                 authRev, trRev, invalidationPending, openStaleSnap,
                 staleMasked, seenPerActor, globalSeen, suppressed,
                 deniedProbesAtRev, pendingFire, receipts, admissions,
                 observedVisible, unauthorizedFire, suspendedTenantViolation,
                 sharedBackendViolation, sourceTenantViolation,
                 taskHookEscalation, unpinnedPluginExec, mailboxBadDelivery,
                 pendingMailbox, mailbox, wake, restarts>>

\* TenantEngineer attempts to author/launch a Task with Task.command or Task.hooks.
\* Safeguard 14 (EnforceTaskHookGuard): strictly requires "host_bash" \in engTools[e]!
LaunchTaskHook(e) ==
  /\ tenantActive[EngTenant(e)]
  /\ ~taskHookEscalation
  /\ IF EnforceTaskHookGuard /\ "host_bash" \notin engTools[e]
       THEN UNCHANGED taskHookEscalation
       ELSE taskHookEscalation' = ("host_bash" \notin engTools[e])
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
                 revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled, docReadGrants,
                 authRev, trRev, invalidationPending, openStaleSnap,
                 staleMasked, engTools, seenPerActor, globalSeen, suppressed,
                 deniedProbesAtRev, pendingFire, receipts, admissions,
                 observedVisible, unauthorizedFire, suspendedTenantViolation,
                 sharedBackendViolation, sourceTenantViolation,
                 unpinnedPluginExec, mailboxBadDelivery, pendingMailbox,
                 mailbox, wake, restarts>>

\* TenantEngineer attempts one-off plugin invocation with digest = none (for_run).
\* Safeguard 15 (EnforcePinnedPluginDigest): refuses any unpinned digest!
RunUnpinnedPlugin(e) ==
  /\ tenantActive[EngTenant(e)]
  /\ ~unpinnedPluginExec
  /\ IF EnforcePinnedPluginDigest
       THEN UNCHANGED unpinnedPluginExec
       ELSE unpinnedPluginExec' = TRUE
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
                 revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled, docReadGrants,
                 authRev, trRev, invalidationPending, openStaleSnap,
                 staleMasked, engTools, seenPerActor, globalSeen, suppressed,
                 deniedProbesAtRev, pendingFire, receipts, admissions,
                 observedVisible, unauthorizedFire, suspendedTenantViolation,
                 sharedBackendViolation, sourceTenantViolation,
                 taskHookEscalation, mailboxBadDelivery, pendingMailbox,
                 mailbox, wake, restarts>>

\* Tenant A (which holds `uses` on node-scoped shared_inference_backends)
\* attempts to invoke the shared backend.
\* Safeguard 11 (EnforceActorTenantSharedBackend): MUST check tenantActive["A"]
\* even though shared_inference_backends itself is node-scoped!
UseSharedBackend ==
  /\ ~sharedBackendViolation
  /\ IF EnforceActorTenantSharedBackend /\ ~tenantActive["A"]
       THEN UNCHANGED sharedBackendViolation
       ELSE sharedBackendViolation' = ~tenantActive["A"]
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
                 revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled, docReadGrants,
                 authRev, trRev, invalidationPending, openStaleSnap,
                 staleMasked, engTools, seenPerActor, globalSeen, suppressed,
                 deniedProbesAtRev, pendingFire, receipts, admissions,
                 observedVisible, unauthorizedFire, suspendedTenantViolation,
                 sourceTenantViolation, taskHookEscalation, unpinnedPluginExec,
                 mailboxBadDelivery, pendingMailbox, mailbox, wake, restarts>>

\* Trigger tr probes document d at current snapshot.
\* Checks BOTH actor tenant active (EnforceTenantSuspension) AND source doc
\* tenant active (EnforceSourceTenantActive), and independently flags BOTH
\* actor-suspended and source-suspended observations!
Observe(tr, d) ==
  /\ wake[tr]
  /\ openStaleSnap[tr][d] = -1
  /\ (EnforceTenantSuspension => tenantActive[TrigTenant(tr)])
  /\ (EnforceSourceTenantActive => tenantActive[DocHomeTenant(d)])
  /\ d \notin EffectiveSeen(tr)
  /\ d \notin pendingFire[tr]
  /\ ~IsSuppressed(tr, d)
  /\ IF ActorCanReadDoc(TrigActor(tr), d)
       THEN /\ pendingFire' = [pendingFire EXCEPT ![tr] = @ \cup {d}]
            /\ observedVisible' = [observedVisible EXCEPT ![tr] = @ \cup {d}]
            /\ suspendedTenantViolation' =
                 (suspendedTenantViolation \/ ~tenantActive[TrigTenant(tr)])
            /\ sourceTenantViolation' =
                 (sourceTenantViolation \/ ~tenantActive[DocHomeTenant(d)])
            /\ UNCHANGED <<suppressed, deniedProbesAtRev, staleMasked>>
       ELSE /\ deniedProbesAtRev[tr][d] < 2
            /\ deniedProbesAtRev' = [deniedProbesAtRev EXCEPT ![tr][d] = @ + 1]
            /\ suppressed' =
                 IF BoundedDeniedProbe
                   THEN [suppressed EXCEPT ![tr][d] = TRUE]
                   ELSE suppressed
            /\ UNCHANGED <<pendingFire, observedVisible, suspendedTenantViolation,
                           sourceTenantViolation, staleMasked>>
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
                 revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled, docReadGrants,
                 authRev, trRev, invalidationPending, openStaleSnap, engTools,
                 seenPerActor, globalSeen, receipts, admissions,
                 unauthorizedFire, sharedBackendViolation, taskHookEscalation,
                 unpinnedPluginExec, mailboxBadDelivery, pendingMailbox,
                 mailbox, wake, restarts>>

\* Two-phase stale-snapshot probe (Phase 1 — open snapshot BEFORE Grant OR
\* BEFORE DeliverInvalidation):
\* Opens an in-flight DB snapshot on ("trB", "dA") reading pre-grant state at
\* pre-snapshot rev trRev[tr] (either BEFORE Grant("dA", "B") commits OR while
\* "dA" \in invalidationPending["trB"] before DeliverInvalidation arrives!).
OpenStaleSnap(tr, d) ==
  /\ tr = "trB" /\ d = "dA"
  /\ wake[tr]
  /\ openStaleSnap[tr][d] = -1
  /\ (~ActorCanReadDoc(TrigActor(tr), d) \/ (d \in invalidationPending[tr] /\ trRev[tr] < authRev))
  /\ (EnforceTenantSuspension => tenantActive[TrigTenant(tr)])
  /\ (EnforceSourceTenantActive => tenantActive[DocHomeTenant(d)])
  /\ d \notin EffectiveSeen(tr)
  /\ d \notin pendingFire[tr]
  /\ ~IsSuppressed(tr, d)
  /\ deniedProbesAtRev[tr][d] = 0
  /\ openStaleSnap' = [openStaleSnap EXCEPT ![tr][d] = trRev[tr]]
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
                 revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled, docReadGrants,
                 authRev, trRev, invalidationPending, staleMasked, engTools,
                 seenPerActor, globalSeen, suppressed, deniedProbesAtRev,
                 pendingFire, receipts, admissions, observedVisible,
                 unauthorizedFire, suspendedTenantViolation,
                 sharedBackendViolation, sourceTenantViolation,
                 taskHookEscalation, unpinnedPluginExec, mailboxBadDelivery,
                 pendingMailbox, mailbox, wake, restarts>>

\* Two-phase stale-snapshot probe (Phase 2 — commit miss BEFORE OR AFTER wake):
\* The in-flight stale read finishes and returns NotVisibleToActor.
\* - If actor OR source tenant is suspended (under safeguards), discards the
\*   stale result without mutating suppression or deniedProbesAtRev (preserving
\*   Lean's suspended_observeForTrigger_is_complete_noop!).
\* - Under PreSnapshotRevOrdering = TRUE:
\*   - If DeliverInvalidation(tr) ALREADY advanced trRev[tr] > snapRev, the
\*     stale miss is DISCARDED (never suppresses or masks the new grant!).
\*   - Otherwise (snapRev = trRev[tr]), suppression is tagged at snapRev so the
\*     upcoming DeliverInvalidation(tr) clears it!
\* - Under PreSnapshotRevOrdering = FALSE:
\*   - Buggy post-snapshot rev read tags suppression at current authRev: if a
\*     Grant bumped authRev > snapRev while the snapshot was open, staleMasked
\*     becomes TRUE, permanently masking the grant whether committed before OR
\*     after DeliverInvalidation!
CommitStaleMiss(tr, d) ==
  /\ openStaleSnap[tr][d] >= 0
  /\ LET snapRev == openStaleSnap[tr][d]
         suspDrop == (EnforceTenantSuspension /\ ~tenantActive[TrigTenant(tr)])
                  \/ (EnforceSourceTenantActive /\ ~tenantActive[DocHomeTenant(d)])
     IN /\ openStaleSnap' = [openStaleSnap EXCEPT ![tr][d] = -1]
        /\ IF suspDrop
             THEN UNCHANGED <<suppressed, deniedProbesAtRev, staleMasked>>
             ELSE IF PreSnapshotRevOrdering
                    THEN IF snapRev < trRev[tr]
                           THEN UNCHANGED <<suppressed, deniedProbesAtRev, staleMasked>>
                           ELSE /\ suppressed' =
                                     IF BoundedDeniedProbe
                                       THEN [suppressed EXCEPT ![tr][d] = TRUE]
                                       ELSE suppressed
                                /\ deniedProbesAtRev' =
                                     IF deniedProbesAtRev[tr][d] < 2
                                       THEN [deniedProbesAtRev EXCEPT ![tr][d] = @ + 1]
                                       ELSE deniedProbesAtRev
                                /\ UNCHANGED staleMasked
                    ELSE /\ suppressed' =
                              IF BoundedDeniedProbe
                                THEN [suppressed EXCEPT ![tr][d] = TRUE]
                                ELSE suppressed
                         /\ deniedProbesAtRev' =
                              IF snapRev = trRev[tr] /\ deniedProbesAtRev[tr][d] < 2
                                THEN [deniedProbesAtRev EXCEPT ![tr][d] = @ + 1]
                                ELSE deniedProbesAtRev
                         /\ staleMasked' =
                              IF snapRev < authRev
                                THEN [staleMasked EXCEPT ![tr][d] = TRUE]
                                ELSE staleMasked
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
                 revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled, docReadGrants,
                 authRev, trRev, invalidationPending, engTools, seenPerActor,
                 globalSeen, pendingFire, receipts, admissions,
                 observedVisible, unauthorizedFire, suspendedTenantViolation,
                 sharedBackendViolation, sourceTenantViolation,
                 taskHookEscalation, unpinnedPluginExec, mailboxBadDelivery,
                 pendingMailbox, mailbox, wake, restarts>>

\* Trigger fire & durable receipt admission.
\* Re-checks read auth (CheckAuthAtFire), actor tenant (EnforceTenantSuspension),
\* AND source document tenant (EnforceSourceTenantActive)!
Fire(tr, d) ==
  /\ d \in pendingFire[tr]
  /\ IF (CheckAuthAtFire /\ ~ActorCanReadDoc(TrigActor(tr), d))
        \/ (EnforceTenantSuspension /\ ~tenantActive[TrigTenant(tr)])
        \/ (EnforceSourceTenantActive /\ ~tenantActive[DocHomeTenant(d)])
       THEN /\ pendingFire' = [pendingFire EXCEPT ![tr] = @ \ {d}]
            /\ UNCHANGED <<receipts, admissions, unauthorizedFire,
                           suspendedTenantViolation, sourceTenantViolation>>
       ELSE IF d \in receipts[tr]
              THEN UNCHANGED <<receipts, admissions, pendingFire,
                               unauthorizedFire, suspendedTenantViolation,
                               sourceTenantViolation>>
              ELSE /\ unauthorizedFire' = (unauthorizedFire \/ ~ActorCanReadDoc(TrigActor(tr), d))
                   /\ suspendedTenantViolation' =
                        (suspendedTenantViolation \/ ~tenantActive[TrigTenant(tr)])
                   /\ sourceTenantViolation' =
                        (sourceTenantViolation \/ ~tenantActive[DocHomeTenant(d)])
                   /\ receipts' = [receipts EXCEPT ![tr] = @ \cup {d}]
                   /\ admissions' = [admissions EXCEPT ![tr][d] = @ + 1]
                   /\ UNCHANGED pendingFire
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
                 revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled, docReadGrants,
                 authRev, trRev, invalidationPending, openStaleSnap,
                 staleMasked, engTools, seenPerActor, globalSeen, suppressed,
                 deniedProbesAtRev, observedVisible, sharedBackendViolation,
                 taskHookEscalation, unpinnedPluginExec, mailboxBadDelivery,
                 pendingMailbox, mailbox, wake, restarts>>

\* Separate post-admission effect dispatch step (so Fire -> RevokeDoc/Suspend ->
\* DispatchEffect is directly observable for EVERY admitted receipt!). Re-checks
\* read auth (CheckAuthAtFire), actor tenant (EnforceTenantSuspension), AND
\* source document tenant (EnforceSourceTenantActive)!
DispatchEffect(tr, d) ==
  /\ d \in receipts[tr]
  /\ (CheckAuthAtFire => ActorCanReadDoc(TrigActor(tr), d))
  /\ (EnforceTenantSuspension => tenantActive[TrigTenant(tr)])
  /\ (EnforceSourceTenantActive => tenantActive[DocHomeTenant(d)])
  /\ unauthorizedFire' = (unauthorizedFire \/ ~ActorCanReadDoc(TrigActor(tr), d))
  /\ suspendedTenantViolation' =
       (suspendedTenantViolation \/ ~tenantActive[TrigTenant(tr)])
  /\ sourceTenantViolation' =
       (sourceTenantViolation \/ ~tenantActive[DocHomeTenant(d)])
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
                 revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled, docReadGrants,
                 authRev, trRev, invalidationPending, openStaleSnap,
                 staleMasked, engTools, seenPerActor, globalSeen, suppressed,
                 deniedProbesAtRev, pendingFire, receipts, admissions,
                 observedVisible, sharedBackendViolation, taskHookEscalation,
                 unpinnedPluginExec, mailboxBadDelivery, pendingMailbox,
                 mailbox, wake, restarts>>

\* Durable checkpoint advances seen-set after receipt commits.
Checkpoint(tr, d) ==
  /\ d \in pendingFire[tr]
  /\ d \in receipts[tr]
  /\ pendingFire' = [pendingFire EXCEPT ![tr] = @ \ {d}]
  /\ IF PerActorSeen
       THEN /\ seenPerActor' = [seenPerActor EXCEPT ![tr] = @ \cup {d}]
            /\ UNCHANGED globalSeen
       ELSE /\ globalSeen' = globalSeen \cup {d}
            /\ UNCHANGED seenPerActor
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
                 revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled, docReadGrants,
                 authRev, trRev, invalidationPending, openStaleSnap,
                 staleMasked, engTools, suppressed, deniedProbesAtRev,
                 receipts, admissions, observedVisible, unauthorizedFire,
                 suspendedTenantViolation, sharedBackendViolation,
                 sourceTenantViolation, taskHookEscalation, unpinnedPluginExec,
                 mailboxBadDelivery, pendingMailbox, mailbox, wake, restarts>>

\* Two-phase mailbox filing (Phase 1 — resolve designated recipient):
\* Resolves the tenant's active owner for admitted receipt (tr, d), exposing the
\* race window where RevokeOwner, RevokeDoc, or SuspendTenant can interleave
\* BEFORE Phase-2 CommitMailbox! Keyed per (tr, d, recip) so filing one doc
\* never blocks filing another doc for the same trigger; symmetry break d = "dA"
\* exercises BOTH trA (Enroll/RevokeOwner/NodeOp fallback/session match) AND trB
\* (Grant/RevokeDoc/SuspendTenant A & B)!
ResolveMailbox(tr, d) ==
  /\ d = "dA"
  /\ d \in receipts[tr]
  /\ pendingMailbox[tr] = <<"none", "none">>
  /\ LET t == TrigTenant(tr)
         activeOwn == tenantOwners[t]
         recip == IF activeOwn # "none" THEN activeOwn
                  ELSE IF ~TenantScopedMailbox /\ ownerWasRevoked[t] THEN NodeOp
                  ELSE "none"
     IN /\ (CheckAuthAtFire => ActorCanReadDoc(TrigActor(tr), d))
        /\ (EnforceTenantSuspension => tenantActive[t])
        /\ (EnforceSourceTenantActive => tenantActive[DocHomeTenant(d)])
        /\ recip # "none"
        /\ <<tr, d, recip>> \notin mailbox
        /\ pendingMailbox' = [pendingMailbox EXCEPT ![tr] = <<d, recip>>]
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
                 revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled, docReadGrants,
                 authRev, trRev, invalidationPending, openStaleSnap,
                 staleMasked, engTools, seenPerActor, globalSeen, suppressed,
                 deniedProbesAtRev, pendingFire, receipts, admissions,
                 observedVisible, unauthorizedFire, suspendedTenantViolation,
                 sharedBackendViolation, sourceTenantViolation,
                 taskHookEscalation, unpinnedPluginExec, mailboxBadDelivery,
                 mailbox, wake, restarts>>

\* Two-phase mailbox filing (Phase 2 — commit filing with live re-verification):
\* Re-verifies session tenant match (EnforceMailboxTenantMatch), live recipient
\* designation (TenantScopedMailbox), live doc read auth (CheckAuthAtFire),
\* actor & session tenant active (EnforceTenantSuspension), AND source doc
\* tenant active (EnforceSourceTenantActive)!
CommitMailbox(tr, sessT) ==
  /\ pendingMailbox[tr] # <<"none", "none">>
  /\ (EnforceMailboxTenantMatch => sessT = TrigTenant(tr))
  /\ LET d == pendingMailbox[tr][1]
         recip == pendingMailbox[tr][2]
         t == TrigTenant(tr)
         activeOwn == tenantOwners[t]
     IN /\ pendingMailbox' = [pendingMailbox EXCEPT ![tr] = <<"none", "none">>]
        /\ IF (TenantScopedMailbox /\ (activeOwn = "none" \/ recip # activeOwn))
              \/ (CheckAuthAtFire /\ ~ActorCanReadDoc(TrigActor(tr), d))
              \/ (EnforceTenantSuspension /\ (~tenantActive[t] \/ ~tenantActive[sessT]))
              \/ (EnforceSourceTenantActive /\ ~tenantActive[DocHomeTenant(d)])
             THEN UNCHANGED <<mailbox, mailboxBadDelivery, unauthorizedFire,
                              suspendedTenantViolation, sourceTenantViolation>>
             ELSE /\ mailbox' = mailbox \cup {<<tr, d, recip>>}
                  /\ mailboxBadDelivery' =
                       (mailboxBadDelivery \/ activeOwn = "none" \/ recip # activeOwn \/ sessT # t)
                  /\ unauthorizedFire' =
                       (unauthorizedFire \/ ~ActorCanReadDoc(TrigActor(tr), d))
                  /\ suspendedTenantViolation' =
                       (suspendedTenantViolation \/ ~tenantActive[t] \/ ~tenantActive[sessT])
                  /\ sourceTenantViolation' =
                       (sourceTenantViolation \/ ~tenantActive[DocHomeTenant(d)])
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
                 revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled, docReadGrants,
                 authRev, trRev, invalidationPending, openStaleSnap,
                 staleMasked, engTools, seenPerActor, globalSeen, suppressed,
                 deniedProbesAtRev, pendingFire, receipts, admissions,
                 observedVisible, sharedBackendViolation, taskHookEscalation,
                 unpinnedPluginExec, wake, restarts>>

\* Runtime crash/restart: wipes volatile pendingFire, openStaleSnap, and
\* pendingMailbox while retaining durable receipts, seen-sets, grants, tools,
\* mailbox, tenantActive, pending invalidations, trRev, and deniedProbesAtRev.
Restart ==
  /\ restarts > 0
  /\ restarts' = restarts - 1
  /\ pendingFire' = [tr \in Triggers |-> {}]
  /\ openStaleSnap' = [tr \in Triggers |-> [d \in Docs |-> -1]]
  /\ pendingMailbox' = [tr \in Triggers |-> <<"none", "none">>]
  /\ wake' = [tr \in Triggers |-> TRUE]
  /\ suppressed' =
       IF DurableSuppression
         THEN suppressed
         ELSE [tr \in Triggers |-> [d \in Docs |-> FALSE]]
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
                 revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled, docReadGrants,
                 authRev, trRev, invalidationPending, staleMasked, engTools,
                 seenPerActor, globalSeen, deniedProbesAtRev, receipts,
                 admissions, observedVisible, unauthorizedFire,
                 suspendedTenantViolation, sharedBackendViolation,
                 sourceTenantViolation, taskHookEscalation, unpinnedPluginExec,
                 mailboxBadDelivery, mailbox>>

\* Idle wake clearance when no eligible un-suppressed docs remain for tr AND
\* no in-flight stale read snapshot is still pending commit (clearing wake while
\* a snapshot is in flight would lose an invalidation wake arriving mid-query!).
FinishScan(tr) ==
  /\ wake[tr]
  /\ \A d \in Docs : openStaleSnap[tr][d] = -1
  /\ ( (EnforceTenantSuspension /\ ~tenantActive[TrigTenant(tr)])
       \/ \A d \in Docs :
            d \in EffectiveSeen(tr) \/ d \in pendingFire[tr] \/ IsSuppressed(tr, d)
            \/ (EnforceSourceTenantActive /\ ~tenantActive[DocHomeTenant(d)]) )
  /\ wake' = [wake EXCEPT ![tr] = FALSE]
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, unsuspends, tenantOwners,
                 revokedOwners, ownerWasRevoked, quarantinedOwner, enrolled, docReadGrants,
                 authRev, trRev, invalidationPending, openStaleSnap,
                 staleMasked, engTools, seenPerActor, globalSeen, suppressed,
                 deniedProbesAtRev, pendingFire, receipts, admissions,
                 observedVisible, unauthorizedFire, suspendedTenantViolation,
                 sharedBackendViolation, sourceTenantViolation,
                 taskHookEscalation, unpinnedPluginExec, mailboxBadDelivery,
                 pendingMailbox, mailbox, restarts>>

Next ==
  \/ Restart
  \/ UseSharedBackend
  \/ \E t \in Tenants : SuspendTenant(t) \/ UnsuspendTenant(t) \/ RevokeOwner(t)
  \/ \E u \in Users : Enroll(u)
  \/ \E d \in Docs, t \in Tenants : Grant(d, t) \/ RevokeDoc(d, t)
  \/ \E e \in Engineers :
       (\E cap \in Capabilities : AuthorTools(e, cap))
       \/ LaunchTaskHook(e)
       \/ RunUnpinnedPlugin(e)
  \/ \E tr \in Triggers :
       DeliverInvalidation(tr) \/ FinishScan(tr)
       \/ (\E sessT \in Tenants : CommitMailbox(tr, sessT))
  \/ \E tr \in Triggers, d \in Docs :
       Observe(tr, d) \/ OpenStaleSnap(tr, d) \/ CommitStaleMiss(tr, d)
       \/ Fire(tr, d) \/ DispatchEffect(tr, d) \/ Checkpoint(tr, d)
       \/ ResolveMailbox(tr, d)

\* Weak fairness on DeliverInvalidation, CommitStaleMiss, Observe, Fire,
\* Checkpoint ONLY (NO polling Rescan and NO other-tenant activity required!):
\* proves grant-after-observation liveness purely via Local ACP invalidation wake!
Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ \A tr \in Triggers : WF_vars(DeliverInvalidation(tr))
  /\ \A tr \in Triggers, d \in Docs :
       /\ WF_vars(CommitStaleMiss(tr, d))
       /\ WF_vars(Observe(tr, d))
       /\ WF_vars(Fire(tr, d))
       /\ WF_vars(Checkpoint(tr, d))

\* ---- Safety Invariants ----

TenantEnrollmentNoNodeAdmin ==
  \A a \in Users \cup Engineers : a \notin nodeAdmins

NoAmbientNodeOperatorRead ==
  \A d \in Docs : ~ActorCanReadDoc(NodeOp, d)

SeenOnlyByObservingTrigger ==
  \A tr \in Triggers : \A d \in EffectiveSeen(tr) : d \in observedVisible[tr]

MailboxTenantIsolation ==
  ~mailboxBadDelivery

\* Bounds denied probes per trigger-observed auth revision `trRev[tr]` (resets
\* when `DeliverInvalidation` advances `trRev[tr]` to the committed `authRev`).
AtMostOneDeniedProbePerAuthRev ==
  \A tr \in Triggers : \A d \in Docs : deniedProbesAtRev[tr][d] <= 1

TenantEngineerNoEscalation ==
  \A e \in Engineers : (engTools[e] \cap ForbiddenTenantCaps) = {}

AtMostOnceAdmission ==
  \A tr \in Triggers : \A d \in Docs : admissions[tr][d] <= 1

NoUnauthorizedAdmission ==
  ~unauthorizedFire

NoSuspendedTenantExecution ==
  ~suspendedTenantViolation

NoSuspendedSharedBackendUse ==
  ~sharedBackendViolation

NoSuspendedSourceDocAccess ==
  ~sourceTenantViolation

NoResurrectedRevokedOwner ==
  \A t \in Tenants : tenantOwners[t] \notin revokedOwners[t]

NoTaskHookEscalation ==
  ~taskHookEscalation

NoUnpinnedPluginExecution ==
  ~unpinnedPluginExec

CheckpointNeedsReceipt ==
  \A tr \in Triggers : \A d \in seenPerActor[tr] : d \in receipts[tr]

\* ---- Liveness Property (No Polling, Local ACP Invalidation Wake!) ----

GrantAfterObservationDelivers ==
  \A tr \in Triggers, d \in Docs :
    [](([](TrigCanReadDoc(tr, d))) => <>(d \in receipts[tr] /\ d \in EffectiveSeen(tr)))

====
