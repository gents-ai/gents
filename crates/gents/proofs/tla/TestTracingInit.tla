---- MODULE TestTracingInit ----
\* lean: none
\* crates: gents, gents-eval
(* The first fixture with RUST_LOG and the first scoped observer compete
   for the process dispatcher. Once serializes installation. The target
   interest required after installation is checked by EvalBackoffCancel. *)
CONSTANT Shared
VARIABLES installed, completed, rejected

Actors == {"fixture", "observer"}
Init == /\ installed = "none"
        /\ completed = {}
        /\ rejected = FALSE

Initialize(actor) ==
    /\ actor \notin completed
    /\ completed' = completed \cup {actor}
    /\ installed' = IF installed = "none" THEN actor ELSE installed
    /\ rejected' = (installed # "none" /\ ~Shared /\ actor = "observer")

Next == \E actor \in Actors : Initialize(actor)
Spec == Init /\ [][Next]_<<installed, completed, rejected>>
CaptureAvailable == ~rejected
====
