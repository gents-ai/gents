---- MODULE CliStartupObservation ----
\* lean: none
\* crates: gents-cli, gents-host
\* serve.rs binds and releases its preflight listener before starting HTTP.
\* A TCP connect can land at either bind. Only this child's stdout record
\* identifies the server whose GraphQL endpoint the fixture will query.
CONSTANT ObserveChild
VARIABLES phase, observed
vars == <<phase, observed>>

Init == /\ phase = "starting" /\ observed = FALSE
Start(from, to) == /\ phase = from /\ phase' = to /\ UNCHANGED observed
Observe == /\ ~observed
           /\ IF ObserveChild THEN phase = "announced"
              ELSE phase \in {"preflight", "listening", "announced"}
           /\ observed' = TRUE /\ UNCHANGED phase
Next == Start("starting", "preflight") \/ Start("preflight", "released")
        \/ Start("released", "listening") \/ Start("listening", "announced") \/ Observe
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)
OwnServerListening == observed => phase \in {"listening", "announced"}
ObserverCompletes == <>observed
====
