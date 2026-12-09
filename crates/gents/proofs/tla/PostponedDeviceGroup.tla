---- MODULE PostponedDeviceGroup ----
\* lean: PostponedDeviceGroup.beforeProbe, PostponedDeviceGroup.afterRefusal
\* crates: gents-store
EXTENDS LeanDecision_PostponedDeviceGroup, Naturals

\* A backup that owes requests from before a switch postpones its device-group
\* check until the provider clears `owed_replays`. On promotion to active,
\* `hostedActive` flips to TRUE before the provider's light client observes the
\* new active term (`lightClientSynced`), and the provider only reconciles and
\* clears `providerOwes` during a provider call (`Probe`).
\*
\* Safeguard:
\*   RetryWhileProviderOwes  when TRUE, a refusal from `admit` is retried using
\*                           `afterRefusal(hostedActive, providerOwes)` (which
\*                           checks `providerOwes` regardless of `hostedActive`).
\*                           When FALSE, the refusal check requires
\*                           `~hostedActive /\ providerOwes`, causing an admitted
\*                           promoted device to crash if `Probe` runs before
\*                           `LightClientSync`.

CONSTANTS RetryWhileProviderOwes

VARIABLES hostedActive, lightClientSynced, providerOwes, admitted, pc
vars == <<hostedActive, lightClientSynced, providerOwes, admitted, pc>>

Init ==
  /\ hostedActive = FALSE
  /\ lightClientSynced = FALSE
  /\ providerOwes = TRUE
  /\ admitted \in {TRUE, FALSE}
  /\ pc = "loop"

Promote ==
  /\ ~hostedActive
  /\ hostedActive' = TRUE
  /\ UNCHANGED <<lightClientSynced, providerOwes, admitted, pc>>

LightClientSync ==
  /\ hostedActive
  /\ ~lightClientSynced
  /\ lightClientSynced' = TRUE
  /\ UNCHANGED <<hostedActive, providerOwes, admitted, pc>>

\* One iteration of `PostponedDeviceGroup::settle`.
SettleStep ==
  /\ pc = "loop"
  /\ LET guard == beforeProbe(hostedActive, providerOwes)
     IN IF guard = "wait" THEN
          UNCHANGED vars
        ELSE IF lightClientSynced THEN
          \* `admit` calls `terms::check_with`, sees the active term, clears
          \* `providerOwes`, and reads certified group membership.
          /\ providerOwes' = FALSE
          /\ pc' = IF admitted THEN "opened" ELSE "shut_out"
          /\ UNCHANGED <<hostedActive, lightClientSynced, admitted>>
        ELSE
          \* Light client has not yet observed the new active term, so `admit`
          \* hits the provider's deferral while `providerOwes` remains TRUE.
          LET decision ==
                IF RetryWhileProviderOwes
                THEN afterRefusal(hostedActive, providerOwes)
                ELSE IF (~hostedActive /\ providerOwes) THEN "retry" ELSE "fail"
          IN IF decision = "retry" THEN
               UNCHANGED vars
             ELSE
               /\ pc' = "crashed"
               /\ UNCHANGED <<hostedActive, lightClientSynced, providerOwes, admitted>>

Next == Promote \/ LightClientSync \/ SettleStep
Spec == Init /\ [][Next]_vars /\ WF_vars(Promote) /\ WF_vars(LightClientSync) /\ WF_vars(SettleStep)

NeverCrashes == pc # "crashed"
AdmittedOpens == admitted => <>(pc = "opened")
OutsiderShutOut == (~admitted) => <>(pc = "shut_out")
====
