---- MODULE InFlightProfileSwitch ----
\* lean: RuntimeReconcile.InFlightSelection.decide, RuntimeReconcile.InFlightSelection.wakeBackendAllowed
\* crates: gents, gents-loop, gents-inference, gents-session
EXTENDS Naturals, LeanDecision_RuntimeReconcile_InFlightSelection

\* Interleaving between configuration apply (switching or breaking an Agent's
\* InferenceProfile and atomically updating ACP `selected_by` visibility, or
\* revoking retained non-inference documents such as Context/Tools), the
\* control watcher (resolving desired state into generations, including
\* awaiting first backend probe and transient resolve failures), and an
\* in-flight request executor reaching a turn boundary after its running turn.
\*
\* Safeguards, each removed by one constant:
\*   RefreshOnSupersede       when the admitted inference selection loses
\*                            visibility, observe the active generation through
\*                            Lean `decide` instead of immediately failing;
\*   CheckRetained            verify native Agent visibility of retained
\*                            non-inference documents (Context/Tools/Skills)
\*                            separately so revoking them never triggers
\*                            inference adoption underneath an unchanged toolset;
\*   PauseOnUnavailable       when Lean `decide` returns `"pause"`, park the
\*                            request in a resumable paused state instead of
\*                            failing it;
\*   VerifyReplacementVisible check native Agent visibility of the replacement
\*                            generation's inference selection before adopting
\*                            or draining;
\*   CheckCompatible          adopt turn settings in place only when the
\*                            replacement shares the admitted provider
\*                            execution;
\*   Bounded                  end waiting after `Bound` observations.

CONSTANTS RefreshOnSupersede, CheckRetained, PauseOnUnavailable,
          VerifyReplacementVisible, CheckCompatible, Bounded, Bound, MaxGen

None == [profile |-> 9, status |-> "none"]

VARIABLES profileCompat, agentProfile, retainedVisible, broken, probePending,
          visibleProfiles, resolving, active, phase, boundGen, boundProfile,
          executedProfile, adoptedInPlace, dispatchedAuthorized, waited

vars == <<profileCompat, agentProfile, retainedVisible, broken, probePending,
          visibleProfiles, resolving, active, phase, boundGen, boundProfile,
          executedProfile, adoptedInPlace, dispatchedAuthorized, waited>>

StoreStatus ==
  IF broken THEN "unavailable"
  ELSE IF probePending THEN "awaiting_probe"
  ELSE "runs"

Init ==
  /\ profileCompat \in {[p \in {0, 1, 2} |-> IF p = 0 THEN TRUE ELSE c[p]] :
                          c \in [{1, 2} -> BOOLEAN]}
  /\ agentProfile = 0
  /\ retainedVisible = TRUE
  /\ broken = FALSE
  /\ probePending = FALSE
  /\ visibleProfiles = {0}
  /\ resolving = None
  /\ active = [gen |-> 0, profile |-> 0, status |-> "runs"]
  /\ phase = "running_turn"
  /\ boundGen = 0
  /\ boundProfile = 0
  /\ executedProfile = 0
  /\ adoptedInPlace = FALSE
  /\ dispatchedAuthorized = TRUE
  /\ waited = 0

\* Operator runs `config apply` to point the Agent at a new InferenceProfile:
\* `apply_selection_changes` atomically revokes `selected_by` on the old
\* profile and grants `selected_by` on the new one.
SwitchProfile ==
  /\ agentProfile < 2
  /\ \E needsProbe \in BOOLEAN :
       /\ agentProfile' = agentProfile + 1
       /\ broken' = FALSE
       /\ probePending' = needsProbe
       /\ visibleProfiles' = {agentProfile + 1}
  /\ UNCHANGED <<profileCompat, retainedVisible, resolving, active, phase,
                 boundGen, boundProfile, executedProfile, adoptedInPlace,
                 dispatchedAuthorized, waited>>

\* Operator switches or revokes a retained non-inference document (Context or
\* Tools) without rebinding the running loop's preamble/toolset.
RevokeRetained ==
  /\ retainedVisible
  /\ retainedVisible' = FALSE
  /\ UNCHANGED <<profileCompat, agentProfile, broken, probePending,
                 visibleProfiles, resolving, active, phase, boundGen,
                 boundProfile, executedProfile, adoptedInPlace,
                 dispatchedAuthorized, waited>>

