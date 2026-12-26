---- MODULE SharedHomeWorkers ----
\* lean: none
\* crates: gents-shared-home
EXTENDS Naturals, FiniteSets

\* nextest --test-threads 8. Each running fixture owns its four nuclei
\* workers through teardown. A replicated fence can already be visible
\* when the former holder starts its separate authenticated head query.
\* Check worker accounting at that query, not a wall-clock latency bound.
CONSTANT Slots
Tests == {"account", "catchup", "takeover"}
VARIABLES live, done, read
vars == <<live, done, read>>
Init == /\ live = {} /\ done = {} /\ read = "waiting"

Launch(t) ==
    /\ t \notin live \cup done
    /\ (Cardinality(live) + 1) * Slots <= 8
    /\ live' = live \cup {t}
    /\ UNCHANGED <<done, read>>

Open ==
    /\ "account" \in live /\ read = "waiting"
    /\ read' = "query"
    /\ UNCHANGED <<live, done>>

Reply ==
    /\ read = "query"
    /\ read' = "verified"
    /\ UNCHANGED <<live, done>>

Exit(t) ==
    /\ t \in live
    /\ t # "account" \/ read = "verified"
    /\ live' = live \ {t}
    /\ done' = done \cup {t}
    /\ UNCHANGED read

Next == Open \/ Reply \/ (\E t \in Tests : Launch(t) \/ Exit(t))
Spec == Init /\ [][Next]_vars
QueryWithinBudget == read = "query" => Cardinality(live) * 4 <= 8
====
