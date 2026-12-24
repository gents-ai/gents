---- MODULE SettlementRevocation ----
\* lean: Identity.EnrollmentGrant.settlementStep, Identity.EnrollmentGrant.restorationStep
\* crates: gents-store
\* models: Identity.EnrollmentGrant.revokeBy, Identity.EnrollmentGrant.settle, Identity.EnrollmentGrant.restoreBy, Identity.EnrollmentGrant.grantOther
(***************************************************************************)
(* The owner's owed-settlement pass while a member's enrollment is revoked *)
(* or a manager grants the member Node `administrator` deliberately. The   *)
(* interleaving with an approval is `SettlementApproval`.                  *)
(*                                                                          *)
(* A member starts either approved over an owed removal (a live receipt    *)
(* accounts for the relation and its restoration is owed) or withdrawn     *)
(* with the removal owed. Each step is one atomic read or write:           *)
(*                                                                          *)
(* - the pass (`settle_owed_withdrawals`) reads the receipts, observes the  *)
(*   relation and decides (Lean `restorationStep`), adds the relation,     *)
(*   closes the restoration, then settles what its read owed (Lean         *)
(*   `settlementStep`);                                                    *)
(* - an approver's revocation (`withdraw_as`) removes the relation and then *)
(*   retires the receipt;                                                  *)
(* - the runtime's own revocation (`retire_owing_in_txn`) retires the      *)
(*   receipt and owes the removal in one transaction. It takes no part in  *)
(*   the client access gate;                                               *)
(* - a deliberate grant adds the relation and then closes the owed removal. *)
(*                                                                          *)
(* `Gated`: the pass, the approver's revocation and the deliberate grant   *)
(* each run whole under the node's `client_access_gate`. `Accounted`: a    *)
(* revocation closes the restoration of the relation it withdraws, and the *)
(* pass restores only what a live receipt accounts for. `AddTakesOver`:    *)
(* the pass's own add would close an owed removal, as a deliberate grant   *)
(* does.                                                                   *)
(***************************************************************************)
EXTENDS Naturals, LeanDecision_Identity_EnrollmentGrant

CONSTANTS Gated, Accounted, AddTakesOver

VARIABLES held, live, owed, restore, gate, pass, read, passes, direct, granter
vars == <<held, live, owed, restore, gate, pass, read, passes, direct, granter>>

TypeOK ==
  /\ held \in BOOLEAN /\ live \in BOOLEAN /\ owed \in BOOLEAN /\ restore \in BOOLEAN
  /\ gate \in {"free", "pass", "direct", "granter"}
  /\ pass \in {"idle", "read", "restore", "clear", "settle", "close"}
  /\ read \in [owed : BOOLEAN, live : BOOLEAN, restore : BOOLEAN]
  /\ passes \in 0..2
  /\ direct \in {"idle", "removing", "retiring", "done"}
  /\ granter \in {"none", "idle", "adding", "closing", "done"}

Init ==
  /\ held \in BOOLEAN
  /\ \/ live = TRUE /\ owed = FALSE /\ restore = TRUE /\ granter = "none"
     \/ live = FALSE /\ owed = TRUE /\ restore = FALSE /\ granter = "idle"
  /\ gate = "free" /\ pass = "idle" /\ passes = 0 /\ direct = "idle"
  /\ read = [owed |-> FALSE, live |-> FALSE, restore |-> FALSE]

Enter(actor) == IF Gated THEN gate = "free" /\ gate' = actor ELSE UNCHANGED gate
Leave == gate' = "free"

PassRead ==
  /\ pass = "idle" /\ passes < 2
  /\ Enter("pass")
  /\ read' = [owed |-> owed, live |-> live, restore |-> restore]
  /\ pass' = "read" /\ passes' = passes + 1
  /\ UNCHANGED <<held, live, owed, restore, direct, granter>>

PassObserve ==
  /\ pass = "read"
  /\ pass' = IF ~read.restore THEN "settle"
             ELSE IF restorationStep(read.owed, held, read.live \/ ~Accounted) = "restore"
             THEN "restore" ELSE "clear"
  /\ UNCHANGED <<held, live, owed, restore, gate, read, passes, direct, granter>>

PassRestore ==
  /\ pass = "restore"
  /\ held' = TRUE /\ pass' = "clear"
  /\ owed' = (owed /\ ~AddTakesOver)
  /\ UNCHANGED <<live, restore, gate, read, passes, direct, granter>>

PassClear ==
  /\ pass = "clear"
  /\ restore' = FALSE /\ pass' = "settle"
  /\ UNCHANGED <<held, live, owed, gate, read, passes, direct, granter>>

PassSettle ==
  /\ pass = "settle"
  /\ CASE settlementStep(read.owed, read.live) = "issue" ->
            held' = FALSE /\ pass' = "close" /\ UNCHANGED gate
       [] settlementStep(read.owed, read.live) = "close" ->
            pass' = "close" /\ UNCHANGED <<held, gate>>
       [] OTHER -> pass' = "idle" /\ Leave /\ UNCHANGED held
  /\ UNCHANGED <<live, owed, restore, read, passes, direct, granter>>

PassClose ==
  /\ pass = "close"
  /\ owed' = FALSE /\ pass' = "idle" /\ Leave
  /\ UNCHANGED <<held, live, restore, read, passes, direct, granter>>

DirectPlan ==
  /\ direct = "idle" /\ live
  /\ Enter("direct")
  /\ direct' = "removing"
  /\ UNCHANGED <<held, live, owed, restore, pass, read, passes, granter>>

DirectRemove ==
  /\ direct = "removing"
  /\ held' = FALSE /\ direct' = "retiring"
  /\ UNCHANGED <<live, owed, restore, gate, pass, read, passes, granter>>

DirectRetire ==
  /\ direct = "retiring"
  /\ live' = FALSE /\ restore' = (restore /\ ~Accounted)
  /\ direct' = "done" /\ Leave
  /\ UNCHANGED <<held, owed, pass, read, passes, granter>>

NodeRetire ==
  /\ live
  /\ live' = FALSE /\ owed' = TRUE /\ restore' = (restore /\ ~Accounted)
  /\ UNCHANGED <<held, gate, pass, read, passes, direct, granter>>

GrantEnter ==
  /\ granter = "idle"
  /\ Enter("granter")
  /\ granter' = "adding"
  /\ UNCHANGED <<held, live, owed, restore, pass, read, passes, direct>>

GrantAdd ==
  /\ granter = "adding"
  /\ held' = TRUE /\ granter' = "closing"
  /\ UNCHANGED <<live, owed, restore, gate, pass, read, passes, direct>>

GrantClose ==
  /\ granter = "closing"
  /\ owed' = FALSE /\ granter' = "done" /\ Leave
  /\ UNCHANGED <<held, live, restore, pass, read, passes, direct>>

Next ==
  \/ PassRead \/ PassObserve \/ PassRestore \/ PassClear \/ PassSettle \/ PassClose
  \/ DirectPlan \/ DirectRemove \/ DirectRetire
  \/ NodeRetire
  \/ GrantEnter \/ GrantAdd \/ GrantClose

Spec == Init /\ [][Next]_vars

Quiet ==
  /\ pass = "idle" /\ direct \in {"idle", "done"} /\ granter \in {"none", "idle", "done"}

\* A member holds the relation only by a live receipt or a deliberate grant,
\* or while its removal is owed.
NoUnaccountedAdministration == Quiet => (held => (live \/ owed \/ granter = "done"))

\* A deliberate grant is never undone by a pass that was in flight.
DeliberateGrantStays == (Quiet /\ granter = "done") => (held /\ ~owed)

\* An approved member holds the relation or is owed its restoration.
NeverSilentlyLost == (Quiet /\ live) => (held \/ restore)
====
