---- MODULE BrowserEvalObservation ----
\* lean: Eval.browserMayObserve
\* crates: gents-eval
\* paths: core-packs/web/worker/tests/model_fixture.py
\* The native request, fixture writes, and the runner taking and publishing a snapshot.
\* Fixture writes are atomic replacements, and the requested interaction replies after its write.
EXTENDS Integers, LeanDecision_Eval

CONSTANTS AfterTerminal, CaptureAfterObservation
VARIABLES request, website, cancelled, snapshot, published, capture
vars == <<request, website, cancelled, snapshot, published, capture>>

Init == /\ request = "executing" /\ website = 0 /\ cancelled = FALSE
        /\ snapshot = -1 /\ published = "pending" /\ capture = "pending"

WebsiteWrite == /\ request = "executing" /\ website < 2
                /\ website' = website + 1
                /\ UNCHANGED <<request, cancelled, snapshot, published, capture>>
Finish == /\ request = "executing" /\ request' = "completed"
          /\ UNCHANGED <<website, cancelled, snapshot, published, capture>>
Cancel == /\ ~cancelled /\ cancelled' = TRUE
          /\ UNCHANGED <<request, website, snapshot, published, capture>>
TakeSnapshot == /\ snapshot = -1
                /\ browserMayObserve(~AfterTerminal \/ request = "completed", TRUE, cancelled)
                /\ snapshot' = website
                /\ UNCHANGED <<request, website, cancelled, published, capture>>
Publish == /\ snapshot >= 0 /\ published = "pending"
           /\ published' \in {"seen", "unavailable"}
           /\ UNCHANGED <<request, website, cancelled, snapshot, capture>>
Capture == /\ capture = "pending" /\ request = "completed" /\ ~cancelled
           /\ (~CaptureAfterObservation \/ published # "pending")
           /\ capture' = IF published = "seen" THEN "seen" ELSE "missing"
           /\ UNCHANGED <<request, website, cancelled, snapshot, published>>

Next == WebsiteWrite \/ Finish \/ Cancel \/ TakeSnapshot \/ Publish \/ Capture
Spec == Init /\ [][Next]_vars
SnapshotAfterTerminal == snapshot # -1 => (request = "completed" /\ snapshot = website)
PublishedBeforeCapture == capture # "pending" => published # "pending"
====
