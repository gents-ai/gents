---- MODULE PrincipalCustody ----
\* lean: StoreKeyCustody.principal, StoreKeyCustody.publication
\* crates: gents-store
\* Two first-open writers add distinct Keychain items, publish a reference
\* without replacing a winner, then retain or delete their own item.
EXTENDS LeanDecision_StoreKeyCustody

CONSTANTS Writers, NoClobber, Cleanup, KeepPublished
VARIABLES pc, reference, keys, accepted
vars == <<pc, reference, keys, accepted>>

Init ==
  /\ pc = [w \in Writers |-> "read"]
  /\ reference = "absent"
  /\ keys = {}
  /\ accepted = {}

Read(w) ==
  /\ pc[w] = "read"
  /\ pc' = [pc EXCEPT ![w] = principal(TRUE, reference # "absent", TRUE)]
  /\ UNCHANGED <<reference, keys, accepted>>

Add(w) ==
  /\ pc[w] = "create"
  /\ keys' = keys \cup {w}
  /\ pc' = [pc EXCEPT ![w] = "publish"]
  /\ UNCHANGED <<reference, accepted>>

Publish(w) ==
  /\ pc[w] = "publish"
  /\ \E failed \in BOOLEAN:
      LET installed == (reference = "absent" \/ ~NoClobber) /\ ~failed
      IN /\ reference' = IF installed THEN w ELSE reference
         /\ pc' = [pc EXCEPT ![w] = publication(installed, failed)]
  /\ UNCHANGED <<keys, accepted>>

SyncFailure(w) ==
  /\ pc[w] = "publish"
  /\ reference = "absent"
  /\ reference' = w
  /\ pc' = [pc EXCEPT ![w] = publication(KeepPublished, TRUE)]
  /\ UNCHANGED <<keys, accepted>>

Settle(w) ==
  /\ pc[w] \in {"retain", "retain_on_error", "adopt", "rollback"}
  /\ keys' = IF Cleanup /\ pc[w] \in {"adopt", "rollback"} THEN keys \ {w} ELSE keys
  /\ accepted' = IF pc[w] = "retain" THEN accepted \cup {w} ELSE accepted
  /\ pc' = [pc EXCEPT ![w] = IF pc[w] = "adopt" THEN "lookup" ELSE "done"]
  /\ UNCHANGED reference

Lookup(w) ==
  /\ pc[w] = "lookup"
  /\ reference \in keys
  /\ accepted' = accepted \cup {reference}
  /\ pc' = [pc EXCEPT ![w] = "done"]
  /\ UNCHANGED <<keys, reference>>

Next == \E w \in Writers: Read(w) \/ Add(w) \/ Publish(w) \/ SyncFailure(w) \/ Settle(w) \/ Lookup(w)
Spec == Init /\ [][Next]_vars
SingleWinner == accepted \subseteq {reference}
ReferencedKeyExists == reference = "absent" \/ reference \in keys
NoOrphans == (\A w \in Writers: pc[w] = "done") => keys \subseteq {reference}
====
