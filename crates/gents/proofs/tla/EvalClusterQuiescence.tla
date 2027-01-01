---- MODULE EvalClusterQuiescence ----
\* lean: Eval.requestBlocksQuiescence, Eval.settleNodeObservation
\* crates: gents-eval
(***************************************************************************)
(* Quiescence of a two-node eval trial cluster as `settle_trial` observes  *)
(* it: the stage node, whose own request is terminal, and one peer.        *)
(*                                                                         *)
(* The stage node's replicated write reaches the peer and fires a request  *)
(* there (`Replicate`); the peer claims and finishes it, may depart (the   *)
(* case stops it, or it crashes), and its store may fail or stop answering *)
(* a read. The observer polls: it reads each node in turn (`ReadStart`,    *)
(* `ReadReturn`), enters each read into the observation through Lean       *)
(* `Eval.settleNodeObservation` and each counted request through Lean      *)
(* `Eval.requestBlocksQuiescence`, and calls the cluster quiet once two    *)
(* consecutive observations hold no blocking request and the same number   *)
(* of requests (`Decide`). The stage deadline ends the settle unquiet.     *)
(*                                                                         *)
(* Premise: a replicated write lands within the quiet window, so the       *)
(* observation that would close the window begins after it (`BeginPoll`).  *)
(*                                                                         *)
(* Safeguards, each with one broken configuration:                         *)
(* - `SettleScope = "cluster"`: every node is observed, not the stage      *)
(*   node alone.                                                           *)
(* - `UnreadablePolicy = "lean"`: a running node that cannot be read ends  *)
(*   the settle as unobservable instead of being left out.                 *)
(* - `DepartedPolicy = "lean"`: whether a node departed is asked once its  *)
(*   read returned, so a peer that stopped mid-read is not an error.       *)
(* - `ReadsBoundedByDeadline`: the deadline abandons a read still pending. *)
(***************************************************************************)
EXTENDS Naturals, LeanDecision_Eval

CONSTANTS
  SettleScope,            \* "cluster" | "stage_node"
  UnreadablePolicy,       \* "lean" | "skip"
  DepartedPolicy,         \* "lean" | "at_read_start"
  ReadsBoundedByDeadline, \* TRUE: the deadline ends a settle whose read is pending
  DeadlineEnabled,        \* TRUE: the stage has a deadline
  AllowPeerFire,          \* TRUE: the stage node's write fires a request on the peer
  AllowDepart,            \* TRUE: the peer may stop while the trial settles
  AllowReadFailure,       \* TRUE: a read of a running node may fail
  AllowHungRead           \* TRUE: the peer's store may stop answering

ASSUME /\ SettleScope \in {"cluster", "stage_node"}
       /\ UnreadablePolicy \in {"lean", "skip"}
       /\ DepartedPolicy \in {"lean", "at_read_start"}
       /\ ReadsBoundedByDeadline \in BOOLEAN
       /\ DeadlineEnabled \in BOOLEAN
       /\ AllowPeerFire \in BOOLEAN
       /\ AllowDepart \in BOOLEAN
       /\ AllowReadFailure \in BOOLEAN
       /\ AllowHungRead \in BOOLEAN

Stage == 0
Peer == 1
Nodes == {Stage, Peer}
NoTotal == 3

VARIABLES
  req,              \* per node: "none" | "pending" | "processing" | "completed"
  replicating,      \* the stage node's write is in flight to the peer
  running,          \* per node: its runtime is running
  hung,             \* per node: its store no longer answers reads
  pc,               \* "idle" | "reading" | "awaiting" | "decide"
  cursor,           \* the node the observer reads
  startedRunning,   \* whether that node was running when its read began
  obs,              \* per node: "unread" | "quiet" | "busy" | "departed" | "skipped"
  counted,          \* per node: requests it entered into the observation
  seenTotal,        \* requests counted by the last quiet observation, or NoTotal
  streak,           \* consecutive quiet observations of the same total
  result,           \* "polling" | "quiet" | "deadline" | "unobservable"
  errorNodeRunning  \* whether the node that made the settle unobservable was running

vars == <<req, replicating, running, hung, pc, cursor, startedRunning, obs, counted,
          seenTotal, streak, result, errorNodeRunning>>

TypeOK ==
  /\ req \in [Nodes -> {"none", "pending", "processing", "completed"}]
  /\ replicating \in BOOLEAN
  /\ running \in [Nodes -> BOOLEAN]
  /\ hung \in [Nodes -> BOOLEAN]
  /\ pc \in {"idle", "reading", "awaiting", "decide"}
  /\ cursor \in Nodes
  /\ startedRunning \in BOOLEAN
  /\ obs \in [Nodes -> {"unread", "quiet", "busy", "departed", "skipped"}]
  /\ counted \in [Nodes -> 0..1]
  /\ seenTotal \in 0..NoTotal
  /\ streak \in 0..2
  /\ result \in {"polling", "quiet", "deadline", "unobservable"}
  /\ errorNodeRunning \in BOOLEAN

Blocks(state) ==
  state # "none" /\ requestBlocksQuiescence(state, "enabled")

Init ==
  /\ req = [n \in Nodes |-> IF n = Stage THEN "completed" ELSE "none"]
  /\ replicating = AllowPeerFire
  /\ running = [n \in Nodes |-> TRUE]
  /\ hung = [n \in Nodes |-> FALSE]
  /\ pc = "idle"
  /\ cursor = Stage
  /\ startedRunning = TRUE
  /\ obs = [n \in Nodes |-> "unread"]
  /\ counted = [n \in Nodes |-> 0]
  /\ seenTotal = NoTotal
  /\ streak = 0
  /\ result = "polling"
  /\ errorNodeRunning = TRUE

Replicate ==
  /\ replicating
  /\ replicating' = FALSE
  /\ req' = IF running[Peer] THEN [req EXCEPT ![Peer] = "pending"] ELSE req
  /\ UNCHANGED <<running, hung, pc, cursor, startedRunning, obs, counted, seenTotal, streak,
                 result, errorNodeRunning>>

PeerClaim ==
  /\ running[Peer]
  /\ req[Peer] = "pending"
  /\ req' = [req EXCEPT ![Peer] = "processing"]
  /\ UNCHANGED <<replicating, running, hung, pc, cursor, startedRunning, obs, counted,
                 seenTotal, streak, result, errorNodeRunning>>

PeerFinish ==
  /\ running[Peer]
  /\ req[Peer] = "processing"
  /\ req' = [req EXCEPT ![Peer] = "completed"]
  /\ UNCHANGED <<replicating, running, hung, pc, cursor, startedRunning, obs, counted,
                 seenTotal, streak, result, errorNodeRunning>>

PeerDepart ==
  /\ AllowDepart
  /\ running[Peer]
  /\ running' = [running EXCEPT ![Peer] = FALSE]
  /\ UNCHANGED <<req, replicating, hung, pc, cursor, startedRunning, obs, counted, seenTotal,
                 streak, result, errorNodeRunning>>

PeerHang ==
  /\ AllowHungRead
  /\ ~hung[Peer]
  /\ hung' = [hung EXCEPT ![Peer] = TRUE]
  /\ UNCHANGED <<req, replicating, running, pc, cursor, startedRunning, obs, counted,
                 seenTotal, streak, result, errorNodeRunning>>

BeginPoll ==
  /\ result = "polling"
  /\ pc = "idle"
  /\ streak >= 1 => ~replicating
  /\ pc' = "reading"
  /\ cursor' = Stage
  /\ obs' = [n \in Nodes |-> "unread"]
  /\ counted' = [n \in Nodes |-> 0]
  /\ UNCHANGED <<req, replicating, running, hung, startedRunning, seenTotal, streak, result,
                 errorNodeRunning>>

Advance(n) ==
  IF n = Peer
  THEN pc' = "decide" /\ cursor' = cursor
  ELSE pc' = "reading" /\ cursor' = Peer

ReadStart ==
  /\ result = "polling"
  /\ pc = "reading"
  /\ IF SettleScope = "stage_node" /\ cursor # Stage
     THEN /\ obs' = [obs EXCEPT ![cursor] = "skipped"]
          /\ Advance(cursor)
          /\ UNCHANGED startedRunning
     ELSE /\ startedRunning' = running[cursor]
          /\ pc' = "awaiting"
          /\ UNCHANGED <<obs, cursor>>
  /\ UNCHANGED <<req, replicating, running, hung, counted, seenTotal, streak, result,
                 errorNodeRunning>>

ReadOutcomes(n) ==
  IF running[n] /\ ~AllowReadFailure THEN {TRUE} ELSE BOOLEAN

ReadReturn ==
  /\ result = "polling"
  /\ pc = "awaiting"
  /\ ~(hung[cursor] /\ running[cursor])
  /\ \E ok \in ReadOutcomes(cursor) :
       LET n == cursor
           asked == IF DepartedPolicy = "lean" THEN running[n] ELSE startedRunning
           seen == settleNodeObservation(asked, ok)
           mark == CASE seen = "counted" -> IF Blocks(req[n]) THEN "busy" ELSE "quiet"
                     [] seen = "departed" -> "departed"
                     [] OTHER -> "skipped"
       IN IF seen = "unobservable" /\ UnreadablePolicy = "lean"
          THEN /\ result' = "unobservable"
               /\ errorNodeRunning' = running[n]
               /\ pc' = "idle"
               /\ UNCHANGED <<obs, counted, cursor>>
          ELSE /\ obs' = [obs EXCEPT ![n] = mark]
               /\ counted' = [counted EXCEPT
                    ![n] = IF seen = "counted" /\ req[n] # "none" THEN 1 ELSE 0]
               /\ Advance(n)
               /\ UNCHANGED <<result, errorNodeRunning>>
  /\ UNCHANGED <<req, replicating, running, hung, startedRunning, seenTotal, streak>>

Decide ==
  /\ result = "polling"
  /\ pc = "decide"
  /\ LET total == counted[Stage] + counted[Peer]
         busy == \E n \in Nodes : obs[n] = "busy"
         next == IF busy THEN 0
                 ELSE IF streak >= 1 /\ seenTotal = total THEN streak + 1
                 ELSE 1
     IN /\ streak' = next
        /\ seenTotal' = IF busy THEN NoTotal ELSE total
        /\ result' = IF next = 2 THEN "quiet" ELSE result
  /\ pc' = "idle"
  /\ UNCHANGED <<req, replicating, running, hung, cursor, startedRunning, obs, counted,
                 errorNodeRunning>>

Deadline ==
  /\ DeadlineEnabled
  /\ result = "polling"
  /\ ReadsBoundedByDeadline \/ pc # "awaiting"
  /\ result' = "deadline"
  /\ pc' = "idle"
  /\ UNCHANGED <<req, replicating, running, hung, cursor, startedRunning, obs, counted,
                 seenTotal, streak, errorNodeRunning>>

Next ==
  \/ Replicate
  \/ PeerClaim
  \/ PeerFinish
  \/ PeerDepart
  \/ PeerHang
  \/ BeginPoll
  \/ ReadStart
  \/ ReadReturn
  \/ Decide
  \/ Deadline

Spec ==
  /\ Init /\ [][Next]_vars
  /\ WF_vars(Replicate)
  /\ WF_vars(PeerClaim)
  /\ WF_vars(PeerFinish)
  /\ WF_vars(BeginPoll)
  /\ WF_vars(ReadStart)
  /\ WF_vars(ReadReturn)
  /\ WF_vars(Decide)
  /\ WF_vars(Deadline)

QuietMeansNoRunnableWork ==
  result = "quiet" => \A n \in Nodes : running[n] => ~Blocks(req[n])

UnobservableOnlyForRunningNode ==
  result = "unobservable" => errorNodeRunning

SettleEnds == <>(result # "polling")

====
