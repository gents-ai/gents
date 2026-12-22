---- MODULE ServiceCliLockPriority ----
\* lean: StoreHandoff.decideHeld, StoreHandoff.cliOfflineAction
\* crates: gents-store, gents-client-ops, gents-cli, gents-host
(***************************************************************************)
(* A restarting runtime service (`gents runtime server`) competing for one *)
(* home with offline CLI commands (`resolve_config_access`, including a    *)
(* polling inspection script and a plugin-store-guarded caller such as     *)
(* `resolve_config_access_under_plugin_store`).                            *)
(*                                                                          *)
(* Three OS advisory locks coordinate priority:                            *)
(*  - `startupLock` (`runtime-startup.lock`): held exclusively by the      *)
(*    starting runtime from `reserve_runtime_startup` until AFTER          *)
(*    `write_runtime_state` publishes `runtime.json` and readiness settles *)
(*    (`serve.rs`: `SvcPublishRuntime` and `SvcReleaseStartup` are         *)
(*    distinct steps).                                                     *)
(*  - `storeLock` (`data.lock`): held exclusively by whoever currently     *)
(*    opens the storage engine, carrying `<pid> <kind>` (`runtime` or      *)
(*    `cli`) on line 1 and `releasing` on line 2 once shutting down.       *)
(*    Acquiring `storeLock` and publishing its header are SEPARATE atomic  *)
(*    steps (`CliTryStore`/`CliAcquireStore` -> `CliPublishHeader`);       *)
(*    `HeldStore::release_with` clears the file before dropping the OS     *)
(*    lock so an in-flight acquisition observes `"unknown"` rather than a  *)
(*    stale `"runtime"` header.                                            *)
(*  - `pluginLock` (`plugins.lock`): held exclusively by a plugin-guarded  *)
(*    CLI (`PluginCli`) while the runtime takes a non-blocking shared lock *)
(*    during node startup (`try_lock_store_shared`).                       *)
(***************************************************************************)
EXTENDS Naturals, LeanDecision_StoreHandoff

CONSTANTS
  S,
  Clis,
  PluginClis,
  CliMarksKind,
  WaitOnUnknown,
  CliChecksStartupBefore,
  CliChecksStartupAfter,
  PluginFailFast,
  BoundedCliWait,
  CanCliStall,
  CliCanPoll

Procs == {S} \cup Clis

VARIABLES
  startupLock,
  storeLock,
  storeHolder,
  pluginLock,
  runtimeReady,
  svc,
  cli,
  acquiredWhileStartup

vars == <<startupLock, storeLock, storeHolder, pluginLock, runtimeReady, svc, cli, acquiredWhileStartup>>

SvcStates == {
  "down", "reserving", "trying", "waiting", "booting",
  "published", "serving", "refused", "pluginBusy", "timedOut"
}
CliStates == {
  "idle", "checkingRuntime", "checkingStartup", "waitingStartup",
  "tryingStore", "waitingStore", "publishingHeader", "acquiredCheck",
  "openingEngine", "stalled", "doneLocal", "doneHttp", "refused",
  "failedFast", "timedOut"
}

HoldingStore(p) ==
  IF p = S
    THEN svc \in {"booting", "published", "serving"}
    ELSE cli[p] \in {"publishingHeader", "acquiredCheck", "openingEngine", "stalled"}

TypeOK ==
  /\ startupLock \in {"free", S}
  /\ storeLock \in Procs \cup {"free"}
  /\ storeHolder \in [kind : {"runtime", "cli", "unknown"}, releasing : BOOLEAN]
  /\ pluginLock \in PluginClis \cup {"free"}
  /\ runtimeReady \in BOOLEAN
  /\ svc \in SvcStates
  /\ cli \in [Clis -> CliStates]
  /\ acquiredWhileStartup \in [Clis -> BOOLEAN]

