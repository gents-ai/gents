---- MODULE HomeReachBind ----
\* lean: HomeReach.restartsFresh
\* crates: gents-shared-home, gents-store, gents-client-ops
EXTENDS LeanDecision_HomeReach, Naturals

\* An open of a shared home whose device nobody dials, beside another program.
\* The home a joining device creates starts its node by the same steps: the
\* port it keeps is the one its request named, which nothing holds for it.
\* The open asks its node for the port the home keeps and the node binds it;
\* the other program takes the port whenever nothing holds it and lets it go
\* again, at any step between the two. A bind refused because the program
\* holds the port is settled by the Lean decision: the open starts its node
\* once more on a port the system picks, which nothing else holds (premise),
\* or ends with the listener named. `Restart` is the safeguard: without it an
\* open ends refused whenever the program takes the port between its steps.

CONSTANT Restart

Dialed == FALSE

VARIABLES holder, asked, phase, starts
vars == <<holder, asked, phase, starts>>

Init ==
  /\ holder = "none"
  /\ asked = "none"
  /\ phase = "idle"
  /\ starts = 0

Ask ==
  /\ phase = "idle"
  /\ asked' = "kept"
  /\ phase' = "asked"
  /\ UNCHANGED <<holder, starts>>

OtherTakes ==
  /\ holder = "none"
  /\ holder' = "other"
  /\ UNCHANGED <<asked, phase, starts>>

OtherReleases ==
  /\ holder = "other"
  /\ holder' = "none"
  /\ UNCHANGED <<asked, phase, starts>>

Bind ==
  /\ phase = "asked"
  /\ starts' = starts + 1
  /\ IF asked = "fresh"
        THEN phase' = "running" /\ UNCHANGED holder
        ELSE IF holder = "none"
                THEN phase' = "running" /\ holder' = "node"
                ELSE phase' = "refused" /\ UNCHANGED holder
  /\ UNCHANGED asked

Settle ==
  /\ phase = "refused"
  /\ IF Restart /\ restartsFresh(asked, Dialed)
        THEN asked' = "fresh" /\ phase' = "asked"
        ELSE phase' = "failed" /\ UNCHANGED asked
  /\ UNCHANGED <<holder, starts>>

Next == Ask \/ OtherTakes \/ OtherReleases \/ Bind \/ Settle

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ holder \in {"none", "other", "node"}
  /\ asked \in {"none", "kept", "fresh"}
  /\ phase \in {"idle", "asked", "refused", "running", "failed"}
  /\ starts \in 0..2

AnUndialedOpenIsNeverRefusedForItsPort == phase # "failed"

AnOpenStartsAtMostTwice == starts <= 2
====
