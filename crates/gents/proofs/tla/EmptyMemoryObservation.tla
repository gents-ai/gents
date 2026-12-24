---- MODULE EmptyMemoryObservation ----
\* lean: none
\* crates: gents-tools
\* An empty-store injection and its observer share a process. An unrelated
\* test may finish loading the process-wide embedder at any time, including
\* before the empty probe. With a fresh process only the observer's injection
\* can warm its cell. Eager models an actual load on that path as a control.
EXTENDS Naturals
CONSTANTS Isolated, Eager
VARIABLES phase, warmed, observedCold
vars == <<phase, warmed, observedCold>>
Observer == IF Isolated THEN "child" ELSE "suite"

Init == /\ phase = "start" /\ warmed = {} /\ observedCold = TRUE

OtherLoad ==
    /\ "suite" \notin warmed
    /\ warmed' = warmed \cup {"suite"}
    /\ UNCHANGED <<phase, observedCold>>

EmptyProbe ==
    /\ phase = "start" /\ phase' = "empty"
    /\ UNCHANGED <<warmed, observedCold>>

Inject ==
    /\ phase = "empty" /\ phase' = "returned"
    /\ warmed' = IF Eager THEN warmed \cup {Observer} ELSE warmed
    /\ UNCHANGED observedCold

Observe ==
    /\ phase = "returned" /\ phase' = "done"
    /\ observedCold' = (Observer \notin warmed)
    /\ UNCHANGED warmed

Next == OtherLoad \/ EmptyProbe \/ Inject \/ Observe
Spec == Init /\ [][Next]_vars
StillCold == phase = "done" => observedCold
====
