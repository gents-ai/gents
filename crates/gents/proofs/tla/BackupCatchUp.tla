---- MODULE BackupCatchUp ----
\* lean: DeviceSwitch.tryFollow
\* crates: gents-shared-home
EXTENDS LeanDecision_DeviceSwitch, Naturals

\* The original holder is gone. A backup may learn its successor's
\* address before or after takeover. A signed standing reply sampled
\* before an address change or before installation can arrive late.
\* Once the transition settles, a reachable, responding holder and
\* successful Vera verification must suffice without another election.
CONSTANTS RelayCertificate, CheckJournal
VARIABLES installed, address, journal, pending, accepted
vars == <<installed, address, journal, pending, accepted>>

Init ==
  /\ installed = FALSE
  /\ address = FALSE
  /\ journal = TRUE
  /\ pending = "none"
  /\ accepted = FALSE

Install ==
  /\ ~installed
  /\ installed' = TRUE
  /\ UNCHANGED <<address, journal, pending, accepted>>

LearnAddress ==
  /\ ~address
  /\ address' = TRUE
  /\ UNCHANGED <<installed, journal, pending, accepted>>

Settle ==
  /\ journal
  /\ journal' = FALSE
  /\ UNCHANGED <<installed, address, pending, accepted>>

Probe ==
  /\ pending = "none" /\ ~accepted
  /\ pending' = IF installed /\ address /\ RelayCertificate THEN "holder" ELSE "empty"
  /\ UNCHANGED <<installed, address, journal, accepted>>

Receive ==
  /\ pending # "none"
  /\ accepted' = tryFollow(pending = "holder", pending = "holder", ~accepted, ~CheckJournal \/ ~journal)
  /\ pending' = "none"
  /\ UNCHANGED <<installed, address, journal>>

Next == Install \/ LearnAddress \/ Settle \/ Probe \/ Receive
Spec == Init /\ [][Next]_vars
  /\ WF_vars(Install) /\ WF_vars(LearnAddress) /\ WF_vars(Settle)
  /\ WF_vars(Probe) /\ WF_vars(Receive)

SettledOnly == accepted => installed /\ address /\ ~journal
CatchesUp == <>accepted
====
