---- MODULE PairingSweepScoping ----
\* lean: none
\* crates: gents-p2p
\* models: PairingReconcile.Supervisor.retry
(***************************************************************************)
(* The pairing reconciler loop (`run_pairing_reconciler_loop`, sweep.rs)   *)
(* racing Tokio's `tokio::time::interval` timer wheel against connection     *)
(* events, scoped document-change batches, and a test observer             *)
(* (`pairing_batch_scoping_reconciles_changed_peer_preserves_dropped_and_  *)
(* falls_back` in `tests/sweep.rs`).                                       *)
(*                                                                         *)
(* On healthy startup (`PairingReconcile.Supervisor.retry(0)`), the        *)
(* explicit startup sweep runs before `loop { select! { biased; ... } }`.  *)
(* Tokio's `interval(sweep_interval)` creates an immediate `t = 0` tick;   *)
(* Tokio's millisecond-quantized timer wheel may leave it unready for up   *)
(* to 1 ms (`TimerWheelFire`) before becoming ready (`intervalReady`).     *)
(* A failed startup sweep (`Supervisor.retry(1)`) leaves the initial tick  *)
(* unreset for `immediateFirstIntervalTick`.                              *)
(*                                                                         *)
(* Safeguards modeled:                                                     *)
(*  - `ResetIntervalOnHealthyStartup`: `interval.reset()` runs only on     *)
(*    `SweepStatus::Succeeded`, consuming the `t = 0` tick.                *)
(*  - `WaitSweepCompleted`: the observer synchronizes on post-sweep        *)
(*    `PairingStateStore::end_sweep` (`sweep_completed` /                  *)
(*    `completed_sweeps`) rather than mid-sweep `load_desired`.            *)
(***************************************************************************)
EXTENDS Naturals, Sequences

CONSTANTS
  ResetIntervalOnHealthyStartup,
  WaitSweepCompleted

ASSUME ResetIntervalOnHealthyStartup \in BOOLEAN
ASSUME WaitSweepCompleted \in BOOLEAN

VARIABLES
  rcPhase,          \* "startup_init" | "startup_read" | "idle"
  startupCompleted, \* TRUE once StartupSweepFinish completes
  sweepNotified,    \* signal observed by the test observer
  timerTickPending, \* TRUE when unreset t = 0 interval tick may fire
  intervalReady,    \* TRUE when interval.tick() is Poll::Ready
  dropped,          \* subset of {"a", "b"} awaiting reconnect replay
  connQueue,        \* sequence of connection events ("disconnect_ab", "reconnect_b")
  subQueue,         \* sequence of scoped doc batches ("desired_a")
  obsPhase,         \* "waiting_startup" | "awaiting_scoped" | "observed_scoped" | "awaiting_reconnect" | "done"
  obsCleared,       \* TRUE once observer cleared desired_reads for scoped phase
  readsAfterClear,  \* sequence of peer reads ("a" or "b") observed after clear before reconnect
  replayedB         \* TRUE once peer-b was replayed on reconnect while in dropped

vars == <<rcPhase, startupCompleted, sweepNotified, timerTickPending, intervalReady,
          dropped, connQueue, subQueue, obsPhase, obsCleared, readsAfterClear, replayedB>>

Peers == {"a", "b"}

TypeOK ==
  /\ rcPhase \in {"startup_init", "startup_read", "idle"}
  /\ startupCompleted \in BOOLEAN
  /\ sweepNotified \in BOOLEAN
  /\ timerTickPending \in BOOLEAN
  /\ intervalReady \in BOOLEAN
  /\ dropped \subseteq Peers
  /\ connQueue \in Seq({"disconnect_ab", "reconnect_b"})
  /\ subQueue \in Seq({"desired_a"})
  /\ obsPhase \in {"waiting_startup", "awaiting_scoped", "observed_scoped", "awaiting_reconnect", "done"}
  /\ obsCleared \in BOOLEAN
  /\ readsAfterClear \in Seq(Peers)
  /\ replayedB \in BOOLEAN

Init ==
  /\ rcPhase = "startup_init"
  /\ startupCompleted = FALSE
  /\ sweepNotified = FALSE
  /\ timerTickPending = TRUE
  /\ intervalReady = FALSE
  /\ dropped = {}
  /\ connQueue = <<>>
  /\ subQueue = <<>>
  /\ obsPhase = "waiting_startup"
  /\ obsCleared = FALSE
  /\ readsAfterClear = <<>>
  /\ replayedB = FALSE

RecordReads(seq) ==
  IF obsCleared /\ obsPhase \in {"awaiting_scoped", "observed_scoped"}
  THEN readsAfterClear \o seq
  ELSE readsAfterClear

(* Reconciler: startup sweep reads desired peers mid-sweep. *)
StartupSweepRead ==
  /\ rcPhase = "startup_init"
  /\ rcPhase' = "startup_read"
  /\ sweepNotified' = IF WaitSweepCompleted THEN sweepNotified ELSE TRUE
  /\ UNCHANGED <<startupCompleted, timerTickPending, intervalReady, dropped,
                 connQueue, subQueue, obsPhase, obsCleared, readsAfterClear, replayedB>>

(* Reconciler: finishes startup sweep, clears dropped, conditionally resets interval, calls end_sweep. *)
StartupSweepFinish ==
  /\ rcPhase = "startup_read"
  /\ rcPhase' = "idle"
  /\ startupCompleted' = TRUE
  /\ sweepNotified' = TRUE
  /\ dropped' = {}
  /\ timerTickPending' = IF ResetIntervalOnHealthyStartup THEN FALSE ELSE TRUE
  /\ intervalReady' = FALSE
  /\ UNCHANGED <<connQueue, subQueue, obsPhase, obsCleared, readsAfterClear, replayedB>>

(* TimerWheel: Tokio's millisecond-quantized timer wheel crosses t = 0 deadline. *)
TimerWheelFire ==
  /\ timerTickPending
  /\ ~intervalReady
  /\ intervalReady' = TRUE
  /\ UNCHANGED <<rcPhase, startupCompleted, sweepNotified, timerTickPending,
                 dropped, connQueue, subQueue, obsPhase, obsCleared, readsAfterClear, replayedB>>

(* Reconciler: biased select picks interval.tick() when intervalReady is TRUE. *)
IntervalTickSweep ==
  /\ rcPhase = "idle"
  /\ intervalReady
  /\ intervalReady' = FALSE
  /\ timerTickPending' = FALSE
  /\ dropped' = {}
  /\ readsAfterClear' = RecordReads(<<"a", "b">>)
  /\ UNCHANGED <<rcPhase, startupCompleted, sweepNotified, connQueue, subQueue,
                 obsPhase, obsCleared, replayedB>>

(* Reconciler: connections.recv() drains disconnects before subscription.recv(). *)
ConnRecvDisconnect ==
  /\ rcPhase = "idle"
  /\ ~intervalReady
  /\ connQueue # <<>>
  /\ Head(connQueue) = "disconnect_ab"
  /\ connQueue' = Tail(connQueue)
  /\ dropped' = dropped \cup {"a", "b"}
  /\ UNCHANGED <<rcPhase, startupCompleted, sweepNotified, timerTickPending, intervalReady,
                 subQueue, obsPhase, obsCleared, readsAfterClear, replayedB>>

(* Reconciler: connections.recv() handles peer-b reconnect and runs full sweep. *)
ConnRecvReconnectB ==
  /\ rcPhase = "idle"
  /\ ~intervalReady
  /\ connQueue # <<>>
  /\ Head(connQueue) = "reconnect_b"
  /\ connQueue' = Tail(connQueue)
  /\ replayedB' = (replayedB \/ ("b" \in dropped))
  /\ dropped' = {}
  /\ readsAfterClear' = RecordReads(<<"a", "b">>)
  /\ UNCHANGED <<rcPhase, startupCompleted, sweepNotified, timerTickPending, intervalReady,
                 subQueue, obsPhase, obsCleared>>

(* Reconciler: subscription.recv() runs scoped sweep for peer-a, preserving peer-b in dropped. *)
SubRecvScoped ==
  /\ rcPhase = "idle"
  /\ ~intervalReady
  /\ connQueue = <<>>
  /\ subQueue # <<>>
  /\ Head(subQueue) = "desired_a"
  /\ subQueue' = Tail(subQueue)
  /\ dropped' = dropped \ {"a"}
  /\ readsAfterClear' = RecordReads(<<"a">>)
  /\ UNCHANGED <<rcPhase, startupCompleted, sweepNotified, timerTickPending, intervalReady,
                 connQueue, obsPhase, obsCleared, replayedB>>

(* Observer: wakes on sweepNotified, clears desired_reads, emits disconnects + scoped peer-a. *)
ClearAndEmitScoped ==
  /\ obsPhase = "waiting_startup"
  /\ sweepNotified
  /\ obsCleared' = TRUE
  /\ readsAfterClear' = <<>>
  /\ connQueue' = connQueue \o <<"disconnect_ab">>
  /\ subQueue' = subQueue \o <<"desired_a">>
  /\ obsPhase' = "awaiting_scoped"
  /\ UNCHANGED <<rcPhase, startupCompleted, sweepNotified, timerTickPending, intervalReady,
                 dropped, replayedB>>

(* Observer: observes scoped sweep completion after peer-a read. *)
ObserveScopedReads ==
  /\ obsPhase = "awaiting_scoped"
  /\ rcPhase = "idle"
  /\ connQueue = <<>>
  /\ subQueue = <<>>
  /\ Len(readsAfterClear) > 0
  /\ obsPhase' = "observed_scoped"
  /\ UNCHANGED <<rcPhase, startupCompleted, sweepNotified, timerTickPending, intervalReady,
                 dropped, connQueue, subQueue, obsCleared, readsAfterClear, replayedB>>

(* Observer: emits peer-b reconnect. *)
EmitReconnect ==
  /\ obsPhase = "observed_scoped"
  /\ connQueue' = connQueue \o <<"reconnect_b">>
  /\ obsPhase' = "awaiting_reconnect"
  /\ UNCHANGED <<rcPhase, startupCompleted, sweepNotified, timerTickPending, intervalReady,
                 dropped, subQueue, obsCleared, readsAfterClear, replayedB>>

(* Observer: observes reconnect replay of peer-b. *)
ObserveReconnect ==
  /\ obsPhase = "awaiting_reconnect"
  /\ rcPhase = "idle"
  /\ connQueue = <<>>
  /\ replayedB
  /\ obsPhase' = "done"
  /\ UNCHANGED <<rcPhase, startupCompleted, sweepNotified, timerTickPending, intervalReady,
                 dropped, connQueue, subQueue, obsCleared, readsAfterClear, replayedB>>

Done ==
  /\ obsPhase = "done"
  /\ rcPhase = "idle"
  /\ UNCHANGED vars

Next ==
  \/ StartupSweepRead
  \/ StartupSweepFinish
  \/ TimerWheelFire
  \/ IntervalTickSweep
  \/ ConnRecvDisconnect
  \/ ConnRecvReconnectB
  \/ SubRecvScoped
  \/ ClearAndEmitScoped
  \/ ObserveScopedReads
  \/ EmitReconnect
  \/ ObserveReconnect
  \/ Done

Fairness ==
  /\ WF_vars(StartupSweepRead)
  /\ WF_vars(StartupSweepFinish)
  /\ WF_vars(TimerWheelFire)
  /\ WF_vars(IntervalTickSweep)
  /\ WF_vars(ConnRecvDisconnect)
  /\ WF_vars(ConnRecvReconnectB)
  /\ WF_vars(SubRecvScoped)
  /\ WF_vars(ClearAndEmitScoped)
  /\ WF_vars(ObserveScopedReads)
  /\ WF_vars(EmitReconnect)
  /\ WF_vars(ObserveReconnect)

Spec == Init /\ [][Next]_vars /\ Fairness

ObserverWaitsForCompletedSweep ==
  (obsPhase # "waiting_startup") => startupCompleted

ScopedReadsOnlyPeerA ==
  /\ (obsPhase = "awaiting_scoped") => (readsAfterClear \in {<<>>, <<"a">>})
  /\ (obsPhase = "observed_scoped") => (readsAfterClear = <<"a">>)

DroppedPreservedForPeerB ==
  (obsPhase = "observed_scoped") => ("b" \in dropped)

ReconnectReplaysPeerB ==
  (obsPhase = "done") => replayedB

ScopingCompletes ==
  <>(obsPhase = "done")

====
