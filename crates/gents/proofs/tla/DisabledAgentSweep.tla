---- MODULE DisabledAgentSweep ----
\* lean: none
\* crates: gents, gents-session, gents-store, gents-cli
\* models: Identity.GrantSets.projectBaseline, EventDelivery.Watcher.collectScoped
(***************************************************************************)
(* A User disables one Agent while the runtime's background-completion     *)
(* observer sweeps as every Agent it watches.                              *)
(*                                                                          *)
(* Disable  - `gents config agent disable` (gents `operations::agent::     *)
(*            disable`) is one transaction: the Agent's `enabled := false` *)
(*            and, through the tool-permission projection in the same      *)
(*            mutation, the removal of its baseline grant (Lean            *)
(*            `Identity.GrantSets.projectBaseline`,                        *)
(*            `disabled_agent_loses_baseline`). From its commit, a read as *)
(*            that Agent is refused ("not authorized to perform operation. *)
(*            Permission: get-collection").                                *)
(* Resolve  - the control watcher (gents `control_watcher.rs`) reads the   *)
(*            Agent documents after its debounce and resolves a snapshot   *)
(*            without the disabled Agent (`document_view/snapshot.rs`: a   *)
(*            disabled Agent has no watcher identity).                     *)
(* Publish  - the generation supervisor publishes that snapshot; only then *)
(*            does `ActiveRuntimeSnapshot::watcher_identities` drop it.    *)
(* Start    - an observer tick (`background_completion_observer.rs`        *)
(*            `run_reconcilers`) reads `watcher_identities` once.          *)
(* Read(x)  - the background-wake redrive (gents-session                   *)
(*            `background_wake_recovery.rs` `load_candidates`) queries as  *)
(*            each Agent of the tick. A refused read is `DeniedFatal`: the *)
(*            `?` there ends the observer task with `Err`, and             *)
(*            `run_agent_owned` (gents `startup.rs`) stops the runtime on  *)
(*            any finished background task; the server drains and exits 1. *)
(*            Otherwise it is the Agent's failure for the tick (Lean       *)
(*            `EventDelivery.Watcher.collectScoped`, `.denied`), or with   *)
(*            `DeniedAbortsTick` it ends the tick for every Agent.         *)
(* End      - the tick ends once every Agent of the tick was read.         *)
(* Call     - the test's next CLI call (`config agent show`) needs the     *)
(*            server's HTTP listener, which lives until the runtime stops. *)
(*                                                                          *)
(* `ServerServes`: no Agent's disable stops the server. `TickCoversLive`: *)
(* a tick that ends read every Agent it watched or recorded its failure,  *)
(* so a denied Agent never costs a healthy one its sweep. Both hold when a *)
(* refused read is that Agent's failure (green). RED: `DeniedFatal` is the *)
(* redrive as it stands, which stops the server of `gents-cli`'s          *)
(* `agent_create_clone_disable_round_trip_and_enriched_show` (the window  *)
(* between Disable and Publish opens on every disable; the 5 s tick       *)
(* decides whether a read lands in it);                                    *)
(* `DeniedAbortsTick` is a fix that catches the error around the whole    *)
(* redrive instead of per Agent.                                           *)
(***************************************************************************)

EXTENDS FiniteSets

CONSTANTS
  Agents,            \* Agents the runtime runs
  Disabled,          \* the Agent the test disables (one of Agents)
  DeniedFatal,       \* a refused read ends the runtime (the code today)
  DeniedAbortsTick   \* a refused read ends the tick for every Agent

VARIABLES
  enabled,   \* [Agents -> BOOLEAN]: Agent documents
  granted,   \* [Agents -> BOOLEAN]: baseline grant (get-collection)
  pending,   \* the control watcher resolved a snapshot not yet published
  proposed,  \* that snapshot: the Agents it watches
  snapshot,  \* the published snapshot: the watched Agents
  obs,       \* observer: idle | sweeping | done
  tick,      \* the Agents this tick watches
  read,      \* Agents of this tick read with rows
  failed,    \* Agents of this tick whose read was refused
  runtime,   \* serving | stopped
  test       \* the test: disable | call | answered | refused

vars == <<enabled, granted, pending, proposed, snapshot, obs, tick, read, failed, runtime, test>>

TypeOK ==
  /\ enabled \in [Agents -> BOOLEAN]
  /\ granted \in [Agents -> BOOLEAN]
  /\ pending \in BOOLEAN
  /\ proposed \in SUBSET Agents
  /\ snapshot \in SUBSET Agents
  /\ obs \in {"idle", "sweeping", "done"}
  /\ tick \in SUBSET Agents
  /\ read \in SUBSET Agents
  /\ failed \in SUBSET Agents
  /\ runtime \in {"serving", "stopped"}
  /\ test \in {"disable", "call", "answered", "refused"}

Init ==
  /\ enabled = [x \in Agents |-> TRUE]
  /\ granted = [x \in Agents |-> TRUE]
  /\ pending = FALSE
  /\ proposed = {}
  /\ snapshot = Agents
  /\ obs = "idle"
  /\ tick = {}
  /\ read = {}
  /\ failed = {}
  /\ runtime = "serving"
  /\ test = "disable"

\* One transaction: the document and its projected grant commit together.
Disable ==
  /\ test = "disable"
  /\ enabled' = [enabled EXCEPT ![Disabled] = FALSE]
  /\ granted' = [granted EXCEPT ![Disabled] = FALSE]
  /\ test' = "call"
  /\ UNCHANGED <<pending, proposed, snapshot, obs, tick, read, failed, runtime>>

Resolve ==
  /\ runtime = "serving"
  /\ ~pending
  /\ {x \in Agents : enabled[x]} # snapshot
  /\ pending' = TRUE
  /\ proposed' = {x \in Agents : enabled[x]}
  /\ UNCHANGED <<enabled, granted, snapshot, obs, tick, read, failed, runtime, test>>

Publish ==
  /\ runtime = "serving"
  /\ pending
  /\ snapshot' = proposed
  /\ pending' = FALSE
  /\ UNCHANGED <<enabled, granted, proposed, obs, tick, read, failed, runtime, test>>

Start ==
  /\ runtime = "serving"
  /\ obs \in {"idle", "done"}
  /\ obs' = "sweeping"
  /\ tick' = snapshot
  /\ read' = {}
  /\ failed' = {}
  /\ UNCHANGED <<enabled, granted, pending, proposed, snapshot, runtime, test>>

Read(x) ==
  /\ runtime = "serving"
  /\ obs = "sweeping"
  /\ x \in tick \ (read \cup failed)
  /\ IF granted[x]
     THEN /\ read' = read \cup {x}
          /\ UNCHANGED <<failed, obs, runtime>>
     ELSE IF DeniedFatal
          THEN /\ runtime' = "stopped"
               /\ UNCHANGED <<read, failed, obs>>
          ELSE IF DeniedAbortsTick
               THEN /\ failed' = failed \cup {x}
                    /\ obs' = "done"
                    /\ UNCHANGED <<read, runtime>>
               ELSE /\ failed' = failed \cup {x}
                    /\ UNCHANGED <<read, obs, runtime>>
  /\ UNCHANGED <<enabled, granted, pending, proposed, snapshot, tick, test>>

End ==
  /\ runtime = "serving"
  /\ obs = "sweeping"
  /\ tick \subseteq read \cup failed
  /\ obs' = "done"
  /\ UNCHANGED <<enabled, granted, pending, proposed, snapshot, tick, read, failed, runtime, test>>

Call ==
  /\ test = "call"
  /\ test' = IF runtime = "serving" THEN "answered" ELSE "refused"
  /\ UNCHANGED <<enabled, granted, pending, proposed, snapshot, obs, tick, read, failed, runtime>>

Next ==
  \/ Disable \/ Resolve \/ Publish \/ Start \/ End \/ Call
  \/ \E x \in Agents : Read(x)

Spec == Init /\ [][Next]_vars

ServerServes == runtime = "serving" /\ test # "refused"

TickCoversLive ==
  obs = "done" => \A x \in tick : granted[x] => x \in read \cup failed

====
