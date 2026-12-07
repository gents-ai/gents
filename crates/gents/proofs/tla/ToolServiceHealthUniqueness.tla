---- MODULE ToolServiceHealthUniqueness ----
\* lean: none
\* crates: gents-protocol, gents-store, gents-tools
\* models: TransactionFence.a_unique_index_fences_twin_arrivals, TransactionFence.a_filtered_read_does_not_fence_an_arrival
\* Two creates of the same pair may both observe absence before either
\* transaction commits. DefraDB fences their inserts at the index. A write
\* with either component changed has a different unique key. A partitioned
\* replica cannot merge a health document into a runtime-local collection.
EXTENDS Naturals

CONSTANTS UniqueIndex, Branchable

Writers == 1..4
Node(w) == IF w = 3 THEN "b" ELSE "a"
Service(w) == IF w = 4 THEN "two" ELSE "one"
Key(w) == <<Node(w), Service(w)>>

VARIABLES started, finished, rows
vars == <<started, finished, rows>>

Init == /\ started = {}
        /\ finished = {}
        /\ rows = {}

Begin(w) == /\ w \notin started
            /\ started' = started \cup {w}
            /\ UNCHANGED <<finished, rows>>

Commit(w) == /\ w \in started \ finished
             /\ finished' = finished \cup {w}
             /\ rows' = IF UniqueIndex /\ (\E existing \in rows: Key(existing) = Key(w))
                        THEN rows ELSE rows \cup {w}
             /\ UNCHANGED started

Merge == /\ Branchable
         /\ 1 \in rows
         /\ 2 \notin rows
         /\ rows' = rows \cup {2}
         /\ UNCHANGED <<started, finished>>

Next == (\E w \in Writers: Begin(w) \/ Commit(w)) \/ Merge
Spec == Init /\ [][Next]_vars

NoTwins == \A a, b \in rows: Key(a) = Key(b) => a = b
DistinctScopesCommit == finished \cap {3, 4} \subseteq rows

====