\* Backend health prober observes the new backend healthy.
ProbeHealthy ==
  /\ probePending
  /\ probePending' = FALSE
  /\ UNCHANGED <<profileCompat, agentProfile, retainedVisible, broken,
                 visibleProfiles, resolving, active, phase, boundGen,
                 boundProfile, executedProfile, adoptedInPlace,
                 dispatchedAuthorized, waited>>

\* Configuration becomes genuinely unavailable (removed, broken, or revoked).
BreakConfig ==
  /\ ~broken
  /\ broken' = TRUE
  /\ probePending' = FALSE
  /\ visibleProfiles' = {}
  /\ UNCHANGED <<profileCompat, agentProfile, retainedVisible, resolving,
                 active, phase, boundGen, boundProfile, executedProfile,
                 adoptedInPlace, dispatchedAuthorized, waited>>

\* Operator restores a valid configuration for the Agent.
RestoreConfig ==
  /\ broken
  /\ broken' = FALSE
  /\ probePending' = FALSE
  /\ visibleProfiles' = {agentProfile}
  /\ UNCHANGED <<profileCompat, agentProfile, retainedVisible, resolving,
                 active, phase, boundGen, boundProfile, executedProfile,
                 adoptedInPlace, dispatchedAuthorized, waited>>

\* Control watcher reads desired state from the store.
StartResolve ==
  /\ resolving = None /\ active.gen < MaxGen
  /\ resolving' = [profile |-> agentProfile, status |-> StoreStatus]
  /\ UNCHANGED <<profileCompat, agentProfile, retainedVisible, broken,
                 probePending, visibleProfiles, active, phase, boundGen,
                 boundProfile, executedProfile, adoptedInPlace,
                 dispatchedAuthorized, waited>>

\* Control watcher activates the resolved generation.
Activate ==
  /\ resolving # None
  /\ active' = [gen |-> active.gen + 1,
                profile |-> resolving.profile,
                status |-> resolving.status]
  /\ resolving' = None
  /\ UNCHANGED <<profileCompat, agentProfile, retainedVisible, broken,
                 probePending, visibleProfiles, phase, boundGen, boundProfile,
                 executedProfile, adoptedInPlace, dispatchedAuthorized, waited>>

\* A resolve attempt fails transiently.
FailResolve ==
  /\ resolving # None
  /\ resolving' = None
  /\ UNCHANGED <<profileCompat, agentProfile, retainedVisible, broken,
                 probePending, visibleProfiles, active, phase, boundGen,
                 boundProfile, executedProfile, adoptedInPlace,
                 dispatchedAuthorized, waited>>

\* The running turn (e.g. a HeldCall and its tool calls) finishes cleanly and
\* reaches the next turn boundary.
FinishTurn ==
  /\ phase = "running_turn"
  /\ phase' = "boundary"
  /\ UNCHANGED <<profileCompat, agentProfile, retainedVisible, broken,
                 probePending, visibleProfiles, resolving, active, boundGen,
                 boundProfile, executedProfile, adoptedInPlace,
                 dispatchedAuthorized, waited>>

AdmittedVisible == boundProfile \in visibleProfiles

RetainedInput == IF CheckRetained THEN retainedVisible ELSE TRUE

Publication ==
  IF active.gen <= boundGen THEN "older"
  ELSE active.status

ReplacementVisibleInput ==
  IF VerifyReplacementVisible THEN (active.profile \in visibleProfiles) ELSE TRUE

CompatibleInput ==
  IF CheckCompatible THEN profileCompat[active.profile] ELSE TRUE

Expired == Bounded /\ waited >= Bound

Decision ==
  decide(RetainedInput, AdmittedVisible, Publication, ReplacementVisibleInput,
         CompatibleInput, Expired)

