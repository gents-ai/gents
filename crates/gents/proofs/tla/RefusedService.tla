---- MODULE RefusedService ----
\* lean: ServiceLifecycle.Action.checkLaunch, ServiceLifecycle.Action.requiresCompatibleHome, ServiceLifecycle.admission, ServiceLifecycle.unloadRefused
\* crates: gents-cli, gents-host, gents-service, gents-desktop-bridge
\* models: InstallRepair.holder
\* The label holds this home's definition and its store is incompatible.
\* The observer rechecks the store when bootout removes the exit record.
\* KeepAlive can dispatch before an operator's bootout. The launched
\* job disables first because bootout can terminate it immediately.
EXTENDS LeanDecision_ServiceLifecycle_Action, LeanDecision_ServiceLifecycle
CONSTANT CheckServer, StopOnRefusal, RecheckStopped, ProtectRunning, ProtectHolder
VARIABLES loaded, enabled, job, operator, observed
vars == <<loaded, enabled, job, operator, observed>>
Init == /\ loaded = TRUE /\ enabled = TRUE /\ job \in {"idle", "serving", "different", "otherHome", "otherHolder"} /\ operator = "idle" /\ observed = "waiting"
Dispatch ==
  /\ loaded /\ job = "idle"
  /\ job' = "spawned" /\ UNCHANGED <<loaded, enabled, operator>>
Preflight ==
  /\ job = "spawned"
  /\ job' = IF CheckServer /\ requiresCompatibleHome("start") THEN "refused" ELSE "opened"
  /\ UNCHANGED <<loaded, enabled, operator>>
DisableSelf ==
  /\ job = "refused" /\ unloadRefused(TRUE, TRUE, TRUE, FALSE)
  /\ enabled' = FALSE /\ job' = "disabled" /\ UNCHANGED <<loaded, operator>>
UnloadSelf ==
  /\ job = "disabled"
  /\ loaded' = FALSE /\ job' = "idle" /\ UNCHANGED <<enabled, operator>>
Start ==
  /\ operator = "idle"
  /\ LET live == job \notin {"idle", "different", "otherHome", "otherHolder"} /\ ProtectRunning
         same == job # "different"
         here == job # "otherHome"
         mayChange == job # "otherHolder" \/ ~ProtectHolder
     IN operator' = IF ~checkLaunch("start", same, live) THEN "preserve"
                    ELSE IF ~StopOnRefusal THEN "done"
                    ELSE IF unloadRefused(here, same, mayChange, live) THEN "refusalStop" ELSE "preserve"
  /\ UNCHANGED <<loaded, enabled, job>>
Stop ==
  /\ operator = "idle" /\ job \notin {"otherHome", "different", "otherHolder"} /\ operator' = "stop"
  /\ UNCHANGED <<loaded, enabled, job>>
Bootout ==
  /\ operator \in {"stop", "refusalStop"}
  /\ admission("stop", FALSE, FALSE) = "admitted" /\ ~requiresCompatibleHome("stop")
  /\ loaded' = FALSE /\ job' = "idle" /\ operator' = "disable" /\ UNCHANGED enabled
Disable ==
  /\ operator = "disable"
  /\ enabled' = FALSE /\ operator' = "done" /\ UNCHANGED <<loaded, job>>
ObserveStopped ==
  /\ ~loaded /\ observed = "waiting"
  /\ observed' = IF RecheckStopped THEN "refused" ELSE "stopped"
  /\ UNCHANGED <<loaded, enabled, job, operator>>
Next == ( (Dispatch \/ Preflight \/ DisableSelf \/ UnloadSelf \/ Start \/ Stop \/ Bootout \/ Disable)
          /\ UNCHANGED observed )
        \/ ObserveStopped \/ (operator \in {"done", "preserve"} /\ UNCHANGED vars)
RunningPreserved == job \in {"serving", "different", "otherHome", "otherHolder"} => operator # "refusalStop"
RefusalVisible == observed # "stopped"
NoRefusedService == job # "opened" /\ (operator = "done" => ~loaded /\ ~enabled)
Spec == Init /\ [][Next]_vars
====
