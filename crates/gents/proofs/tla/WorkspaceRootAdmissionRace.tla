---- MODULE WorkspaceRootAdmissionRace ----
\* lean: RuntimeState.workspaceRootUnavailableAdmission, RuntimeState.unassignedAgentAdmission
\* crates: gents, gents-automation, gents-session
EXTENDS Naturals, LeanDecision_RuntimeState

\* Interleaving of a User committing `workspace-root grant-reader` or
\* `agent create --root`, the runtime's debounced control watcher publishing
\* the next `ActiveRuntimeSnapshot` generation, and the request router routing
\* a newly submitted request against the active snapshot.
\*
\* Safeguards, each removed by one constant:
\*   RecheckRevision        on `Unavailable(WorkspaceRootReaderMissing)`, check
\*                          live `Node.workspace_root_revision` via Lean
\*                          `workspaceRootUnavailableAdmission` before rejecting;
\*   AlwaysDeferUnassigned  defer `Unassigned` unconditionally instead of
\*                          consulting Lean `unassignedAgentAdmission` on live
\*                          store state (strands requests to missing agents).

CONSTANTS RecheckRevision, AlwaysDeferUnassigned

VARIABLES
  scenario,
  storeReady,
  storeRevision,
  snapshotState,
  snapshotRevision,
  snapshotGen,
  watcherPending,
  reqState,
  reqAdmitted,
  deferredGen

vars == <<
  scenario,
  storeReady,
  storeRevision,
  snapshotState,
  snapshotRevision,
  snapshotGen,
  watcherPending,
  reqState,
  reqAdmitted,
  deferredGen
>>

Init ==
  /\ scenario \in {"grant_reader", "create_agent", "missing_agent"}
  /\ storeReady = FALSE
  /\ storeRevision = 0
  /\ snapshotState = IF scenario = "grant_reader" THEN "unavailable" ELSE "unassigned"
  /\ snapshotRevision = 0
  /\ snapshotGen = 0
  /\ watcherPending = FALSE
  /\ reqState = "idle"
  /\ reqAdmitted = FALSE
  /\ deferredGen = 0

\* User commits `workspace-root grant-reader`, atomically advancing
\* `Node.workspace_root_revision` before the control watcher finishes debounce.
GrantReader ==
  /\ scenario = "grant_reader"
  /\ ~storeReady
  /\ storeReady' = TRUE
  /\ storeRevision' = 1
  /\ watcherPending' = TRUE
  /\ UNCHANGED <<scenario, snapshotState, snapshotRevision, snapshotGen, reqState, reqAdmitted, deferredGen>>

\* User commits `agent create --root`, writing the enabled Agent and its root
\* reader grant atomically before the control watcher finishes debounce.
CreateAgentWithRoot ==
  /\ scenario = "create_agent"
  /\ ~storeReady
  /\ storeReady' = TRUE
  /\ storeRevision' = 1
  /\ watcherPending' = TRUE
  /\ UNCHANGED <<scenario, snapshotState, snapshotRevision, snapshotGen, reqState, reqAdmitted, deferredGen>>

\* Control watcher finishes its debounce and publishes the next generation.
WatcherReconcile ==
  /\ watcherPending
  /\ snapshotState' = IF storeReady THEN "ready" ELSE snapshotState
  /\ snapshotRevision' = storeRevision
  /\ snapshotGen' = snapshotGen + 1
  /\ watcherPending' = FALSE
  /\ UNCHANGED <<scenario, storeReady, storeRevision, reqState, reqAdmitted, deferredGen>>

\* Client submits a request (either immediately after the User commit or for a
\* missing agent).
SubmitRequest ==
  /\ reqState = "idle"
  /\ (scenario = "missing_agent" \/ storeReady)
  /\ reqState' = "pending"
  /\ reqAdmitted' = storeReady
  /\ UNCHANGED <<scenario, storeReady, storeRevision, snapshotState, snapshotRevision, snapshotGen, watcherPending, deferredGen>>

\* Router evaluates a pending request, or a deferred request once a newer
\* snapshot generation is active (`RuntimeState.retriesDeferred`).
RouteRequest ==
  /\ (reqState = "pending" \/ (reqState = "deferred" /\ deferredGen < snapshotGen))
  /\ IF snapshotState = "ready" THEN
       /\ reqState' = "completed"
       /\ UNCHANGED deferredGen
     ELSE IF snapshotState = "unavailable" THEN
       LET decision ==
             IF RecheckRevision
               THEN workspaceRootUnavailableAdmission(storeRevision = snapshotRevision)
               ELSE "reject"
       IN IF decision = "await_newer_generation" THEN
            /\ reqState' = "deferred"
            /\ deferredGen' = snapshotGen
          ELSE
            /\ reqState' = "rejected"
            /\ UNCHANGED deferredGen
     ELSE
       LET decision ==
             IF AlwaysDeferUnassigned
               THEN "await_newer_generation"
               ELSE unassignedAgentAdmission(storeReady)
       IN IF decision = "await_newer_generation" THEN
            /\ reqState' = "deferred"
            /\ deferredGen' = snapshotGen
          ELSE
            /\ reqState' = "rejected"
            /\ UNCHANGED deferredGen
  /\ UNCHANGED <<scenario, storeReady, storeRevision, snapshotState, snapshotRevision, snapshotGen, watcherPending, reqAdmitted>>

Next ==
  \/ GrantReader
  \/ CreateAgentWithRoot
  \/ WatcherReconcile
  \/ SubmitRequest
  \/ RouteRequest

Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ WF_vars(WatcherReconcile)
  /\ WF_vars(RouteRequest)

\* A request submitted after a committed `grant-reader` or `agent create --root`
\* is never rejected against a stale snapshot.
NoStaleRejection == reqAdmitted => reqState /= "rejected"

\* Every request submitted after a committed grant or agent creation completes.
AdmittedRequestCompletes == (reqState = "pending" /\ reqAdmitted) ~> (reqState = "completed")

\* A request targeting a genuinely missing agent is rejected instead of
\* deferring forever.
MissingAgentEventuallyRejects ==
  (scenario = "missing_agent" /\ reqState = "pending") ~> (reqState = "rejected")
====