Init ==
  /\ startupLock = "free"
  /\ storeLock = "free"
  /\ storeHolder = [kind |-> "unknown", releasing |-> FALSE]
  /\ pluginLock = "free"
  /\ runtimeReady = FALSE
  /\ svc = "down"
  /\ cli = [c \in Clis |-> "idle"]
  /\ acquiredWhileStartup = [c \in Clis |-> FALSE]

(* Service steps. *)

SvcStart ==
  /\ svc = "down"
  /\ svc' = "reserving"
  /\ UNCHANGED <<startupLock, storeLock, storeHolder, pluginLock, runtimeReady, cli, acquiredWhileStartup>>

SvcReserveStartup ==
  /\ svc = "reserving" /\ startupLock = "free"
  /\ startupLock' = S
  /\ svc' = "trying"
  /\ UNCHANGED <<storeLock, storeHolder, pluginLock, runtimeReady, cli, acquiredWhileStartup>>

EffectiveDecision(kind, releasing) ==
  IF ~WaitOnUnknown /\ kind = "unknown"
    THEN "refuse"
    ELSE decideHeld(kind, releasing)

SvcTryStore ==
  /\ svc = "trying"
  /\ IF storeLock = "free"
       THEN /\ storeLock' = S
            /\ storeHolder' = [kind |-> "runtime", releasing |-> FALSE]
            /\ svc' = "booting"
       ELSE /\ UNCHANGED <<storeLock, storeHolder>>
            /\ svc' = IF EffectiveDecision(storeHolder.kind, storeHolder.releasing) = "wait"
                        THEN "waiting"
                        ELSE "refused"
  /\ UNCHANGED <<startupLock, pluginLock, runtimeReady, cli, acquiredWhileStartup>>

SvcAcquireStore ==
  /\ svc = "waiting" /\ storeLock = "free"
  /\ storeLock' = S
  /\ storeHolder' = [kind |-> "runtime", releasing |-> FALSE]
  /\ svc' = "booting"
  /\ UNCHANGED <<startupLock, pluginLock, runtimeReady, cli, acquiredWhileStartup>>

SvcWaitTimeout ==
  /\ svc = "waiting"
  /\ \E c \in Clis : storeLock = c /\ cli[c] = "stalled"
  /\ startupLock' = "free"
  /\ svc' = "timedOut"
  /\ UNCHANGED <<storeLock, storeHolder, pluginLock, runtimeReady, cli, acquiredWhileStartup>>

\* `start_node` needs `plugins.lock` (`try_lock_store_shared`) and then writes
\* `runtime.json` (`write_runtime_state`). When a plugin-guarded CLI holds
\* `plugins.lock` and waits on `startupLock` (lock-order inversion), it can
\* never drop `plugins.lock` before startup aborts.
SvcPublishRuntime ==
  /\ svc = "booting"
  /\ IF pluginLock = "free"
       THEN /\ runtimeReady' = TRUE
            /\ svc' = "published"
            /\ UNCHANGED <<startupLock, storeLock, storeHolder>>
       ELSE /\ cli[pluginLock] = "waitingStartup"
            /\ startupLock' = "free"
            /\ storeLock' = "free"
            /\ storeHolder' = [kind |-> "unknown", releasing |-> FALSE]
            /\ svc' = "pluginBusy"
            /\ UNCHANGED runtimeReady
  /\ UNCHANGED <<pluginLock, cli, acquiredWhileStartup>>

\* `serve.rs` releases `runtime-startup.lock` after `write_runtime_state` and
\* startup readiness checks complete.
SvcReleaseStartup ==
  /\ svc = "published"
  /\ startupLock' = "free"
  /\ svc' = "serving"
  /\ UNCHANGED <<storeLock, storeHolder, pluginLock, runtimeReady, cli, acquiredWhileStartup>>

(* CLI steps. *)