\* At the turn boundary, the executor checks its selection through Lean `decide`.
CheckSelection ==
  /\ phase = "boundary"
  /\ IF ~RefreshOnSupersede /\ ~(retainedVisible /\ AdmittedVisible)
       THEN /\ phase' = "failed"
            /\ dispatchedAuthorized' = FALSE
            /\ UNCHANGED <<boundGen, boundProfile, executedProfile,
                           adoptedInPlace, waited>>
       ELSE CASE Decision = "keep" ->
                   /\ phase' = "dispatched"
                   /\ executedProfile' = boundProfile
                   /\ dispatchedAuthorized' = (retainedVisible /\ AdmittedVisible)
                   /\ UNCHANGED <<boundGen, boundProfile, adoptedInPlace, waited>>
              [] Decision = "adopt" ->
                   /\ boundGen' = active.gen
                   /\ boundProfile' = active.profile
                   /\ executedProfile' = active.profile
                   /\ adoptedInPlace' = TRUE
                   /\ phase' = "dispatched"
                   /\ dispatchedAuthorized' = (retainedVisible /\ (active.profile \in visibleProfiles))
                   /\ UNCHANGED waited
              [] Decision = "drain_admitted" ->
                   /\ boundGen' = active.gen
                   /\ boundProfile' = active.profile
                   /\ executedProfile' = 0
                   /\ phase' = "dispatched"
                   /\ dispatchedAuthorized' = (retainedVisible /\ (active.profile \in visibleProfiles))
                   /\ UNCHANGED <<adoptedInPlace, waited>>
              [] Decision = "wait" ->
                   /\ waited' = IF waited < Bound THEN waited + 1 ELSE waited
                   /\ UNCHANGED <<phase, boundGen, boundProfile, executedProfile,
                                  adoptedInPlace, dispatchedAuthorized>>
              [] Decision = "pause" ->
                   /\ phase' = IF PauseOnUnavailable THEN "paused" ELSE "failed"
                   /\ UNCHANGED <<boundGen, boundProfile, executedProfile,
                                  adoptedInPlace, dispatchedAuthorized, waited>>
  /\ UNCHANGED <<profileCompat, agentProfile, retainedVisible, broken,
                 probePending, visibleProfiles, resolving, active>>

\* A configuration-paused request resumes on the Agent's current reconciled
\* generation (even if its backend changed: Lean `wakeBackendAllowed`).
ResumePaused ==
  /\ phase = "paused"
  /\ active.status = "runs"
  /\ active.profile \in visibleProfiles
  /\ wakeBackendAllowed("configuration", profileCompat[active.profile])
  /\ phase' = "dispatched"
  /\ boundGen' = active.gen
  /\ boundProfile' = active.profile
  /\ executedProfile' = active.profile
  /\ dispatchedAuthorized' = TRUE
  /\ UNCHANGED <<profileCompat, agentProfile, retainedVisible, broken,
                 probePending, visibleProfiles, resolving, active,
                 adoptedInPlace, waited>>

Config == SwitchProfile \/ RevokeRetained \/ ProbeHealthy \/ BreakConfig \/ RestoreConfig
Watcher == StartResolve \/ Activate \/ FailResolve
Executor == FinishTurn \/ CheckSelection \/ ResumePaused

Next == (Config \/ Watcher \/ Executor) /\ UNCHANGED profileCompat

Spec ==
  /\ Init /\ [][Next]_vars
  /\ WF_vars((FinishTurn \/ CheckSelection) /\ UNCHANGED profileCompat)
  /\ WF_vars(StartResolve /\ UNCHANGED profileCompat)
  /\ WF_vars((Activate \/ FailResolve) /\ UNCHANGED profileCompat)

\* A configuration change or unavailability never fails an in-flight request.
NeverFailsOnConfigChange == phase # "failed"

\* Every dispatched turn is authorized by natively visible retained and
\* inference selections.
DispatchedWithVisibleSelection == phase = "dispatched" => dispatchedAuthorized

\* Turn settings are adopted in place only from a compatible profile.
OnlyCompatibleAdopted == adoptedInPlace => profileCompat[executedProfile]

\* The turn boundary always settles (dispatches or pauses) in bounded steps.
Settles == <>(phase \in {"dispatched", "paused", "failed"})
====
