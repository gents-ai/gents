---- MODULE TraceExportReadOrder ----
\* lean: Observe.TraceExport.decideLookup
\* crates: gents-cli, gents-observe
\* A running request appends tool calls monotonically while `trace export`
\* performs two reads: selecting `AgentToolCall` rows and loading the canonical
\* timeline. Selecting before loading the timeline guarantees every valid
\* selected call is present in the timeline, while any out-of-scope or corrupt
\* call that is never in the canonical timeline still fails the export.
EXTENDS FiniteSets, LeanDecision_Observe_TraceExport

CONSTANT SelectBeforeTimeline

VARIABLES validCalls, hasCorruptCall, selected, timeline, phase, outcome, emitted

vars == <<validCalls, hasCorruptCall, selected, timeline, phase, outcome, emitted>>

AllCalls == {1, 2, 3}
CorruptCall == 3

Init == /\ validCalls = {1}
        /\ hasCorruptCall \in BOOLEAN
        /\ selected = {}
        /\ timeline = {}
        /\ phase = "idle"
        /\ outcome = "pending"
        /\ emitted = {}

StartSecondCall ==
  /\ 2 \notin validCalls
  /\ validCalls' = validCalls \cup {2}
  /\ UNCHANGED <<hasCorruptCall, selected, timeline, phase, outcome, emitted>>

SelectTools ==
  /\ IF SelectBeforeTimeline THEN phase = "idle" ELSE phase = "timeline_loaded"
  /\ selected' = IF hasCorruptCall THEN validCalls \cup {CorruptCall} ELSE validCalls
  /\ phase' = IF SelectBeforeTimeline THEN "selected" ELSE "ready_to_join"
  /\ UNCHANGED <<validCalls, hasCorruptCall, timeline, outcome, emitted>>

LoadTimeline ==
  /\ IF SelectBeforeTimeline THEN phase = "selected" ELSE phase = "idle"
  /\ timeline' = validCalls
  /\ phase' = IF SelectBeforeTimeline THEN "ready_to_join" ELSE "timeline_loaded"
  /\ UNCHANGED <<validCalls, hasCorruptCall, selected, outcome, emitted>>

DecisionFor(c) ==
  decideLookup(TRUE, IF c \in timeline THEN "one" ELSE "zero")

Join ==
  /\ phase = "ready_to_join"
  /\ phase' = "done"
  /\ IF \E c \in selected : DecisionFor(c) # "emit"
     THEN /\ outcome' = "error"
          /\ emitted' = {}
     ELSE /\ outcome' = "ok"
          /\ emitted' = selected
  /\ UNCHANGED <<validCalls, hasCorruptCall, selected, timeline>>

Next == StartSecondCall \/ SelectTools \/ LoadTimeline \/ Join
Spec == Init /\ [][Next]_vars

RunningCallNeverFailsExport ==
  (phase = "done" /\ ~hasCorruptCall) => (outcome = "ok" /\ emitted = selected)

CorruptCallStillFails ==
  (phase = "done" /\ hasCorruptCall) => outcome = "error"
====
