---- MODULE DeviceTakeoverRace ----
\* lean: TermApproval.approvers
\* crates: gents-store, gents-p2p
EXTENDS LeanDecision_TermApproval, FiniteSets, Naturals

\* The old active device is unreachable. Asymmetric observations can send
\* backups into the device-approved path. Each proposes itself for the same
\* term, with the cut fixed per candidate. A vote represents Vera persisting
\* approval of that exact change before signing it, and persists independently
\* of which candidate installs a certificate first. Pinned vera.rs certifies
\* any candidate backed by 2 distinct listed signers; capping shared-home
\* membership at 3 devices (`DeviceList.maxSharedDevices`) guarantees any two
\* 2-device quorums intersect so at most one holder can certify per term.
\* With 4 devices (`MCDeviceTakeoverRaceFourDevices`), two disjoint pairs can
\* certify competing holders even when every signer obeys `OneChangePerTerm`.

CONSTANTS Devices, OneChangePerTerm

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
  /\ Cardinality({signer \in Devices : candidate \in approved[signer]}) >= 2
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
OneCertifiedHolder == Cardinality(certified) <= 1
OneActiveHolder == Cardinality(active) <= 1
NoInstalledHolder == active = {}
====
