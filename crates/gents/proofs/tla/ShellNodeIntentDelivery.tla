---- MODULE ShellNodeIntentDelivery ----
\* lean: none
\* crates: gents-shell, gents-cli
\* The UI can submit to its old intent sender until it handles the node handoff.
\* A switch discards that inbox. The runtime consumes only its current inbox.
EXTENDS Sequences
CONSTANT SeparateInboxes
VARIABLES ui, source, inbox, sentOld, handled
vars == <<ui, source, inbox, sentOld, handled>>
Init == /\ ui = "local" /\ source = "local" /\ inbox = <<>>
        /\ sentOld = FALSE /\ handled = "none"
Switch == /\ source = "local" /\ source' = "remote"
          /\ inbox' = IF SeparateInboxes THEN <<>> ELSE inbox
          /\ UNCHANGED <<ui, sentOld, handled>>
Handoff == /\ ui = "local" /\ source = "remote" /\ ui' = source
           /\ UNCHANGED <<source, inbox, sentOld, handled>>
Send == /\ ui = "local" /\ ~sentOld /\ sentOld' = TRUE
        /\ inbox' = IF SeparateInboxes /\ ui # source THEN inbox ELSE Append(inbox, ui)
        /\ UNCHANGED <<ui, source, handled>>
Consume == /\ inbox # <<>> /\ handled' = IF Head(inbox) = source THEN "matched" ELSE "crossed"
           /\ inbox' = Tail(inbox) /\ UNCHANGED <<source, ui, sentOld>>
Next == Switch \/ Handoff \/ Send \/ Consume
Spec == Init /\ [][Next]_vars
IntentStaysOnNode == handled # "crossed"
====
