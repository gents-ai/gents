---- MODULE PairingStoreInstall ----
\* lean: none
\* crates: gents-cli, gents-store
\* Only a protected, closed backup is moved into the final data directory.
\* The install record links the retry to the same signed request.

CONSTANTS RequireApproval, PublishComplete, KeepIntent
VARIABLES approved, intent, scratch, final, pending
vars == <<approved, intent, scratch, final, pending>>

Init ==
    /\ approved = FALSE
    /\ intent = FALSE
    /\ scratch = "empty"
    /\ final = "empty"
    /\ pending = TRUE

Receive == /\ approved' = TRUE /\ UNCHANGED <<intent, scratch, final, pending>>

Begin ==
    /\ (approved \/ ~RequireApproval) /\ ~intent /\ final = "empty"
    /\ intent' = TRUE
    /\ UNCHANGED <<approved, scratch, final, pending>>

Build ==
    /\ intent /\ final = "empty" /\ scratch = "empty"
    /\ scratch' = "partial"
    /\ UNCHANGED <<approved, intent, final, pending>>

Seal ==
    /\ scratch = "partial"
    /\ scratch' = "ready"
    /\ UNCHANGED <<approved, intent, final, pending>>

Interrupted ==
    /\ scratch = "partial"
    /\ scratch' = "empty"
    /\ UNCHANGED <<approved, intent, final, pending>>

Publish ==
    /\ intent /\ final = "empty"
    /\ (scratch = "ready" \/ (scratch = "partial" /\ ~PublishComplete))
    /\ final' = scratch /\ scratch' = "empty"
    /\ UNCHANGED <<approved, intent, pending>>

Finish ==
    /\ intent /\ pending /\ (final = "ready" \/ ~KeepIntent)
    /\ pending' = FALSE
    /\ UNCHANGED <<approved, intent, scratch, final>>

Next == Receive \/ Begin \/ Build \/ Seal \/ Interrupted \/ Publish \/ Finish
Spec == Init /\ [][Next]_vars

IntentNeedsApproval == intent => approved
NeverPublishPartial == final # "partial"
VisibleHomeIsReady == ~pending => final = "ready"
ReadyStagingCanPublish == (intent /\ scratch = "ready" /\ final = "empty") => ENABLED Publish
PublishedHomeCanFinish == (intent /\ pending /\ final = "ready") => ENABLED Finish
====
