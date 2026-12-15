---- MODULE TenantStagedLifecycle ----
\* lean: none
\* crates: gents-store
\* models: Identity.TenantEnrollment.suspendTenantStaged, Identity.TenantEnrollment.reactivateTenant, Identity.TenantEnrollment.deleteStagedObject, Identity.TenantEnrollment.stageWithdrawal, Identity.TenantEnrollment.staged_step_preserves_live_secret_custody, Identity.TenantMailbox.admitMailboxFiling, Identity.TenantMailbox.mailbox_routing_write_once_never_replaceable_across_staged_reachable
(***************************************************************************)
(* Focused finite-state interleaving spec for the staged multi-tenant      *)
(* lifecycle safeguards proved in TenantEnrollment.lean & TenantMailbox:   *)
(*                                                                         *)
(*  1. EnforceCustodyRestoreFilter: reactivateTenant drops any quarantined *)
(*     tenant member who acquired runtime_reader / secret custody during   *)
(*     suspension (Scenario F).                                            *)
(*  2. EnforceQuarantineTenantDelete: deleteStagedObject refuses deleting  *)
(*     a suspended tenant while quarantined relations exist.               *)
(*  3. EnforceBackendDeleteQuarantineCleanup: deleting a shared backend    *)
(*     retires its quarantined uses grants so a replacement backend never  *)
(*     inherits historical quarantined access on reactivation.             *)
(*  4. EnforceWithdrawnActorExclusion: an actor with a pending withdrawal  *)
(*     cannot stage a new approval or withdrawal.                          *)
(*  5. PinSoleOwnerFallbackDirect: sole-owner automated mailbox fallback   *)
(*     pins a direct recipient (not tenants#tenant_owner) so enrolling a   *)
(*     second owner never widens read access to historical mailbox items.  *)
(***************************************************************************)
EXTENDS Integers

CONSTANTS
  EnforceCustodyRestoreFilter,
  EnforceQuarantineTenantDelete,
  EnforceBackendDeleteQuarantineCleanup,
  EnforceWithdrawnActorExclusion,
  PinSoleOwnerFallbackDirect

Users == {"u1", "u2"}

VARIABLES
  tenantExists,
  tenantRegistered,
  liveMembers,
  liveOwners,
  quarantinedMembers,
  quarantinedOwners,
  secretCustodians,
  backendExists,
  backendGen,
  liveBackendGrantGen,
  quarantinedBackendGrantGen,
  pendingWithdrawal,
  stagedByWithdrawn,
  mailboxFiled,
  mailboxPinnedReaders,
  mailboxUsesLiveOwners

vars == <<
  tenantExists, tenantRegistered, liveMembers, liveOwners,
  quarantinedMembers, quarantinedOwners, secretCustodians,
  backendExists, backendGen, liveBackendGrantGen, quarantinedBackendGrantGen,
  pendingWithdrawal, stagedByWithdrawn,
  mailboxFiled, mailboxPinnedReaders, mailboxUsesLiveOwners
>>

TypeOK ==
  /\ tenantExists \in BOOLEAN
  /\ tenantRegistered \in BOOLEAN
  /\ liveMembers \subseteq Users
  /\ liveOwners \subseteq liveMembers
  /\ quarantinedMembers \subseteq Users
  /\ quarantinedOwners \subseteq quarantinedMembers
  /\ secretCustodians \subseteq Users
  /\ backendExists \in BOOLEAN
  /\ backendGen \in {1, 2}
  /\ liveBackendGrantGen \in {0, 1, 2}
  /\ quarantinedBackendGrantGen \in {0, 1, 2}
  /\ pendingWithdrawal \subseteq Users
  /\ stagedByWithdrawn \in BOOLEAN
  /\ mailboxFiled \in BOOLEAN
  /\ mailboxPinnedReaders \subseteq Users
  /\ mailboxUsesLiveOwners \in BOOLEAN

Init ==
  /\ tenantExists = TRUE
  /\ tenantRegistered = TRUE
  /\ liveMembers = {"u1", "u2"}
  /\ liveOwners = {"u1"}
  /\ quarantinedMembers = {}
  /\ quarantinedOwners = {}
  /\ secretCustodians = {}
  /\ backendExists = TRUE
  /\ backendGen = 1
  /\ liveBackendGrantGen = 1
  /\ quarantinedBackendGrantGen = 0
  /\ pendingWithdrawal = {}
  /\ stagedByWithdrawn = FALSE
  /\ mailboxFiled = FALSE
  /\ mailboxPinnedReaders = {}
  /\ mailboxUsesLiveOwners = FALSE

\* ---- 1. Suspend & Reactivate with Quarantine & Role-Disjoint Restore ----

SuspendTenant ==
  /\ tenantExists
  /\ tenantRegistered
  /\ tenantRegistered' = FALSE
  /\ quarantinedMembers' = quarantinedMembers \cup liveMembers
  /\ quarantinedOwners' = quarantinedOwners \cup liveOwners
  /\ liveMembers' = {}
  /\ liveOwners' = {}
  /\ quarantinedBackendGrantGen' =
       IF liveBackendGrantGen # 0 THEN liveBackendGrantGen ELSE quarantinedBackendGrantGen
  /\ liveBackendGrantGen' = 0
  /\ UNCHANGED <<tenantExists, secretCustodians, backendExists, backendGen,
                 pendingWithdrawal, stagedByWithdrawn,
                 mailboxFiled, mailboxPinnedReaders, mailboxUsesLiveOwners>>

\* Live DefraDB allows granting runtime_reader + secret custody to a DID with
\* zero live tenant memberships (such as a quarantined member during suspension).
GrantRuntimeCustody(u) ==
  /\ u \in Users
  /\ u \notin liveMembers
  /\ u \notin secretCustodians
  /\ secretCustodians' = secretCustodians \cup {u}
  /\ UNCHANGED <<tenantExists, tenantRegistered, liveMembers, liveOwners,
                 quarantinedMembers, quarantinedOwners,
                 backendExists, backendGen, liveBackendGrantGen, quarantinedBackendGrantGen,
                 pendingWithdrawal, stagedByWithdrawn,
                 mailboxFiled, mailboxPinnedReaders, mailboxUsesLiveOwners>>

ReactivateTenant ==
  /\ tenantExists
  /\ ~tenantRegistered
  /\ liveMembers = {}
  /\ tenantRegistered' = TRUE
  /\ LET restoredMembers ==
           IF EnforceCustodyRestoreFilter
           THEN quarantinedMembers \ secretCustodians
           ELSE quarantinedMembers
         restoredOwners ==
           IF EnforceCustodyRestoreFilter
           THEN quarantinedOwners \ secretCustodians
           ELSE quarantinedOwners
     IN
       /\ liveMembers' = restoredMembers
       /\ liveOwners' = restoredOwners
  /\ quarantinedMembers' = {}
  /\ quarantinedOwners' = {}
  /\ liveBackendGrantGen' = quarantinedBackendGrantGen
  /\ quarantinedBackendGrantGen' = 0
  /\ UNCHANGED <<tenantExists, secretCustodians, backendExists, backendGen,
                 pendingWithdrawal, stagedByWithdrawn,
                 mailboxFiled, mailboxPinnedReaders, mailboxUsesLiveOwners>>

\* ---- 2. Quarantine-Aware Tenant Delete & Recreate ----

DeleteTenant ==
  /\ tenantExists
  /\ ~tenantRegistered
  /\ liveMembers = {}
  /\ (EnforceQuarantineTenantDelete =>
        (quarantinedMembers = {} /\ quarantinedBackendGrantGen = 0))
  /\ tenantExists' = FALSE
  /\ UNCHANGED <<tenantRegistered, liveMembers, liveOwners,
                 quarantinedMembers, quarantinedOwners, secretCustodians,
                 backendExists, backendGen, liveBackendGrantGen, quarantinedBackendGrantGen,
                 pendingWithdrawal, stagedByWithdrawn,
                 mailboxFiled, mailboxPinnedReaders, mailboxUsesLiveOwners>>

RecreateTenant ==
  /\ ~tenantExists
  /\ tenantExists' = TRUE
  /\ tenantRegistered' = FALSE
  /\ UNCHANGED <<liveMembers, liveOwners, quarantinedMembers, quarantinedOwners,
                 secretCustodians, backendExists, backendGen,
                 liveBackendGrantGen, quarantinedBackendGrantGen,
                 pendingWithdrawal, stagedByWithdrawn,
                 mailboxFiled, mailboxPinnedReaders, mailboxUsesLiveOwners>>

\* ---- 3. Shared Backend Delete & Recreate While Tenant Suspended ----

DeleteBackend ==
  /\ backendExists
  /\ backendExists' = FALSE
  /\ liveBackendGrantGen' = 0
  /\ quarantinedBackendGrantGen' =
       IF EnforceBackendDeleteQuarantineCleanup THEN 0 ELSE quarantinedBackendGrantGen
  /\ UNCHANGED <<tenantExists, tenantRegistered, liveMembers, liveOwners,
                 quarantinedMembers, quarantinedOwners, secretCustodians,
                 backendGen, pendingWithdrawal, stagedByWithdrawn,
                 mailboxFiled, mailboxPinnedReaders, mailboxUsesLiveOwners>>

RecreateBackend ==
  /\ ~backendExists
  /\ backendGen = 1
  /\ backendExists' = TRUE
  /\ backendGen' = 2
  /\ UNCHANGED <<tenantExists, tenantRegistered, liveMembers, liveOwners,
                 quarantinedMembers, quarantinedOwners, secretCustodians,
                 liveBackendGrantGen, quarantinedBackendGrantGen,
                 pendingWithdrawal, stagedByWithdrawn,
                 mailboxFiled, mailboxPinnedReaders, mailboxUsesLiveOwners>>

\* ---- 4. Pending Withdrawal & Withdrawn-Actor Exclusion ----

StageMemberWithdrawal(actor, target) ==
  /\ actor \in liveOwners \cup quarantinedOwners
  /\ target \in (liveMembers \cup quarantinedMembers)
  /\ actor # target
  /\ (EnforceWithdrawnActorExclusion => actor \notin pendingWithdrawal)
  /\ pendingWithdrawal' = pendingWithdrawal \cup {target}
  /\ stagedByWithdrawn' = (stagedByWithdrawn \/ (actor \in pendingWithdrawal))
  /\ UNCHANGED <<tenantExists, tenantRegistered, liveMembers, liveOwners,
                 quarantinedMembers, quarantinedOwners, secretCustodians,
                 backendExists, backendGen, liveBackendGrantGen, quarantinedBackendGrantGen,
                 mailboxFiled, mailboxPinnedReaders, mailboxUsesLiveOwners>>

CompleteWithdrawalCleanup(target) ==
  /\ target \in pendingWithdrawal
  /\ pendingWithdrawal' = pendingWithdrawal \ {target}
  /\ liveMembers' = liveMembers \ {target}
  /\ liveOwners' = liveOwners \ {target}
  /\ quarantinedMembers' = quarantinedMembers \ {target}
  /\ quarantinedOwners' = quarantinedOwners \ {target}
  /\ UNCHANGED <<tenantExists, tenantRegistered, secretCustodians,
                 backendExists, backendGen, liveBackendGrantGen, quarantinedBackendGrantGen,
                 stagedByWithdrawn, mailboxFiled, mailboxPinnedReaders, mailboxUsesLiveOwners>>

\* ---- 5. Historical Sole-Owner Mailbox Filing & Second-Owner Join ----

FileSoleOwnerMailbox ==
  /\ tenantExists
  /\ tenantRegistered
  /\ ~mailboxFiled
  /\ liveOwners = {"u1"}
  /\ mailboxFiled' = TRUE
  /\ mailboxPinnedReaders' = {"u1"}
  /\ mailboxUsesLiveOwners' = ~PinSoleOwnerFallbackDirect
  /\ UNCHANGED <<tenantExists, tenantRegistered, liveMembers, liveOwners,
                 quarantinedMembers, quarantinedOwners, secretCustodians,
                 backendExists, backendGen, liveBackendGrantGen, quarantinedBackendGrantGen,
                 pendingWithdrawal, stagedByWithdrawn>>

EnrollSecondOwner ==
  /\ tenantExists
  /\ tenantRegistered
  /\ "u1" \in liveOwners
  /\ "u1" \notin pendingWithdrawal
  /\ "u2" \notin pendingWithdrawal
  /\ "u2" \notin secretCustodians
  /\ "u2" \notin liveOwners
  /\ liveMembers' = liveMembers \cup {"u2"}
  /\ liveOwners' = liveOwners \cup {"u2"}
  /\ UNCHANGED <<tenantExists, tenantRegistered, quarantinedMembers, quarantinedOwners,
                 secretCustodians, backendExists, backendGen,
                 liveBackendGrantGen, quarantinedBackendGrantGen,
                 pendingWithdrawal, stagedByWithdrawn,
                 mailboxFiled, mailboxPinnedReaders, mailboxUsesLiveOwners>>

Next ==
  \/ SuspendTenant
  \/ \E u \in Users : GrantRuntimeCustody(u)
  \/ ReactivateTenant
  \/ DeleteTenant
  \/ RecreateTenant
  \/ DeleteBackend
  \/ RecreateBackend
  \/ \E a, t \in Users : StageMemberWithdrawal(a, t)
  \/ \E t \in Users : CompleteWithdrawalCleanup(t)
  \/ FileSoleOwnerMailbox
  \/ EnrollSecondOwner

Spec == Init /\ [][Next]_vars

\* ---- Safety Invariants ----

NoCustodianTenantOverlap ==
  (liveMembers \cap secretCustodians) = {}

NoOrphanedQuarantineHijack ==
  ~tenantExists => (quarantinedMembers = {} /\ quarantinedBackendGrantGen = 0)

NoStaleBackendGrantReuse ==
  backendExists => (liveBackendGrantGen = 0 \/ liveBackendGrantGen = backendGen)

NoWithdrawnActorStaging ==
  ~stagedByWithdrawn

EffectiveMailboxReaders ==
  IF mailboxUsesLiveOwners THEN liveOwners ELSE mailboxPinnedReaders

NoHistoricalMailboxWidening ==
  mailboxFiled => ("u2" \notin EffectiveMailboxReaders)

====
