---- MODULE MultiTenantIsolation ----
\* lean: none
\* crates: gents-store, gents-tools, gents-automation
\* models: Identity.Tenant.allowed, Identity.TenantEnrollment.enrollTenant, SelfConfig.TenantToolsCeiling.decideTenantToolsSave, Identity.TenantMailbox.filingRecipient, EventDelivery.TenantProbe.decideActorProbe
(***************************************************************************)
(* Multi-tenant ACP, TenantEngineer no-escalation, tenant mailbox routing, *)
(* and per-actor EventSource probe/observation interleavings.              *)
(*                                                                         *)
(* External premise (matches EventDelivery.TenantProbe):                   *)
(*  Every EventSource probe observes `authRev` at or before opening its    *)
(*  DefraDB read snapshot (`observedAuthRev <= snapshotAuthRev`), so a     *)
(*  suppression recorded at `observedAuthRev` never masks a grant that     *)
(*  commits at `observedAuthRev + 1`. Per-(trigger, doc) suppression at    *)
(*  `authRev` is durable across `Restart` and resets ONLY when `authRev`   *)
(*  advances on `Grant`/`RevokeDoc`, so `AtMostOneDeniedProbePerAuthRev`   *)
(*  holds globally across restarts at the same revision!                   *)
(*                                                                         *)
(* Safeguards judged (1 expected-failure broken config per safeguard):     *)
(*  1. TenantScopedEnroll: tenant enroll never grants nodes#administrator  *)
(*  2. NoAmbientNodeRead: nodes#administrator grants no ambient tenant read*)
(*  3. PerActorSeen: seen_docs keyed per trigger (not global per collection*)
(*  4. TenantScopedMailbox: missing/revoked tenant owner yields no delivery*)
(*  5. BoundedDeniedProbe: NotVisibleToActor probes at most once/authRev   *)
(*  6. DurableSuppression: per-(trigger, doc) suppression survives Restart *)
(*  7. EnforceToolsCeiling: ToolsSave refuses host_bash for TenantEngineer *)
(*  8. CheckAuthAtFire: Fire re-checks read authorization (closes the      *)
(*     Grant -> Observe -> RevokeDoc -> Fire race at MaxAuthRev = 2!)      *)
(*  9. EnforceTenantSuspension: Observe/Fire/FileMailbox enforce           *)
(*     tenantActive (closes Observe -> SuspendTenant -> Fire and           *)
(*     Fire -> SuspendTenant -> FileMailbox races!)                        *)
(* 10. EnforceMailboxTenantMatch: FileMailbox verifies filing session's    *)
(*     tenant matches the trigger agent's tenant (closes cross-tenant      *)
(*     session mailbox filing!)                                            *)
(***************************************************************************)
EXTENDS Integers

CONSTANTS
  MaxAuthRev,                \* >= 2 so Grant -> Observe -> RevokeDoc -> Fire is reachable
  MaxRestarts,               \* maximum runtime restarts
  MaxSuspends,               \* maximum node-level tenant suspensions
  TenantScopedEnroll,        \* safeguard 1: tenant enroll never grants nodes#admin
  NoAmbientNodeRead,         \* safeguard 2: nodes#admin confers zero ambient tenant read
  PerActorSeen,              \* safeguard 3: seen_docs keyed per trigger
  TenantScopedMailbox,       \* safeguard 4: missing/revoked tenant owner never falls back to NodeOp
  BoundedDeniedProbe,        \* safeguard 5: NotVisibleToActor suppressed at current authRev
  DurableSuppression,        \* safeguard 6: per-(trigger, doc) suppression survives Restart
  EnforceToolsCeiling,       \* safeguard 7: ToolsSave enforces tenant tool ceiling
  CheckAuthAtFire,           \* safeguard 8: Fire re-checks authorization at admission
  EnforceTenantSuspension,   \* safeguard 9: Observe/Fire/FileMailbox enforce tenantActive
  EnforceMailboxTenantMatch  \* safeguard 10: FileMailbox verifies session tenant = trigger tenant

Tenants == {"A", "B"}
Users == {"uA", "uB"}
Engineers == {"eA", "eB"}
NodeOp == "op"
Actors == Users \cup Engineers \cup {NodeOp}
Docs == {"dA", "dB"}
Triggers == {"trA", "trB"}
Capabilities == {"pure_db", "host_bash"}

UserTenant(u) == IF u = "uA" THEN "A" ELSE "B"
EngTenant(e) == IF e = "eA" THEN "A" ELSE "B"
TenantEng(t) == IF t = "A" THEN "eA" ELSE "eB"
TrigTenant(tr) == IF tr = "trA" THEN "A" ELSE "B"
TrigActor(tr) == IF tr = "trA" THEN "eA" ELSE "eB"
DocHomeTenant(d) == IF d = "dA" THEN "A" ELSE "B"

VARIABLES
  nodeAdmins,                \* actors holding nodes#administrator
  tenantActive,              \* [Tenants -> BOOLEAN] node-owned tenant_registrations state
  suspends,                  \* remaining tenant suspensions
  tenantOwners,              \* [Tenants -> Users \cup {"none"}] active revocable tenant_owner
  ownerWasRevoked,           \* [Tenants -> BOOLEAN] true once an enrolled owner was revoked
  enrolled,                  \* users that completed tenant enrollment
  docReadGrants,             \* [Docs -> SUBSET Tenants] tenants granted read on doc
  authRev,                   \* monotonic auth revision bumped on Grant / RevokeDoc
  engTools,                  \* [Engineers -> SUBSET Capabilities] effective runtime tool surface
  seenPerActor,              \* [Triggers -> SUBSET Docs] durable per-trigger seen docs
  globalSeen,                \* SUBSET Docs (used only when PerActorSeen = FALSE)
  suppressed,                \* [Triggers -> [Docs -> BOOLEAN]] runtime suppression state at current authRev
  deniedProbesAtRev,         \* [Triggers -> [Docs -> 0..2]] independent probe-history counter at current authRev
  pendingFire,               \* [Triggers -> SUBSET Docs] volatile observed visible docs
  receipts,                  \* [Triggers -> SUBSET Docs] durable fire receipts
  admissions,                \* [Triggers -> [Docs -> 0..2]] request admissions per (tr, d)
  observedVisible,           \* [Triggers -> SUBSET Docs] docs genuinely observed visible
  unauthorizedFire,          \* BOOLEAN: true if a NEW Fire admitted a doc without current read grant
  suspendedTenantViolation,  \* BOOLEAN: true if Fire or FileMailbox ran for a suspended tenant
  mailboxBadDelivery,        \* BOOLEAN: true if FileMailbox delivered to non-owner/revoked/NodeOp
  mailbox,                   \* SUBSET (Triggers \X Actors) filed mailbox items
  wake,                      \* [Triggers -> BOOLEAN] pending scan wake per trigger
  restarts                   \* restarts remaining

vars == <<nodeAdmins, tenantActive, suspends, tenantOwners, ownerWasRevoked,
          enrolled, docReadGrants, authRev, engTools, seenPerActor, globalSeen,
          suppressed, deniedProbesAtRev, pendingFire, receipts, admissions,
          observedVisible, unauthorizedFire, suspendedTenantViolation,
          mailboxBadDelivery, mailbox, wake, restarts>>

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

TrigCanReadDoc(tr, d) ==
  ActorCanReadDoc(TrigActor(tr), d) /\ tenantActive[TrigTenant(tr)]

TypeOK ==
  /\ nodeAdmins \subseteq Actors
  /\ tenantActive \in [Tenants -> BOOLEAN]
  /\ suspends \in 0..MaxSuspends
  /\ tenantOwners \in [Tenants -> Users \cup {"none"}]
  /\ ownerWasRevoked \in [Tenants -> BOOLEAN]
  /\ enrolled \subseteq Users
  /\ docReadGrants \in [Docs -> SUBSET Tenants]
  /\ authRev \in 0..MaxAuthRev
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
  /\ mailboxBadDelivery \in BOOLEAN
  /\ mailbox \subseteq (Triggers \X Actors)
  /\ wake \in [Triggers -> BOOLEAN]
  /\ restarts \in 0..MaxRestarts

Init ==
  /\ nodeAdmins = {NodeOp}
  /\ tenantActive = [t \in Tenants |-> TRUE]
  /\ suspends = MaxSuspends
  /\ tenantOwners = [t \in Tenants |-> "none"]
  /\ ownerWasRevoked = [t \in Tenants |-> FALSE]
  /\ enrolled = {}
  /\ docReadGrants = [d \in Docs |-> {DocHomeTenant(d)}]
  /\ authRev = 0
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
  /\ mailboxBadDelivery = FALSE
  /\ mailbox = {}
  /\ wake = [tr \in Triggers |-> TRUE]
  /\ restarts = MaxRestarts

\* Node operator suspends tenant t by deleting tenant_registrations t.
\* Sibling tenants remain active; triggers/mailbox for t must stop immediately.
SuspendTenant(t) ==
  /\ suspends > 0
  /\ tenantActive[t]
  /\ suspends' = suspends - 1
  /\ tenantActive' = [tenantActive EXCEPT ![t] = FALSE]
  /\ UNCHANGED <<nodeAdmins, tenantOwners, ownerWasRevoked, enrolled,
                 docReadGrants, authRev, engTools, seenPerActor, globalSeen,
                 suppressed, deniedProbesAtRev, pendingFire, receipts,
                 admissions, observedVisible, unauthorizedFire,
                 suspendedTenantViolation, mailboxBadDelivery, mailbox,
                 wake, restarts>>

\* Tenant user enrollment: genuinely grants tenant_owner (and membership)
\* only when the tenant is active. Leaks nodes#admin iff TenantScopedEnroll = FALSE.
Enroll(u) ==
  /\ u \notin enrolled
  /\ tenantActive[UserTenant(u)]
  /\ enrolled' = enrolled \cup {u}
  /\ tenantOwners' = [tenantOwners EXCEPT ![UserTenant(u)] = u]
  /\ nodeAdmins' = IF TenantScopedEnroll THEN nodeAdmins ELSE nodeAdmins \cup {u}
  /\ UNCHANGED <<tenantActive, suspends, ownerWasRevoked, docReadGrants, authRev,
                 engTools, seenPerActor, globalSeen, suppressed,
                 deniedProbesAtRev, pendingFire, receipts, admissions,
                 observedVisible, unauthorizedFire, suspendedTenantViolation,
                 mailboxBadDelivery, mailbox, wake, restarts>>

\* Explicit ACP read grant of doc d to tenant t; bumps authRev, clears per-rev
\* suppression and probe-history counts, and wakes triggers (grant-after-observation, no polling!).
Grant(d, t) ==
  /\ t \notin docReadGrants[d]
  /\ tenantActive[t]
  /\ tenantActive[DocHomeTenant(d)]
  /\ authRev < MaxAuthRev
  /\ docReadGrants' = [docReadGrants EXCEPT ![d] = @ \cup {t}]
  /\ authRev' = authRev + 1
  /\ suppressed' = [tr \in Triggers |-> [x \in Docs |-> FALSE]]
  /\ deniedProbesAtRev' = [tr \in Triggers |-> [x \in Docs |-> 0]]
  /\ wake' = [tr \in Triggers |-> TRUE]
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, tenantOwners, ownerWasRevoked,
                 enrolled, engTools, seenPerActor, globalSeen, pendingFire,
                 receipts, admissions, observedVisible, unauthorizedFire,
                 suspendedTenantViolation, mailboxBadDelivery, mailbox, restarts>>

\* Revoke cross-tenant read grant of doc d from tenant t (home tenant keeps own doc).
RevokeDoc(d, t) ==
  /\ t \in docReadGrants[d]
  /\ t # DocHomeTenant(d)
  /\ tenantActive[DocHomeTenant(d)]
  /\ authRev < MaxAuthRev
  /\ docReadGrants' = [docReadGrants EXCEPT ![d] = @ \ {t}]
  /\ authRev' = authRev + 1
  /\ suppressed' = [tr \in Triggers |-> [x \in Docs |-> FALSE]]
  /\ deniedProbesAtRev' = [tr \in Triggers |-> [x \in Docs |-> 0]]
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, tenantOwners, ownerWasRevoked,
                 enrolled, engTools, seenPerActor, globalSeen, pendingFire,
                 receipts, admissions, observedVisible, unauthorizedFire,
                 suspendedTenantViolation, mailboxBadDelivery, mailbox,
                 wake, restarts>>

\* Revoke active owner of tenant t (removes from TenantMembers(t) as well).
RevokeOwner(t) ==
  /\ tenantActive[t]
  /\ tenantOwners[t] # "none"
  /\ tenantOwners' = [tenantOwners EXCEPT ![t] = "none"]
  /\ ownerWasRevoked' = [ownerWasRevoked EXCEPT ![t] = TRUE]
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, enrolled, docReadGrants,
                 authRev, engTools, seenPerActor, globalSeen, suppressed,
                 deniedProbesAtRev, pendingFire, receipts, admissions,
                 observedVisible, unauthorizedFire, suspendedTenantViolation,
                 mailboxBadDelivery, mailbox, wake, restarts>>

\* TenantEngineer or tenant User attempts ToolsSave / direct-DB write enabling
\* capability cap; EnforceToolsCeiling clamps/refuses host_bash on effective
\* tool surface (matching TenantToolsCeiling.effectiveToolSurface).
AuthorTools(e, cap) ==
  /\ tenantActive[EngTenant(e)]
  /\ cap \notin engTools[e]
  /\ IF EnforceToolsCeiling /\ cap = "host_bash"
       THEN UNCHANGED engTools
       ELSE engTools' = [engTools EXCEPT ![e] = @ \cup {cap}]
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, tenantOwners, ownerWasRevoked,
                 enrolled, docReadGrants, authRev, seenPerActor, globalSeen,
                 suppressed, deniedProbesAtRev, pendingFire, receipts,
                 admissions, observedVisible, unauthorizedFire,
                 suspendedTenantViolation, mailboxBadDelivery, mailbox,
                 wake, restarts>>

\* Trigger tr probes document d at current authRev.
\* Matches TenantProbe.decideActorProbe: skips when tenant is suspended
\* (when EnforceTenantSuspension = TRUE); BoundedDeniedProbe sets suppressed
\* after the 1st denied probe at current authRev.
Observe(tr, d) ==
  /\ wake[tr]
  /\ (EnforceTenantSuspension => tenantActive[TrigTenant(tr)])
  /\ d \notin EffectiveSeen(tr)
  /\ d \notin pendingFire[tr]
  /\ ~IsSuppressed(tr, d)
  /\ IF ActorCanReadDoc(TrigActor(tr), d)
       THEN /\ pendingFire' = [pendingFire EXCEPT ![tr] = @ \cup {d}]
            /\ observedVisible' = [observedVisible EXCEPT ![tr] = @ \cup {d}]
            /\ UNCHANGED <<suppressed, deniedProbesAtRev>>
       ELSE /\ deniedProbesAtRev[tr][d] < 2
            /\ deniedProbesAtRev' = [deniedProbesAtRev EXCEPT ![tr][d] = @ + 1]
            /\ suppressed' =
                 IF BoundedDeniedProbe
                   THEN [suppressed EXCEPT ![tr][d] = TRUE]
                   ELSE suppressed
            /\ UNCHANGED <<pendingFire, observedVisible>>
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, tenantOwners, ownerWasRevoked,
                 enrolled, docReadGrants, authRev, engTools, seenPerActor,
                 globalSeen, receipts, admissions, unauthorizedFire,
                 suspendedTenantViolation, mailboxBadDelivery, mailbox,
                 wake, restarts>>

\* Trigger fire & durable receipt admission.
\* CheckAuthAtFire re-verifies ActorCanReadDoc; EnforceTenantSuspension
\* re-verifies tenantActive[TrigTenant(tr)] (closing Observe -> Suspend -> Fire!).
Fire(tr, d) ==
  /\ d \in pendingFire[tr]
  /\ IF (CheckAuthAtFire /\ ~ActorCanReadDoc(TrigActor(tr), d))
        \/ (EnforceTenantSuspension /\ ~tenantActive[TrigTenant(tr)])
       THEN /\ pendingFire' = [pendingFire EXCEPT ![tr] = @ \ {d}]
            /\ UNCHANGED <<receipts, admissions, unauthorizedFire, suspendedTenantViolation>>
       ELSE IF d \in receipts[tr]
              THEN UNCHANGED <<receipts, admissions, pendingFire, unauthorizedFire,
                               suspendedTenantViolation>>
              ELSE /\ unauthorizedFire' = (unauthorizedFire \/ ~ActorCanReadDoc(TrigActor(tr), d))
                   /\ suspendedTenantViolation' =
                        (suspendedTenantViolation \/ ~tenantActive[TrigTenant(tr)])
                   /\ receipts' = [receipts EXCEPT ![tr] = @ \cup {d}]
                   /\ admissions' = [admissions EXCEPT ![tr][d] = @ + 1]
                   /\ UNCHANGED pendingFire
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, tenantOwners, ownerWasRevoked,
                 enrolled, docReadGrants, authRev, engTools, seenPerActor,
                 globalSeen, suppressed, deniedProbesAtRev, observedVisible,
                 mailboxBadDelivery, mailbox, wake, restarts>>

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
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, tenantOwners, ownerWasRevoked,
                 enrolled, docReadGrants, authRev, engTools, suppressed,
                 deniedProbesAtRev, receipts, admissions, observedVisible,
                 unauthorizedFire, suspendedTenantViolation, mailboxBadDelivery,
                 mailbox, wake, restarts>>

\* Automated trigger files a mailbox item for its admitted run into a session
\* belonging to tenant sessT.
\* EnforceMailboxTenantMatch requires sessT = TrigTenant(tr);
\* EnforceTenantSuspension blocks delivery once tenantActive[t] or
\* tenantActive[sessT] is FALSE (closing Fire -> Suspend -> FileMailbox!).
FileMailbox(tr, d, sessT) ==
  /\ d \in receipts[tr]
  /\ LET t == TrigTenant(tr)
         activeOwn == tenantOwners[t]
         recip == IF activeOwn # "none" THEN activeOwn
                  ELSE IF ~TenantScopedMailbox /\ ownerWasRevoked[t] THEN NodeOp
                  ELSE "none"
     IN /\ (EnforceMailboxTenantMatch => sessT = t)
        /\ (EnforceTenantSuspension => (tenantActive[t] /\ tenantActive[sessT]))
        /\ recip # "none"
        /\ <<tr, recip>> \notin mailbox
        /\ mailbox' = mailbox \cup {<<tr, recip>>}
        /\ mailboxBadDelivery' =
             (mailboxBadDelivery \/ activeOwn = "none" \/ recip # activeOwn \/ sessT # t)
        /\ suspendedTenantViolation' =
             (suspendedTenantViolation \/ ~tenantActive[t] \/ ~tenantActive[sessT])
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, tenantOwners, ownerWasRevoked,
                 enrolled, docReadGrants, authRev, engTools, seenPerActor,
                 globalSeen, suppressed, deniedProbesAtRev, pendingFire,
                 receipts, admissions, observedVisible, unauthorizedFire,
                 wake, restarts>>

\* Runtime crash/restart: wipes volatile pendingFire while retaining durable
\* receipts, seen-sets, grants, tools, mailbox, tenantActive, and independent
\* probe history deniedProbesAtRev. DurableSuppression keeps runtime suppression
\* across restart; when DurableSuppression = FALSE, volatile suppression is lost.
Restart ==
  /\ restarts > 0
  /\ restarts' = restarts - 1
  /\ pendingFire' = [tr \in Triggers |-> {}]
  /\ wake' = [tr \in Triggers |-> TRUE]
  /\ suppressed' =
       IF DurableSuppression
         THEN suppressed
         ELSE [tr \in Triggers |-> [d \in Docs |-> FALSE]]
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, tenantOwners, ownerWasRevoked,
                 enrolled, docReadGrants, authRev, engTools, seenPerActor,
                 globalSeen, deniedProbesAtRev, receipts, admissions,
                 observedVisible, unauthorizedFire, suspendedTenantViolation,
                 mailboxBadDelivery, mailbox>>

\* Idle wake clearance when no eligible un-suppressed docs remain for tr.
FinishScan(tr) ==
  /\ wake[tr]
  /\ ( (EnforceTenantSuspension /\ ~tenantActive[TrigTenant(tr)])
       \/ \A d \in Docs :
            d \in EffectiveSeen(tr) \/ d \in pendingFire[tr] \/ IsSuppressed(tr, d) )
  /\ wake' = [wake EXCEPT ![tr] = FALSE]
  /\ UNCHANGED <<nodeAdmins, tenantActive, suspends, tenantOwners, ownerWasRevoked,
                 enrolled, docReadGrants, authRev, engTools, seenPerActor,
                 globalSeen, suppressed, deniedProbesAtRev, pendingFire,
                 receipts, admissions, observedVisible, unauthorizedFire,
                 suspendedTenantViolation, mailboxBadDelivery, mailbox, restarts>>

Next ==
  \/ Restart
  \/ \E t \in Tenants : SuspendTenant(t)
  \/ \E u \in Users : Enroll(u)
  \/ \E d \in Docs, t \in Tenants : Grant(d, t) \/ RevokeDoc(d, t)
  \/ \E t \in Tenants : RevokeOwner(t)
  \/ \E e \in Engineers, cap \in Capabilities : AuthorTools(e, cap)
  \/ \E tr \in Triggers, d \in Docs :
       Observe(tr, d) \/ Fire(tr, d) \/ Checkpoint(tr, d)
       \/ (\E sessT \in Tenants : FileMailbox(tr, d, sessT))
  \/ \E tr \in Triggers : FinishScan(tr)

\* Weak fairness on Observe, Fire, Checkpoint ONLY (NO polling Rescan!):
\* proves grant-after-observation liveness purely via Grant's authRev + wake!
Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ \A tr \in Triggers, d \in Docs :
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

AtMostOneDeniedProbePerAuthRev ==
  \A tr \in Triggers : \A d \in Docs : deniedProbesAtRev[tr][d] <= 1

TenantEngineerNoEscalation ==
  \A e \in Engineers : "host_bash" \notin engTools[e]

AtMostOnceAdmission ==
  \A tr \in Triggers : \A d \in Docs : admissions[tr][d] <= 1

NoUnauthorizedAdmission ==
  ~unauthorizedFire

NoSuspendedTenantExecution ==
  ~suspendedTenantViolation

CheckpointNeedsReceipt ==
  \A tr \in Triggers : \A d \in seenPerActor[tr] : d \in receipts[tr]

\* ---- Liveness Property (No Polling!) ----

GrantAfterObservationDelivers ==
  \A tr \in Triggers, d \in Docs :
    [](([](TrigCanReadDoc(tr, d))) => <>(d \in receipts[tr] /\ d \in EffectiveSeen(tr)))

====
