---- MODULE DeviceTakeoverRace ----
\* lean: TermApproval.approvers
\* crates: gents-store, gents-p2p
EXTENDS LeanDecision_TermApproval

\* The old active device is unreachable. Asymmetric observations can send
\* both backups into the device-approved path. Each proposes itself for
\* the same term, with the cut fixed per candidate. A vote represents Vera
\* persisting approval of that exact change before signing it, and persists
\* independently of which candidate installs a certificate first. This
\* models one term and excludes account approval and later-term convergence.

CONSTANT OneChangePerTerm
Devices == {"A", "B"}

VARIABLES proposed, approved, certified, active
vars == <<proposed, approved, certified, active>>

Init ==
  /\ proposed = {}
  /\ approved = [d \in Devices |-> {}]
  /\ certified = {}
  /\ active = {}

Propose(candidate) ==
  /\ candidate \notin proposed
  /\ approvers(TRUE) = "devices"
  /\ proposed' = proposed \cup {candidate}
  /\ UNCHANGED <<approved, certified, active>>

Approve(signer, candidate) ==
  /\ candidate \in proposed
  /\ candidate \notin approved[signer]
  /\ ~OneChangePerTerm \/ approved[signer] = {}
  /\ approved' = [approved EXCEPT ![signer] = @ \cup {candidate}]
  /\ UNCHANGED <<proposed, certified, active>>

Certify(candidate) ==
  /\ candidate \notin certified
  /\ \A signer \in Devices : candidate \in approved[signer]
  /\ certified' = certified \cup {candidate}
  /\ UNCHANGED <<proposed, approved, active>>

Install(candidate) ==
  /\ candidate \in certified \ active
  /\ active' = active \cup {candidate}
  /\ UNCHANGED <<proposed, approved, certified>>

Next ==
  \E candidate \in Devices :
    Propose(candidate) \/ Certify(candidate) \/ Install(candidate)
    \/ (\E signer \in Devices : Approve(signer, candidate))

Spec == Init /\ [][Next]_vars
OneCertifiedHolder == certified # Devices
OneActiveHolder == active # Devices
NoInstalledHolder == active = {}
====
