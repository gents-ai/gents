---- MODULE RuntimeStatusProgress ----
\* lean: StatusProgress.activityObserved
\* crates: gents-cli, gents-host
\* One scoped request and its optional activity chunk. The operator publishes
\* activity, the status reader starts the chunk, and its budget can end the
\* read between the tool and inference reads. An uninterrupted read includes
\* the tool visible at the transaction's snapshot.
EXTENDS LeanDecision_StatusProgress

CONSTANT PreserveCompleteness

VARIABLES published, scoped, phase, snapshotHasTool, toolRead, inferenceRead,
          answered, observed, reportedTool

vars == <<published, scoped, phase, snapshotHasTool, toolRead, inferenceRead,
          answered, observed, reportedTool>>

Init == /\ published = FALSE /\ scoped \in BOOLEAN /\ phase = "idle"
        /\ snapshotHasTool = FALSE /\ toolRead = FALSE /\ inferenceRead = FALSE
        /\ answered = FALSE /\ observed = FALSE /\ reportedTool = FALSE

Publish == /\ ~published /\ published' = TRUE
           /\ UNCHANGED <<scoped, phase, snapshotHasTool, toolRead, inferenceRead,
                          answered, observed, reportedTool>>

Open == /\ phase = "idle" /\ phase' = IF scoped THEN "reading" ELSE "unavailable"
        /\ snapshotHasTool' = published
        /\ UNCHANGED <<published, scoped, toolRead, inferenceRead,
                       answered, observed, reportedTool>>

ReadTool == /\ phase = "reading" /\ ~toolRead /\ toolRead' = TRUE
            /\ UNCHANGED <<published, scoped, phase, snapshotHasTool, inferenceRead,
                           answered, observed, reportedTool>>

ReadInference == /\ phase = "reading" /\ toolRead /\ ~inferenceRead
                 /\ inferenceRead' = TRUE
                 /\ UNCHANGED <<published, scoped, phase, snapshotHasTool, toolRead,
                                answered, observed, reportedTool>>

Complete == /\ phase = "reading" /\ inferenceRead /\ phase' = "complete"
            /\ UNCHANGED <<published, scoped, snapshotHasTool, toolRead, inferenceRead,
                           answered, observed, reportedTool>>

Interrupted == /\ phase = "reading" /\ phase' = "unavailable"
               /\ UNCHANGED <<published, scoped, snapshotHasTool, toolRead, inferenceRead,
                              answered, observed, reportedTool>>

Answer == /\ ~answered /\ phase \in {"complete", "unavailable"} /\ answered' = TRUE
          /\ observed' = activityObserved(scoped,
                 IF PreserveCompleteness THEN phase = "complete" ELSE toolRead)
          /\ reportedTool' = (phase = "complete" /\ snapshotHasTool)
          /\ UNCHANGED <<published, scoped, phase, snapshotHasTool, toolRead, inferenceRead>>

Next == Publish \/ Open \/ ReadTool \/ ReadInference \/ Complete \/ Interrupted \/ Answer
Spec == Init /\ [][Next]_vars

ObservedMeansComplete == observed => scoped /\ phase = "complete" /\ toolRead /\ inferenceRead
PublishedToolReported == answered /\ observed /\ snapshotHasTool => reportedTool
====
