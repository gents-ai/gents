---- MODULE RuntimeStatusProgress ----
\* lean: StatusProgress.activityObserved, StatusProgress.reportedProgress
\* crates: gents-cli, gents-host
\* One scoped request and its optional activity chunk. The operator publishes
\* activity, the status reader starts the chunk, and its budget can end the
\* read between the tool and inference reads. An uninterrupted read includes
\* the tool visible at the transaction's snapshot; an unobserved read must
\* report no progress rather than falling back to claimed_at.
EXTENDS LeanDecision_StatusProgress

CONSTANT PreserveCompleteness, OmitUnobservedClaim

VARIABLES published, scoped, phase, snapshotHasTool, toolRead, inferenceRead,
          answered, observed, reportedTool, reportedSource

vars == <<published, scoped, phase, snapshotHasTool, toolRead, inferenceRead,
          answered, observed, reportedTool, reportedSource>>

Init == /\ published = FALSE /\ scoped \in BOOLEAN /\ phase = "idle"
        /\ snapshotHasTool = FALSE /\ toolRead = FALSE /\ inferenceRead = FALSE
        /\ answered = FALSE /\ observed = FALSE /\ reportedTool = FALSE
        /\ reportedSource = "none"

Publish == /\ ~published /\ published' = TRUE
           /\ UNCHANGED <<scoped, phase, snapshotHasTool, toolRead, inferenceRead,
                          answered, observed, reportedTool, reportedSource>>

Open == /\ phase = "idle" /\ phase' = IF scoped THEN "reading" ELSE "unavailable"
        /\ snapshotHasTool' = published
        /\ UNCHANGED <<published, scoped, toolRead, inferenceRead,
                       answered, observed, reportedTool, reportedSource>>

ReadTool == /\ phase = "reading" /\ ~toolRead /\ toolRead' = TRUE
            /\ UNCHANGED <<published, scoped, phase, snapshotHasTool, inferenceRead,
                           answered, observed, reportedTool, reportedSource>>

ReadInference == /\ phase = "reading" /\ toolRead /\ ~inferenceRead
                 /\ inferenceRead' = TRUE
                 /\ UNCHANGED <<published, scoped, phase, snapshotHasTool, toolRead,
                                answered, observed, reportedTool, reportedSource>>

Complete == /\ phase = "reading" /\ inferenceRead /\ phase' = "complete"
            /\ UNCHANGED <<published, scoped, snapshotHasTool, toolRead, inferenceRead,
                           answered, observed, reportedTool, reportedSource>>

Interrupted == /\ phase = "reading" /\ phase' = "unavailable"
               /\ UNCHANGED <<published, scoped, snapshotHasTool, toolRead, inferenceRead,
                              answered, observed, reportedTool, reportedSource>>

Answer ==
  LET completed == IF PreserveCompleteness THEN phase = "complete" ELSE toolRead
      source == reportedProgress(scoped, completed, snapshotHasTool, TRUE)
  IN /\ ~answered /\ phase \in {"complete", "unavailable"} /\ answered' = TRUE
     /\ observed' = activityObserved(scoped, completed)
     /\ reportedTool' = (phase = "complete" /\ snapshotHasTool)
     /\ reportedSource' = IF OmitUnobservedClaim THEN source
                          ELSE IF source = "none" THEN "claim" ELSE source
     /\ UNCHANGED <<published, scoped, phase, snapshotHasTool, toolRead, inferenceRead>>

Next == Publish \/ Open \/ ReadTool \/ ReadInference \/ Complete \/ Interrupted \/ Answer
Spec == Init /\ [][Next]_vars

ObservedMeansComplete == observed => scoped /\ phase = "complete" /\ toolRead /\ inferenceRead
PublishedToolReported ==
  answered /\ observed /\ snapshotHasTool => (reportedTool /\ reportedSource = "activity")
UnobservedNeverReportsClaim == answered /\ ~observed => reportedSource = "none"
====
