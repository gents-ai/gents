---- MODULE TermApproval ----
\* lean: TermApproval.approvers, TermApproval.afterRefusal, DeviceChannel.approvalNames
\* crates: gents-shared-home
\* models: TermApproval.enoughApprovals
EXTENDS LeanDecision_TermApproval, LeanDecision_DeviceChannel, Naturals, FiniteSets

\* The incumbent out nominates in to all listed devices at its cut. Vera
\* supplies Required, a majority of the four devices. The receiver admits
\* the incumbent's nomination even if it names a third-party successor.
\* Each device records one approval per term before sending its answer.
\* Two backups may have approved another change for a term that never
\* certified. A sufficient set of approvals certifies; a conflict that
\* prevents the classical quorum requires a later term signed by the account.
\* A hybrid quorum shortfall resumes even when the account is held.

CONSTANTS OutAtHand, AccountHeld, NextTerm, Route, MaxAsks, Nomination, Required, Scheme, RespectScheme

None == <<0, "none">>
Devices == {"out", "in", "peer1", "peer2"}

VARIABLES approved, change, pc, asks, asked
vars == <<approved, change, pc, asks, asked>>

Init ==
  /\ approved \in {[d \in Devices |-> None],
                   [d \in Devices |-> IF d \in {"in", "peer1"} THEN <<1, "takeover">> ELSE None]}
  /\ change = <<1, "handover">>
  /\ pc = "start"
  /\ asks = 0
  /\ asked = {}

Route_ == IF Route THEN approvers(OutAtHand) ELSE "devices"

Start ==
  /\ pc = "start"
  /\ IF Route_ = "devices"
       THEN pc' = "ask_out" /\ UNCHANGED change
       ELSE /\ pc' = "by_account"
            /\ change' = IF approved["in"] = None THEN <<1, "takeover">> ELSE approved["in"]
  /\ UNCHANGED <<approved, asks, asked>>

Approves(d) == approved[d] = None \/ approved[d] = change \/ approved[d][1] < change[1]
Accepted(d) == approvalNames(FALSE, d = "in", Nomination, TRUE)
Approvals == {d \in asked : approved[d] = change}
enoughApprovals(required, received) == received >= required

AskOut ==
  /\ pc = "ask_out"
  /\ IF OutAtHand /\ Approves("out")
       THEN /\ approved' = [approved EXCEPT !["out"] = change]
            /\ asked' = {"out"}
            /\ pc' = "ask_peers"
       ELSE /\ pc' = "stuck"
            /\ UNCHANGED <<approved, asked>>
  /\ UNCHANGED <<change, asks>>

AskPeer == \E d \in Devices \ asked :
  /\ pc = "ask_peers"
  /\ ~enoughApprovals(Required, Cardinality(Approvals))
  /\ asked' = asked \cup {d}
  /\ approved' = IF Accepted(d) /\ Approves(d) THEN [approved EXCEPT ![d] = change] ELSE approved
  /\ UNCHANGED <<pc, change, asks>>

Certify ==
  /\ pc = "ask_peers"
  /\ enoughApprovals(Required, Cardinality(Approvals))
  /\ pc' = "done"
  /\ UNCHANGED <<change, approved, asked, asks>>

Refused ==
  /\ pc = "ask_peers"
  /\ asked = Devices
  /\ ~enoughApprovals(Required, Cardinality(Approvals))
  /\ LET conflict == \E d \in Devices : Accepted(d) /\ ~Approves(d)
         next == afterRefusal(IF RespectScheme THEN Scheme ELSE "classical",
                              IF conflict THEN "approved_other" ELSE "other", AccountHeld)
     IN IF ~NextTerm /\ conflict
          THEN /\ asks < MaxAsks
               /\ asks' = asks + 1
               /\ asked' = {"out"}
               /\ UNCHANGED <<pc, change>>
          ELSE /\ UNCHANGED <<asks, asked>>
               /\ IF next = "next_term_by_account"
                    THEN /\ change' = <<2, "handover">>
                         /\ pc' = "by_account"
                    ELSE /\ pc' = "resumed"
                         /\ UNCHANGED change
  /\ UNCHANGED approved

ByAccount ==
  /\ pc = "by_account"
  /\ pc' = IF AccountHeld THEN "done_account" ELSE "resumed"
  /\ UNCHANGED <<approved, change, asks, asked>>

Next == Start \/ AskOut \/ AskPeer \/ Certify \/ Refused \/ ByAccount
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

\* Device certification has the required quorum, and account certification
\* follows an operator approval. Each device signs at most one change per term.
NoContradiction ==
  /\ (pc = "done" => enoughApprovals(Required, Cardinality(Approvals)))
  /\ (pc = "done_account" => AccountHeld /\ \A d \in Devices :
      approved[d] = None \/ approved[d] = change \/ approved[d][1] < change[1])
Concludes == <>(pc \in {"done", "done_account", "resumed"})
NoHybridOverride == (Scheme = "hybrid" /\ OutAtHand) => pc # "done_account"
Certifies == (AccountHeld /\ (Scheme = "classical" \/ ~OutAtHand)) =>
  <>(pc \in {"done", "done_account"})
====
