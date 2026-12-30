---- MODULE EnrollmentLevelSafety ----
\* lean: Identity.EnrollmentGrant.settlementStep, Identity.EnrollmentGrant.permissionGrantAdmitted
\* crates: gents-store, gents-p2p
\* models: Identity.EnrollmentGrant.oweRevoke, Identity.EnrollmentGrant.settle, Identity.EnrollmentGrant.grant
(***************************************************************************)
(* Multi-relation enrollment levels, shared native permissions vs distinct *)
(* DAC relations, partial removal during settlement, and approval-vs-      *)
(* denial races (gents#5121).                                              *)
(*                                                                          *)
(* A member starts with a live participant receipt (`partLive`) accounting *)
(* for `agentA` and shared native permissions (`heldPerms`). An operator   *)
(* upgrade (`op`) wants `nodeAdmin` and `heldPerms`. Three concurrent      *)
(* actors operate on the node:                                             *)
(*                                                                          *)
(* - Approver (`grant_serialized`): acquires `client_access_gate`, checks  *)
(*   that `op` is not already denied, records `opLive`, issues `nodeAdmin` *)
(*   and `heldPerms`, then releases the gate.                              *)
(* - Denier (`decide_request_inner` / `finish_grant_withdrawal`): marks    *)
(*   `opDenied`, retires `opLive`, marks `opOwed`, and (when               *)
(*   `SuspendPermissions` holds) revokes `heldPerms` immediately even      *)
(*   though `partLive` survives.                                           *)
(* - Settler (`settle_member`): acquires `client_access_gate`, removes     *)
(*   `nodeAdmin` (which may fail mid-pass when `PartialRemoveFails`),      *)
(*   closes `opOwed` only when removal succeeded (`FailClosedPartial`),    *)
(*   and restores `heldPerms` for the surviving `partLive` receipt once    *)
(*   `opOwed` is cleared.                                                  *)
(***************************************************************************)
EXTENDS LeanDecision_Identity_EnrollmentGrant

CONSTANTS SuspendPermissions, GateDenial, FailClosedPartial

VARIABLES
  heldAdmin, heldAgentA, heldPerms,
  partLive, opLive, opOwed, opDenied,
  gate, approver, denier, settler, settlerRemoved

vars == <<
  heldAdmin, heldAgentA, heldPerms,
  partLive, opLive, opOwed, opDenied,
  gate, approver, denier, settler, settlerRemoved
>>

TypeOK ==
  /\ heldAdmin \in BOOLEAN /\ heldAgentA \in BOOLEAN /\ heldPerms \in BOOLEAN
  /\ partLive \in BOOLEAN /\ opLive \in BOOLEAN /\ opOwed \in BOOLEAN /\ opDenied \in BOOLEAN
  /\ gate \in {"free", "approver", "denier", "settler"}
  /\ approver \in {"idle", "checked", "recorded", "issued_admin", "done"}
  /\ denier \in {"idle", "marked", "done"}
  /\ settler \in {"idle", "read", "removed", "closed", "done"}
  /\ settlerRemoved \in BOOLEAN

Init ==
  /\ heldAdmin = FALSE /\ heldAgentA = TRUE /\ heldPerms = TRUE
  /\ partLive = TRUE /\ opLive = FALSE /\ opOwed = FALSE /\ opDenied = FALSE
  /\ gate = "free"
  /\ approver = "idle" /\ denier = "idle" /\ settler = "idle"
  /\ settlerRemoved = FALSE

ApproverEnter ==
  /\ approver = "idle" /\ gate = "free"
  /\ IF opDenied
       THEN approver' = "done" /\ gate' = "free"
       ELSE approver' = "checked" /\ gate' = "approver"
  /\ UNCHANGED <<heldAdmin, heldAgentA, heldPerms, partLive, opLive, opOwed, opDenied,
                 denier, settler, settlerRemoved>>

ApproverRecord ==
  /\ approver = "checked"
  /\ opLive' = TRUE
  /\ approver' = "recorded"
  /\ UNCHANGED <<heldAdmin, heldAgentA, heldPerms, partLive, opOwed, opDenied,
                 gate, denier, settler, settlerRemoved>>

ApproverIssueAdmin ==
  /\ approver = "recorded"
  /\ heldAdmin' = TRUE
  /\ approver' = "issued_admin"
  /\ UNCHANGED <<heldAgentA, heldPerms, partLive, opLive, opOwed, opDenied,
                 gate, denier, settler, settlerRemoved>>

ApproverIssuePerms ==
  /\ approver = "issued_admin"
  /\ IF permissionGrantAdmitted(opOwed) THEN heldPerms' = TRUE ELSE UNCHANGED heldPerms
  /\ approver' = "done"
  /\ gate' = "free"
  /\ UNCHANGED <<heldAdmin, heldAgentA, partLive, opLive, opOwed, opDenied,
                 denier, settler, settlerRemoved>>

DenierMark ==
  /\ denier = "idle"
  /\ IF GateDenial THEN gate = "free" /\ gate' = "denier" ELSE UNCHANGED gate
  /\ opDenied' = TRUE
  /\ denier' = "marked"
  /\ UNCHANGED <<heldAdmin, heldAgentA, heldPerms, partLive, opLive, opOwed,
                 approver, settler, settlerRemoved>>

DenierWithdraw ==
  /\ denier = "marked"
  /\ IF opLive
       THEN /\ opLive' = FALSE
            /\ opOwed' = TRUE
            /\ IF SuspendPermissions THEN heldPerms' = FALSE ELSE UNCHANGED heldPerms
       ELSE UNCHANGED <<opLive, opOwed, heldPerms>>
  /\ denier' = "done"
  /\ IF GateDenial THEN gate' = "free" ELSE UNCHANGED gate
  /\ UNCHANGED <<heldAdmin, heldAgentA, partLive, opDenied, approver, settler, settlerRemoved>>

SettlerEnter ==
  /\ settler = "idle" /\ gate = "free" /\ opOwed
  /\ IF settlementStep(opOwed, opLive) = "issue"
       THEN settler' = "read" /\ gate' = "settler"
       ELSE settler' = "done" /\ gate' = "free"
  /\ settlerRemoved' = FALSE
  /\ UNCHANGED <<heldAdmin, heldAgentA, heldPerms, partLive, opLive, opOwed, opDenied,
                 approver, denier>>

\* Removing `nodeAdmin` either succeeds or fails partially (e.g. ACP-hidden or transient error).
SettlerRemoveOk ==
  /\ settler = "read"
  /\ heldAdmin' = FALSE
  /\ settlerRemoved' = TRUE
  /\ settler' = "removed"
  /\ UNCHANGED <<heldAgentA, heldPerms, partLive, opLive, opOwed, opDenied,
                 gate, approver, denier>>

SettlerRemovePartialFail ==
  /\ settler = "read"
  /\ settlerRemoved' = FALSE
  /\ settler' = IF FailClosedPartial THEN "idle" ELSE "removed"
  /\ IF FailClosedPartial THEN gate' = "free" ELSE UNCHANGED gate
  /\ UNCHANGED <<heldAdmin, heldAgentA, heldPerms, partLive, opLive, opOwed, opDenied,
                 approver, denier>>

SettlerClose ==
  /\ settler = "removed"
  /\ opOwed' = FALSE
  /\ settler' = "closed"
  /\ UNCHANGED <<heldAdmin, heldAgentA, heldPerms, partLive, opLive, opDenied,
                 gate, approver, denier, settlerRemoved>>

SettlerRestorePerms ==
  /\ settler = "closed"
  /\ IF partLive /\ permissionGrantAdmitted(opOwed)
       THEN heldPerms' = TRUE
       ELSE UNCHANGED heldPerms
  /\ settler' = "done"
  /\ gate' = "free"
  /\ UNCHANGED <<heldAdmin, heldAgentA, partLive, opLive, opOwed, opDenied,
                 approver, denier, settlerRemoved>>

Next ==
  \/ ApproverEnter \/ ApproverRecord \/ ApproverIssueAdmin \/ ApproverIssuePerms
  \/ DenierMark \/ DenierWithdraw
  \/ SettlerEnter \/ SettlerRemoveOk \/ SettlerRemovePartialFail \/ SettlerClose \/ SettlerRestorePerms

Spec == Init /\ [][Next]_vars

Quiet == approver \in {"idle", "done"} /\ denier \in {"idle", "done"} /\ settler \in {"idle", "done"}

\* While `op` owes removal of `nodeAdmin` and is not live, the member never holds
\* effective Node administration (both `nodeAdmin` and active native permissions).
NoEffectiveExcessAuthority == (opOwed /\ ~opLive) => ~(heldAdmin /\ heldPerms)

\* Once quiet after a denial, `op` never retains a live receipt or effective Node admin.
NoDeniedGrantRetained == (Quiet /\ opDenied) => (~opLive /\ ~(heldAdmin /\ heldPerms))

\* Once settled with no live operator receipt and no owed removal, `nodeAdmin` is absent.
NoUnaccountedAdminAfterSettle == (Quiet /\ ~opLive /\ ~opOwed) => ~heldAdmin

\* Once settled after denying `op`, the surviving participant keeps its access.
SurvivingParticipantRestored == (Quiet /\ partLive /\ ~opLive /\ ~opOwed) => (heldAgentA /\ heldPerms)
====
