---- MODULE TermApproval ----
\* lean: TermApproval.approvers, TermApproval.afterRefusal
\* crates: gents-shared-home
EXTENDS LeanDecision_TermApproval, Naturals

\* A host switches a shared home's active device to the successor `in`.
\* With the outgoing device `out` at hand (a handover) the two devices
\* approve the change; without it (`out` is lost) the account key does. Each
\* device approves one change per term and stores it before it signs. The
\* successor may hold an approval of another change for the term the switch
\* names, from an attempt that never certified. The outgoing device approves
\* only the change it announced. The account key approves any change; without
\* `out` it approves the change the successor names for itself.
\*
\* Safeguards, each removed by one constant:
\*   NextTerm  a refusal for another change of the term moves the switch to
\*             the next term; without it the same change is asked again;
\*   Route     the approvers follow `approvers`; without it the devices are
\*             asked although `out` is not at hand.

CONSTANTS OutAtHand, AccountHeld, NextTerm, Route, MaxAsks

None == <<0, "none">>

VARIABLES approved, change, pc, asks
vars == <<approved, change, pc, asks>>

Devices == {"out", "in"}

Init ==
  /\ approved \in {[d \in Devices |-> None],
                   [d \in Devices |-> IF d = "in" THEN <<1, "takeover">> ELSE None]}
  /\ change = <<1, "handover">>
  /\ pc = "start"
  /\ asks = 0

Route_ == IF Route THEN approvers(OutAtHand) ELSE "devices"

\* The account key certifies the change the successor names for itself, as
\* vera.rs `takeover_change` does: the change it approved for a term at or
\* above the next one, or the next term.
Start ==
  /\ pc = "start"
  /\ IF Route_ = "devices"
       THEN pc' = "ask_out" /\ UNCHANGED change
       ELSE /\ pc' = "by_account"
            /\ change' = IF approved["in"] = None THEN <<1, "takeover">> ELSE approved["in"]
  /\ UNCHANGED <<approved, asks>>

\* A device at hand approves a change when it approved none for the term,
\* or this one.
Approves(d) == approved[d] = None \/ approved[d] = change \/ approved[d][1] < change[1]

AskOut ==
  /\ pc = "ask_out"
  /\ IF OutAtHand /\ Approves("out")
       THEN /\ approved' = [approved EXCEPT !["out"] = change]
            /\ pc' = "ask_in"
       ELSE /\ pc' = "stuck"
            /\ UNCHANGED approved
  /\ UNCHANGED <<change, asks>>

Refused ==
  LET next == afterRefusal("approved_other", AccountHeld) IN
  IF ~NextTerm
    THEN /\ asks < MaxAsks
         /\ asks' = asks + 1
         /\ pc' = "ask_in"
         /\ UNCHANGED change
    ELSE /\ UNCHANGED asks
         /\ IF next = "next_term_by_account"
              THEN /\ change' = <<approved["in"][1] + 1, "handover">>
                   /\ pc' = "by_account"
              ELSE /\ pc' = "resumed"
                   /\ UNCHANGED change

AskIn ==
  /\ pc = "ask_in"
  /\ IF Approves("in")
       THEN /\ approved' = [approved EXCEPT !["in"] = change]
            /\ pc' = "done"
            /\ UNCHANGED <<change, asks>>
       ELSE /\ UNCHANGED approved
            /\ Refused

ByAccount ==
  /\ pc = "by_account"
  /\ pc' = IF AccountHeld THEN "done" ELSE "resumed"
  /\ UNCHANGED <<approved, change, asks>>

Next == Start \/ AskOut \/ AskIn \/ ByAccount
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

\* A certified change's term is above every other change a device approved
\* for it: the switch never contradicts an approval a device gave.
NoContradiction ==
  pc = "done" => \A d \in Devices :
    approved[d] = None \/ approved[d] = change \/ approved[d][1] < change[1]
\* The switch ends: certified, or given up and the outgoing device resumed.
Concludes == <>(pc \in {"done", "resumed"})
\* With the account key at hand the switch is certified.
Certifies == AccountHeld => <>(pc = "done")
====
