---- MODULE OfflineRecovery ----
\* lean: DeviceRole.activeNeedsRecord, DeviceRole.mayJournalRecovery
\* crates: gents-shared-home, gents-store
EXTENDS LeanDecision_DeviceRole, Integers

\* A surviving device can be the original creator or a paired member. Its
\* certified committee may advance from an unlisted or unverified cut to
\* an eligible cut in the same term. The account records at most one cut
\* for that term. The host can crash after recording a pending activation,
\* before or after Vera durably installs the certificate.
CONSTANTS CheckVoter, ReopenRecord
VARIABLES joined, cut, voter, journal, pending, installed, pc
vars == <<joined, cut, voter, journal, pending, installed, pc>>

Init ==
  /\ joined \in BOOLEAN
  /\ cut = 0
  /\ voter \in {"unverified", "not_listed", "listed"}
  /\ journal = -1
  /\ pending = FALSE
  /\ installed = FALSE
  /\ pc = "propose"

Advance ==
  /\ pc = "propose" /\ cut = 0 /\ voter # "listed"
  /\ cut' = 1 /\ voter' = "listed"
  /\ UNCHANGED <<joined, journal, pending, installed, pc>>

Journal ==
  /\ pc = "propose"
  /\ (~CheckVoter \/ mayJournalRecovery(voter))
  /\ journal \in {-1, cut}
  /\ journal' = cut /\ pc' = "begin"
  /\ UNCHANGED <<joined, cut, voter, pending, installed>>

Begin ==
  /\ pc = "begin"
  /\ pending' = TRUE /\ pc' = "install"
  /\ UNCHANGED <<joined, cut, voter, journal, installed>>

Install ==
  /\ pc = "install" /\ voter = "listed"
  /\ installed' = TRUE /\ pc' = "finish"
  /\ UNCHANGED <<joined, cut, voter, journal, pending>>

Refused ==
  /\ pc = "install" /\ voter # "listed"
  /\ pending' = FALSE /\ pc' = "propose"
  /\ UNCHANGED <<joined, cut, voter, journal, installed>>

Crash ==
  /\ pc \in {"install", "finish"}
  /\ pc' = "restart"
  /\ UNCHANGED <<joined, cut, voter, journal, pending, installed>>

Restart ==
  /\ pc = "restart"
  /\ IF (IF ReopenRecord THEN activeNeedsRecord(joined, pending) ELSE joined)
        THEN /\ pc' = IF installed THEN "finish" ELSE "propose"
             /\ pending' = installed
        ELSE /\ pc' = "blocked" /\ UNCHANGED pending
  /\ UNCHANGED <<joined, cut, voter, journal, installed>>

Finish ==
  /\ pc = "finish"
  /\ pending' = FALSE /\ pc' = "done"
  /\ UNCHANGED <<joined, cut, voter, journal, installed>>

Next == Advance \/ Journal \/ Begin \/ Install \/ Refused \/ Crash \/ Restart \/ Finish
Spec == Init /\ [][Next]_vars
NoIneligibleVote == journal = -1 \/ (journal = cut /\ voter = "listed")
NoBlockedRestart == pc # "blocked"
====
