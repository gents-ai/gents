---- MODULE RecoveryRead ----
\* lean: none
\* crates: gents-shared-home
\* Test observation only. A successor announces its address before publication.
\* Its transport can reconnect independently of applying an already received
\* block. A fenced open needs a new round trip to the successor. The observation
\* says nothing about losing the connection after dispatch.
EXTENDS Naturals
CONSTANT ObserveLink
VARIABLES advertised, link, inFlight, applied, dispatched, ready
vars == <<advertised, link, inFlight, applied, dispatched, ready>>
Init == /\ advertised = FALSE /\ link = TRUE /\ inFlight = FALSE /\ applied = FALSE /\ dispatched = FALSE /\ ready = FALSE
Announce == /\ ~advertised /\ link /\ advertised' = TRUE
            /\ UNCHANGED <<link, inFlight, applied, dispatched, ready>>
Receive == /\ advertised /\ link /\ ~inFlight /\ inFlight' = TRUE
           /\ UNCHANGED <<advertised, link, applied, dispatched, ready>>
Apply == /\ inFlight /\ ~applied /\ applied' = TRUE
         /\ UNCHANGED <<advertised, link, inFlight, dispatched, ready>>
Reconnect == /\ link' = ~link
             /\ UNCHANGED <<advertised, inFlight, applied, dispatched, ready>>
Dispatch == /\ applied /\ ~dispatched /\ (~ObserveLink \/ link)
            /\ dispatched' = TRUE /\ ready' = link
            /\ UNCHANGED <<advertised, link, inFlight, applied>>
Next == Announce \/ Receive \/ Apply \/ Reconnect \/ Dispatch
Spec == Init /\ [][Next]_vars
ObservedLiveLink == dispatched => ready
====
