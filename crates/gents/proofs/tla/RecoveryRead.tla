---- MODULE RecoveryRead ----
\* lean: none
\* crates: gents-shared-home
\* Test observation only. A successor announces its address before publication.
\* Its transport can reconnect independently of applying an already received
\* block. A fenced open needs a new round trip to the successor. The observation
\* says nothing about losing the connection after dispatch.
\* Vera 512f1b0 term/actor.rs: ask_devices(true) receives peer messages
\* while asking. hear consumes HolderHeadQuery without answering while
\* holds_back is true. A completed probe cannot restore that challenge.
\* DefraDB 5aa145b vera-embedded/src/submission.rs bounds the exchange.
\* Model only this loss with a live link, excluding other causes of timeout.
EXTENDS Naturals
CONSTANT ObserveLink
VARIABLES advertised, link, inFlight, applied, dispatched, ready, asking, query
vars == <<advertised, link, inFlight, applied, dispatched, ready, asking, query>>
Init == /\ advertised = FALSE /\ link = TRUE /\ inFlight = FALSE /\ applied = FALSE /\ dispatched = FALSE /\ ready = FALSE
        /\ asking = FALSE /\ query = "idle"
Announce == /\ ~advertised /\ link /\ advertised' = TRUE
            /\ UNCHANGED <<link, inFlight, applied, dispatched, ready, asking, query>>
Receive == /\ advertised /\ link /\ ~inFlight /\ inFlight' = TRUE
           /\ UNCHANGED <<advertised, link, applied, dispatched, ready, asking, query>>
Apply == /\ inFlight /\ ~applied /\ applied' = TRUE
         /\ UNCHANGED <<advertised, link, inFlight, dispatched, ready, asking, query>>
Reconnect == /\ link' = ~link
             /\ UNCHANGED <<advertised, inFlight, applied, dispatched, ready, asking, query>>
Dispatch == /\ applied /\ ~dispatched /\ (~ObserveLink \/ link)
            /\ dispatched' = TRUE /\ ready' = link
            /\ query' = "sent"
            /\ UNCHANGED <<advertised, link, inFlight, applied, asking>>
StartProbe == /\ dispatched /\ query = "sent" /\ ~asking
              /\ asking' = TRUE
              /\ UNCHANGED <<advertised, link, inFlight, applied, dispatched, ready, query>>
Hear == /\ query = "sent" /\ link
        /\ query' = IF asking THEN "dropped" ELSE "answered"
        /\ UNCHANGED <<advertised, link, inFlight, applied, dispatched, ready, asking>>
FinishProbe == /\ asking /\ asking' = FALSE
               /\ UNCHANGED <<advertised, link, inFlight, applied, dispatched, ready, query>>
Deadline == /\ query = "dropped" /\ ~asking /\ link
            /\ query' = "timeout"
            /\ UNCHANGED <<advertised, link, inFlight, applied, dispatched, ready, asking>>
Next == Announce \/ Receive \/ Apply \/ Reconnect \/ Dispatch
        \/ StartProbe \/ Hear \/ FinishProbe \/ Deadline
Spec == Init /\ [][Next]_vars
ObservedLiveLink == dispatched => ready
LiveLinkSuffices == ready => query # "timeout"
====