CliInvoke(c) ==
  /\ \/ cli[c] = "idle"
     \/ (CliCanPoll /\ cli[c] = "doneLocal" /\ ~runtimeReady)
  /\ (c \in PluginClis => pluginLock = "free")
  /\ pluginLock' = IF c \in PluginClis THEN c ELSE pluginLock
  /\ cli' = [cli EXCEPT ![c] = "checkingRuntime"]
  /\ acquiredWhileStartup' = [acquiredWhileStartup EXCEPT ![c] = FALSE]
  /\ UNCHANGED <<startupLock, storeLock, storeHolder, runtimeReady, svc>>

CliCheckRuntime(c) ==
  /\ cli[c] = "checkingRuntime"
  /\ IF runtimeReady
       THEN /\ cli' = [cli EXCEPT ![c] = "doneHttp"]
            /\ pluginLock' = IF pluginLock = c THEN "free" ELSE pluginLock
       ELSE /\ cli' = [cli EXCEPT ![c] = IF CliChecksStartupBefore THEN "checkingStartup" ELSE "tryingStore"]
            /\ UNCHANGED pluginLock
  /\ UNCHANGED <<startupLock, storeLock, storeHolder, runtimeReady, svc, acquiredWhileStartup>>

CliCheckStartup(c) ==
  /\ cli[c] = "checkingStartup"
  /\ LET hasPlugin == (c \in PluginClis) /\ PluginFailFast
         action == cliOfflineAction(startupLock # "free", FALSE, hasPlugin)
     IN CASE action = "fail_fast_for_startup" ->
               /\ cli' = [cli EXCEPT ![c] = "failedFast"]
               /\ pluginLock' = IF pluginLock = c THEN "free" ELSE pluginLock
          [] action = "wait_for_startup" ->
               /\ cli' = [cli EXCEPT ![c] = "waitingStartup"]
               /\ UNCHANGED pluginLock
          [] OTHER ->
               /\ cli' = [cli EXCEPT ![c] = "tryingStore"]
               /\ UNCHANGED pluginLock
  /\ UNCHANGED <<startupLock, storeLock, storeHolder, runtimeReady, svc, acquiredWhileStartup>>

CliWakeFromStartup(c) ==
  /\ cli[c] = "waitingStartup"
  /\ (startupLock = "free" \/ runtimeReady)
  /\ cli' = [cli EXCEPT ![c] = "checkingRuntime"]
  /\ UNCHANGED <<startupLock, storeLock, storeHolder, pluginLock, runtimeReady, svc, acquiredWhileStartup>>

CliWriteKind == IF CliMarksKind THEN "cli" ELSE "runtime"

\* Acquiring `data.lock` leaves the header `"unknown"` until `CliPublishHeader`
\* runs, modeling the non-atomic gap between `flock` and `write_all`.
CliTryStore(c) ==
  /\ cli[c] = "tryingStore"
  /\ IF storeLock = "free"
       THEN /\ storeLock' = c
            /\ storeHolder' = [kind |-> "unknown", releasing |-> FALSE]
            /\ acquiredWhileStartup' = [acquiredWhileStartup EXCEPT ![c] = (startupLock # "free")]
            /\ cli' = [cli EXCEPT ![c] = "publishingHeader"]
            /\ UNCHANGED pluginLock
       ELSE /\ UNCHANGED <<storeLock, storeHolder, acquiredWhileStartup>>
            /\ IF EffectiveDecision(storeHolder.kind, storeHolder.releasing) = "wait"
                 THEN /\ cli' = [cli EXCEPT ![c] = "waitingStore"]
                      /\ UNCHANGED pluginLock
                 ELSE IF runtimeReady
                   THEN /\ cli' = [cli EXCEPT ![c] = "doneHttp"]
                        /\ pluginLock' = IF pluginLock = c THEN "free" ELSE pluginLock
                   ELSE IF CliChecksStartupBefore /\ startupLock # "free"
                     THEN IF (c \in PluginClis) /\ PluginFailFast
                            THEN /\ cli' = [cli EXCEPT ![c] = "failedFast"]
                                 /\ pluginLock' = IF pluginLock = c THEN "free" ELSE pluginLock
                            ELSE /\ cli' = [cli EXCEPT ![c] = "waitingStartup"]
                                 /\ UNCHANGED pluginLock
                     ELSE /\ cli' = [cli EXCEPT ![c] = "refused"]
                          /\ pluginLock' = IF pluginLock = c THEN "free" ELSE pluginLock
  /\ UNCHANGED <<startupLock, runtimeReady, svc>>

CliAcquireStore(c) ==
  /\ cli[c] = "waitingStore" /\ storeLock = "free"
  /\ storeLock' = c
  /\ storeHolder' = [kind |-> "unknown", releasing |-> FALSE]
  /\ acquiredWhileStartup' = [acquiredWhileStartup EXCEPT ![c] = (startupLock # "free")]
  /\ cli' = [cli EXCEPT ![c] = "publishingHeader"]
  /\ UNCHANGED <<startupLock, pluginLock, runtimeReady, svc>>

CliPublishHeader(c) ==
  /\ cli[c] = "publishingHeader"
  /\ storeHolder' = [kind |-> CliWriteKind, releasing |-> FALSE]
  /\ cli' = [cli EXCEPT ![c] = IF CliChecksStartupAfter THEN "acquiredCheck" ELSE "openingEngine"]
  /\ UNCHANGED <<startupLock, storeLock, pluginLock, runtimeReady, svc, acquiredWhileStartup>>

CliWaitTimeout(c) ==
  /\ BoundedCliWait
  /\ cli[c] = "waitingStore"
  /\ IF storeLock = S
       THEN IF runtimeReady
              THEN /\ cli' = [cli EXCEPT ![c] = "doneHttp"]
                   /\ pluginLock' = IF pluginLock = c THEN "free" ELSE pluginLock
              ELSE IF CliChecksStartupBefore /\ startupLock # "free"
                THEN IF (c \in PluginClis) /\ PluginFailFast
                       THEN /\ cli' = [cli EXCEPT ![c] = "failedFast"]
                            /\ pluginLock' = IF pluginLock = c THEN "free" ELSE pluginLock
                       ELSE /\ cli' = [cli EXCEPT ![c] = "waitingStartup"]
                            /\ UNCHANGED pluginLock
                ELSE /\ cli' = [cli EXCEPT ![c] = "refused"]
                     /\ pluginLock' = IF pluginLock = c THEN "free" ELSE pluginLock
       ELSE /\ cli' = [cli EXCEPT ![c] = "timedOut"]
            /\ pluginLock' = IF pluginLock = c THEN "free" ELSE pluginLock
  /\ UNCHANGED <<startupLock, storeLock, storeHolder, runtimeReady, svc, acquiredWhileStartup>>

CliPostAcquireCheck(c) ==
  /\ cli[c] = "acquiredCheck"
  /\ LET hasPlugin == (c \in PluginClis) /\ PluginFailFast
         action == cliOfflineAction(startupLock # "free", TRUE, hasPlugin)
     IN CASE action = "fail_fast_for_startup" ->
               /\ storeLock' = "free"
               /\ storeHolder' = [kind |-> "unknown", releasing |-> FALSE]
               /\ pluginLock' = IF pluginLock = c THEN "free" ELSE pluginLock
               /\ cli' = [cli EXCEPT ![c] = "failedFast"]
               /\ acquiredWhileStartup' = [acquiredWhileStartup EXCEPT ![c] = FALSE]
          [] action = "yield_to_startup" ->
               /\ storeLock' = "free"
               /\ storeHolder' = [kind |-> "unknown", releasing |-> FALSE]
               /\ UNCHANGED pluginLock
               /\ cli' = [cli EXCEPT ![c] = "waitingStartup"]
               /\ acquiredWhileStartup' = [acquiredWhileStartup EXCEPT ![c] = FALSE]
          [] OTHER ->
               /\ UNCHANGED <<storeLock, storeHolder, pluginLock, acquiredWhileStartup>>
               /\ cli' = [cli EXCEPT ![c] = "openingEngine"]
  /\ UNCHANGED <<startupLock, runtimeReady, svc>>

CliStall(c) ==
  /\ CanCliStall /\ cli[c] = "openingEngine"
  /\ cli' = [cli EXCEPT ![c] = "stalled"]
  /\ UNCHANGED <<startupLock, storeLock, storeHolder, pluginLock, runtimeReady, svc, acquiredWhileStartup>>

CliFinishLocal(c) ==
  /\ cli[c] = "openingEngine"
  /\ storeLock' = "free"
  /\ storeHolder' = [kind |-> "unknown", releasing |-> FALSE]
  /\ pluginLock' = IF pluginLock = c THEN "free" ELSE pluginLock
  /\ cli' = [cli EXCEPT ![c] = "doneLocal"]
  /\ acquiredWhileStartup' = [acquiredWhileStartup EXCEPT ![c] = FALSE]
  /\ UNCHANGED <<startupLock, runtimeReady, svc>>

Next ==
  \/ SvcStart \/ SvcReserveStartup \/ SvcTryStore \/ SvcAcquireStore
  \/ SvcWaitTimeout \/ SvcPublishRuntime \/ SvcReleaseStartup
  \/ \E c \in Clis :
       CliInvoke(c) \/ CliCheckRuntime(c) \/ CliCheckStartup(c)
       \/ CliWakeFromStartup(c) \/ CliTryStore(c) \/ CliAcquireStore(c)
       \/ CliPublishHeader(c) \/ CliWaitTimeout(c) \/ CliPostAcquireCheck(c)
       \/ CliStall(c) \/ CliFinishLocal(c)

Fairness ==
  /\ WF_vars(SvcReserveStartup)
  /\ WF_vars(SvcTryStore)
  /\ WF_vars(SvcAcquireStore)
  /\ WF_vars(SvcWaitTimeout)
  /\ WF_vars(SvcPublishRuntime)
  /\ WF_vars(SvcReleaseStartup)
  /\ \A c \in Clis :
       WF_vars(CliCheckRuntime(c))
       /\ WF_vars(CliCheckStartup(c))
       /\ WF_vars(CliWakeFromStartup(c))
       /\ WF_vars(CliTryStore(c))
       /\ WF_vars(CliAcquireStore(c))
       /\ WF_vars(CliPublishHeader(c))
       /\ WF_vars(CliWaitTimeout(c))
       /\ WF_vars(CliPostAcquireCheck(c))
       /\ WF_vars(CliFinishLocal(c))

Spec == Init /\ [][Next]_vars /\ Fairness

(* Properties. *)

NeverTwoStoreHolders ==
  \A p, q \in Procs : p # q => ~(HoldingStore(p) /\ HoldingStore(q))

ServiceNeverRefusedByCli == svc # "refused"

ServiceNeverBlockedByPluginGuard == svc # "pluginBusy"

NoPluginStartupLockInversion ==
  \A c \in PluginClis : ~(pluginLock = c /\ cli[c] = "waitingStartup")

NoCliOpensAfterStartupReserved ==
  \A c \in Clis : cli[c] = "openingEngine" => ~acquiredWhileStartup[c]

ServiceStarts == svc = "reserving" ~> svc = "serving"

CliSettles ==
  \A c \in Clis :
    cli[c] \in {"checkingRuntime", "checkingStartup", "waitingStartup",
                "tryingStore", "waitingStore", "publishingHeader",
                "acquiredCheck", "openingEngine"}
      ~> cli[c] \in {"doneLocal", "doneHttp", "refused", "failedFast", "timedOut", "stalled"}

====
