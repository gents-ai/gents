---- MODULE VeraFixtureIsolation ----
\* lean: none
\* crates: gents-store, gents-shared-home
EXTENDS Naturals
\* nextest holds the fixture's slots from process launch through exit.
\* Only competing jobs in this shard are modelled. Isolation cannot
\* guarantee network latency or exclude an unrelated OS process.
CONSTANT Slots
VARIABLES phase, other
vars == <<phase, other>>
Init == /\ phase = "idle" /\ other = FALSE
Launch == /\ phase = "idle" /\ Slots + (IF other THEN 1 ELSE 0) <= 8
          /\ phase' = "started" /\ UNCHANGED other
Compete == ~other /\ (phase \in {"idle","done"} \/ Slots + 1 <= 8)
Leave == /\ other /\ other' = FALSE /\ UNCHANGED phase
Advance(a,b) == /\ phase = a /\ phase' = b /\ UNCHANGED other
Next == Launch \/ Leave \/ (Compete /\ other' = TRUE /\ UNCHANGED phase)
        \/ Advance("started","released") \/ Advance("released","bound")
        \/ Advance("bound","done") \/ Advance("started","query")
        \/ Advance("query","done")
Spec == Init /\ [][Next]_vars
PortFree == phase = "released" => ~other
ChallengeAlone == phase = "query" => ~other
====
