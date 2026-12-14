---- MODULE AgentWorkers ----
\* lean: none
\* crates: gents, gents-automation, gents-inference, gents-pack, gents-toolcalls
\* models: CanonicalOutput.Execution.WorkerLevels.level, CanonicalOutput.Execution.WorkerLevels.admit, CanonicalOutput.Execution.WorkerLevels.lane, CanonicalOutput.Execution.WorkerCapacity.wait, CanonicalOutput.Execution.WorkerCapacity.beginWait, CanonicalOutput.Execution.WorkerCapacity.endWait, CanonicalOutput.Execution.WorkerCapacity.releasesWhileWaiting, CanonicalOutput.Execution.WorkerCapacity.inProcessCallsKeepTheWorker, CanonicalOutput.Execution.WorkerCapacity.mayWaitWorkerless, Triggers.Durable.observedClaimAllowed
\* Turns of one Agent that each start a delegate of the same Agent and wait
\* for its result, against the Agent's request workers and its backend's
\* admission pool.
\*
\* A request takes a worker when the runtime dequeues it from the Agent's
\* executor queue for its level (`AgentDispatcher`, `run_slot_workers`). With
\* `ReleaseOnWait` it holds that worker only while it does active work and
\* gives it back only while its tool call sits through a foreground external
\* process, so a request that waits returns to "returning" and takes a worker
\* again, ahead of the requests still "queued" for its level (Lean
\* `WorkerCapacity.acquire` refuses while a resumer is queued). A turn waits
\* for its delegate's result the same way, by sitting through a `process wait`
\* or a `bash sleep`; every other tool call — a WASM plugin, the embedder, a
\* file edit, a database write — runs inside the request's own process, so
\* the request keeps its worker for it (Lean
\* `WorkerCapacity.releasesWhileWaiting`). A level lets only so many requests
\* wait with their worker given back: past that cap a waiting request keeps its
\* worker, as it does for a tool call in its own process, so a level starts no
\* daemon and no process per waiting request (Lean
\* `WorkerCapacity.mayWaitWorkerless`). A parallel batch runs a call that works
\* in the request's own process beside one that waits, and that call needs the
\* worker the wait would lend, so one in flight holds it (Lean
\* `WorkerCapacity.inProcessCallsKeepTheWorker`). Without `ReleaseOnWait` the
\* request holds its worker from admission until it ends, its tool calls included
\* (`AgentDaemon::run`). A request's level is its causal hop, capped at the
\* last level (Lean `WorkerLevels.level`); each level has `LevelWorkers`
\* workers and admits a request only while one is free (Lean
\* `WorkerLevels.admit`). Every model call also takes a permit from the
\* backend's admission pool (`BackendAdmissionController::acquire`), shared
\* by the Agent's calls and by plugin model calls (`BackendCallPools`); the
\* permit is released when the call's stream ends, before its tool calls run
\* (`hold_stream_guard_mapped`, `owned_loop_stream`).
\*
\* A request's worker belongs to the request, not to the handles it lends out:
\* the request's end gives the worker back, so a hook clone a background owner
\* keeps past that end holds no worker (Lean `WorkerCapacity.release`).
\*
\* Backgrounding leaves the cap and the worker where they are: a call a request
\* hands to the background is no wait of the request, so the request neither
\* takes a wait slot nor gives its worker back for it. Nothing here bounds
\* backgrounded work, and nothing here needs to: the background budget bounds
\* it (`Background.maxBackgroundedPerParent`, which `Background.admitBackground`
\* checks against the parent's live backgrounded rows), and the handoff
\* reserves a slot before it commits (`reserve_background_slot_in_txn`), so a
\* parent starts no backgrounded call without one. This spec's wait cap is the
\* bound for foreground waits alone (Lean `WorkerCapacity.mayWaitWorkerless`).
\*
\* A root turn makes a model call whose tool call starts its delegate at hop
\* one (`agent_new`), then waits in its turn for the delegate's result: the
\* model keeps the turn open with tool calls that poll or sleep. The delegate
\* makes a model call and then, with `PluginCalls`, a plugin model call from
\* its tool calls. A wait that times out is not modelled: the turn waits
\* until its delegate ends, so a delegate that cannot start never ends it.
\*
\* A turn that starts writes its session's title audit, an auxiliary request:
\* the one request the session queue offers while the session has a request
\* running. A worker starts it as a task of its own and holds no worker for it
\* (`spawn_auxiliary_request`); its model call takes a backend permit. With
\* `AuxiliaryLane` it waits in a lane whose worker only starts auxiliary
\* requests (Lean `WorkerLevels.lane`); without it, it waits on the first
\* level for a worker no request holds. With `TurnsEnd` FALSE a turn may stay
\* open for as long as it likes (a long wait, a hung call): the title must
\* start all the same.
\*
\* A delegate that ends wakes its turn's session with its result (a request
\* at hop zero on that session). A worker may dequeue the wake while the turn
\* still runs, since one Agent's requests are not serialized. The claim
\* decides whether it runs (`claim_queue_allows`, Lean
\* `Triggers.Durable.observedClaimAllowed`): a request runs its session's turn
\* only while no other request of the session is running or arrived before
\* it. Both claims write the session's document, so two concurrent claims of
\* one session commit one at a time and the claim is one step here. A refused
\* wake returns to pending, freeing its worker, and is offered again.
\* `SessionGate` FALSE claims without that decision.
\*
\* `Levels = 1` with `LevelWorkers = BackendLimit` pins one level for every hop,
\* sized by the backend's `max_concurrent`. `PermitAcrossTools` keeps a turn's
\* permit while its tool calls run. `PluginOwnLimiter` gives plugin calls a
\* limiter of their own sized like the backend, as `ModelCallLimiters` did.
\* `AuxiliaryLane` FALSE pins an auxiliary request waiting on the first level
\* for a worker no request holds.
\*
\* Chains deeper than `Levels` share the last level, where a turn waiting on
\* its own delegate can again hold the worker the delegate needs; that bound is
\* not modelled here.
EXTENDS Naturals, FiniteSets

CONSTANTS
  Roots,            \* root turns, each starting one delegate
  Levels,           \* worker levels (`WorkerLevels.levels`)
  LevelWorkers,     \* workers per level (`WorkerLevels.resolveLevelWorkers`)
  BackendLimit,     \* the backend's `max_concurrent`
  PluginCalls,      \* each delegate makes a plugin model call from its tools
  PermitAcrossTools,
  PluginOwnLimiter,
  AuxiliaryLane,
  TurnsEnd,         \* a turn whose delegate ended ends
  SessionGate,
  ReleaseOnWait,    \* a request gives its worker back while it waits
  WaitCap,          \* the most requests of a level that may wait without a worker
  WaitCapped,       \* a request past that cap keeps its worker while it waits
  ResumersFirst,    \* a level admits no request while one of its requests returns
  ReturnNeedsRoom,  \* a returning request takes a worker only where one is free
  SiblingInProcessCall,     \* the batch a wait runs in also runs a call here
  InProcessCallHoldsWorker \* that wait keeps the worker

ASSUME /\ Roots \in Nat \ {0}
       /\ Levels \in Nat \ {0}
       /\ LevelWorkers \in Nat \ {0}
       /\ BackendLimit \in Nat \ {0}
       /\ PluginCalls \in BOOLEAN
       /\ PermitAcrossTools \in BOOLEAN
       /\ PluginOwnLimiter \in BOOLEAN
       /\ AuxiliaryLane \in BOOLEAN
       /\ TurnsEnd \in BOOLEAN
       /\ SessionGate \in BOOLEAN
       /\ ReleaseOnWait \in BOOLEAN
       /\ WaitCap \in Nat
       /\ WaitCapped \in BOOLEAN
       /\ ResumersFirst \in BOOLEAN
       /\ ReturnNeedsRoom \in BOOLEAN
       /\ SiblingInProcessCall \in BOOLEAN
       /\ InProcessCallHoldsWorker \in BOOLEAN

VARIABLES
  phase,    \* per request
  permit,   \* per request: holds an agent model-call permit
  plugin,   \* per delegate: holds a plugin model-call permit
  title,    \* per root: its session's title audit
  wake      \* per root: the wake its delegate's result sends its session

vars == <<phase, permit, plugin, title, wake>>

RootIds == 1..Roots
ChildIds == (Roots + 1)..(2 * Roots)
Requests == RootIds \cup ChildIds
Child(r) == r + Roots
Parent(c) == c - Roots
Hop(q) == IF q \in RootIds THEN 0 ELSE 1
Level(q) == IF Hop(q) < Levels - 1 THEN Hop(q) ELSE Levels - 1

\* `returning` and `working` exist only where `ReleaseOnWait` does; without it
\* a request holds its worker across its waits and never takes either phase.
Phases == {"idle", "queued", "ready", "calling", "tools", "plugin", "waiting", "done"}
           \cup (IF ReleaseOnWait THEN {"held", "returning", "working"} ELSE {})
TitlePhases == {"idle", "queued", "started", "calling", "done"}
WakePhases == {"idle", "queued", "claiming", "running", "done"}

\* A request that sits through a foreground external process waits in
\* "tools"; one that waits for its delegate's result waits in "waiting". Any
\* other tool call does its work in the request's own process, so the request
\* keeps its worker for it, as it does for a plugin call. A wait that ended
\* queues the request in "returning" for a worker of its level, and the worker
\* it takes runs its remaining work in "working".
WaitPhase(q) == phase[q] \in {"tools", "waiting", "held"}

\* A request that waits in "held" kept its worker: its level is at its cap of
\* workerless waits. Without `ReleaseOnWait` every wait keeps it.
HoldsWorker(q) ==
  phase[q] \in {"ready", "calling", "plugin", "working", "held"}
    \/ (~ReleaseOnWait /\ WaitPhase(q))
WakeHoldsWorker(r) == wake[r] \in {"claiming", "running"}
Live(l) ==
  Cardinality({q \in Requests : HoldsWorker(q) /\ Level(q) = l})
    + (IF l = 0 THEN Cardinality({r \in RootIds : WakeHoldsWorker(r)}) ELSE 0)
\* The requests of a level that wait with their worker given back; each one has
\* a daemon and a process of its own.
Workerless(l) ==
  Cardinality({q \in Requests : ReleaseOnWait /\ WaitPhase(q) /\ phase[q] # "held"
                               /\ Level(q) = l})
\* A request lends its worker for a wait only while none of its calls works in
\* its own process, where nothing else of its batch would run (Lean
\* `WorkerCapacity.inProcessCallsKeepTheWorker`). Lean
\* `WorkerCapacity.mayWaitWorkerless`: a level lets only its cap of requests
\* wait without a worker, and without the cap every one of them does.
LendsWorkerForWait(l) ==
  ReleaseOnWait
    /\ (~WaitCapped \/ Workerless(l) < WaitCap)
    /\ (~SiblingInProcessCall \/ ~InProcessCallHoldsWorker)

\* Where a request that enters its wait stands: it keeps its worker, in "held",
\* where its level is at its cap of workerless waits.
WaitIn(q, unlocked) ==
  IF ReleaseOnWait /\ ~LendsWorkerForWait(Level(q)) THEN "held" ELSE unlocked

\* A request whose wait ended takes a worker back ahead of the requests still
\* queued for its level.
Returning(l) == Cardinality({q \in Requests : phase[q] = "returning" /\ Level(q) = l})
\* Where a request stands once its stream ended and its wait is over: it has
\* work again, holding a worker with `ReleaseOnWait` and the one it kept
\* without it.
ChildWork(c) == phase[c] = (IF ReleaseOnWait THEN "working" ELSE "tools")
RootWork(r) == phase[r] = (IF ReleaseOnWait THEN "working" ELSE "waiting")
\* Where a wait that ended leaves the request: one that gave its worker back
\* queues for one and one that kept it has its work again.
AfterWait(q) == IF phase[q] = "held" THEN "working" ELSE "returning"
TurnOpen(r) ==
  phase[r] \in {"ready", "calling", "waiting"}
    \/ (ReleaseOnWait /\ phase[r] \in {"held", "returning", "working"})

PluginHeld == Cardinality({c \in ChildIds : plugin[c]})
TitlesCalling == Cardinality({r \in RootIds : title[r] = "calling"})
PoolHeld ==
  Cardinality({q \in Requests : permit[q]})
    + TitlesCalling
    + (IF PluginOwnLimiter THEN 0 ELSE PluginHeld)
PoolFree == PoolHeld < BackendLimit
PluginFree == IF PluginOwnLimiter THEN PluginHeld < BackendLimit ELSE PoolFree

ServerInFlight ==
  Cardinality({q \in Requests : phase[q] = "calling"}) + PluginHeld + TitlesCalling

TypeOK ==
  /\ phase \in [Requests -> Phases]
  /\ permit \in [Requests -> BOOLEAN]
  /\ plugin \in [ChildIds -> BOOLEAN]
  /\ title \in [RootIds -> TitlePhases]
  /\ wake \in [RootIds -> WakePhases]

Init ==
  /\ phase = [q \in Requests |-> IF q \in RootIds THEN "queued" ELSE "idle"]
  /\ permit = [q \in Requests |-> FALSE]
  /\ plugin = [c \in ChildIds |-> FALSE]
  /\ title = [r \in RootIds |-> "idle"]
  /\ wake = [r \in RootIds |-> "idle"]

Admit(q) ==
  /\ phase[q] = "queued"
  /\ Live(Level(q)) < LevelWorkers
  /\ (~ResumersFirst \/ Returning(Level(q)) = 0)
  /\ phase' = [phase EXCEPT ![q] = "ready"]
  /\ title' = IF q \in RootIds THEN [title EXCEPT ![q] = "queued"] ELSE title
  /\ UNCHANGED <<permit, plugin, wake>>

TitleStart(r) ==
  /\ title[r] = "queued"
  /\ AuxiliaryLane \/ Live(0) < LevelWorkers
  /\ title' = [title EXCEPT ![r] = "started"]
  /\ UNCHANGED <<phase, permit, plugin, wake>>

TitleCall(r) ==
  /\ title[r] = "started"
  /\ PoolFree
  /\ title' = [title EXCEPT ![r] = "calling"]
  /\ UNCHANGED <<phase, permit, plugin, wake>>

TitleEnds(r) ==
  /\ title[r] = "calling"
  /\ title' = [title EXCEPT ![r] = "done"]
  /\ UNCHANGED <<phase, permit, plugin, wake>>

Call(q) ==
  /\ phase[q] = "ready"
  /\ PoolFree
  /\ phase' = [phase EXCEPT ![q] = "calling"]
  /\ permit' = [permit EXCEPT ![q] = TRUE]
  /\ UNCHANGED <<plugin, title, wake>>

\* The stream ends; the root's tool call dispatches its delegate. The request
\* enters its wait in "held" where its level lends it no worker and in the
\* phase its wait has without one.
StreamEnds(q) ==
  /\ phase[q] = "calling"
  /\ permit' = [permit EXCEPT ![q] = PermitAcrossTools]
  /\ IF q \in RootIds
       THEN phase' = [phase EXCEPT ![q] = WaitIn(q, "waiting"), ![Child(q)] = "queued"]
       ELSE phase' = [phase EXCEPT ![q] = WaitIn(q, "tools")]
  /\ UNCHANGED <<plugin, title, wake>>

PluginStart(c) ==
  /\ ChildWork(c)
  /\ PluginCalls
  /\ PluginFree
  /\ phase' = [phase EXCEPT ![c] = "plugin"]
  /\ plugin' = [plugin EXCEPT ![c] = TRUE]
  /\ UNCHANGED <<permit, title, wake>>

PluginEnds(c) ==
  /\ phase[c] = "plugin"
  /\ phase' = [phase EXCEPT ![c] = "done"]
  /\ plugin' = [plugin EXCEPT ![c] = FALSE]
  /\ permit' = [permit EXCEPT ![c] = FALSE]
  /\ wake' = [wake EXCEPT ![Parent(c)] = "queued"]
  /\ UNCHANGED <<title>>

ChildEnds(c) ==
  /\ ChildWork(c)
  /\ ~PluginCalls
  /\ phase' = [phase EXCEPT ![c] = "done"]
  /\ permit' = [permit EXCEPT ![c] = FALSE]
  /\ wake' = [wake EXCEPT ![Parent(c)] = "queued"]
  /\ UNCHANGED <<plugin, title>>

RootEnds(r) ==
  /\ RootWork(r)
  /\ phase[Child(r)] = "done"
  /\ phase' = [phase EXCEPT ![r] = "done"]
  /\ permit' = [permit EXCEPT ![r] = FALSE]
  /\ UNCHANGED <<plugin, title, wake>>

\* A wait ended: the external process the request sat through returned, or
\* the delegate it waited on ended. A request that gave its worker back for
\* the wait queues for a worker; one that kept it — because its level was at
\* its cap of workerless waits — has its work again.
Resume(q) ==
  /\ ReleaseOnWait
  /\ WaitPhase(q)
  /\ (q \in RootIds => phase[Child(q)] = "done")
  /\ phase' = [phase EXCEPT ![q] = AfterWait(q)]
  /\ UNCHANGED <<permit, plugin, title, wake>>

\* The request takes a worker back and runs the work its wait left it.
Return(q) ==
  /\ phase[q] = "returning"
  /\ (~ReturnNeedsRoom \/ Live(Level(q)) < LevelWorkers)
  /\ phase' = [phase EXCEPT ![q] = "working"]
  /\ UNCHANGED <<permit, plugin, title, wake>>

\* A wake waits for a worker of its level the way a request does: it is
\* dequeued only where none of that level returns from a wait.
WakeDequeue(r) ==
  /\ wake[r] = "queued"
  /\ Live(0) < LevelWorkers
  /\ (~ResumersFirst \/ Returning(0) = 0)
  /\ wake' = [wake EXCEPT ![r] = "claiming"]
  /\ UNCHANGED <<phase, permit, plugin, title>>

WakeClaim(r) ==
  /\ wake[r] = "claiming"
  /\ ~SessionGate \/ ~TurnOpen(r)
  /\ wake' = [wake EXCEPT ![r] = "running"]
  /\ UNCHANGED <<phase, permit, plugin, title>>

WakeRefused(r) ==
  /\ wake[r] = "claiming"
  /\ SessionGate /\ TurnOpen(r)
  /\ wake' = [wake EXCEPT ![r] = "queued"]
  /\ UNCHANGED <<phase, permit, plugin, title>>

WakeEnds(r) ==
  /\ wake[r] = "running"
  /\ wake' = [wake EXCEPT ![r] = "done"]
  /\ UNCHANGED <<phase, permit, plugin, title>>

Next ==
  \/ \E q \in Requests : Admit(q) \/ Call(q) \/ StreamEnds(q) \/ Resume(q) \/ Return(q)
  \/ \E c \in ChildIds : PluginStart(c) \/ PluginEnds(c) \/ ChildEnds(c)
  \/ \E r \in RootIds : RootEnds(r) \/ TitleStart(r) \/ TitleCall(r) \/ TitleEnds(r)
  \/ \E r \in RootIds : WakeDequeue(r) \/ WakeClaim(r) \/ WakeRefused(r) \/ WakeEnds(r)

\* Admission and both pools serve their waiters in order; strong fairness is
\* that order's abstraction.
Fairness ==
  /\ \A q \in Requests :
       SF_vars(Admit(q)) /\ SF_vars(Call(q)) /\ WF_vars(StreamEnds(q))
         /\ (ReleaseOnWait => (SF_vars(Resume(q)) /\ SF_vars(Return(q))))
  /\ \A c \in ChildIds :
       SF_vars(PluginStart(c)) /\ WF_vars(PluginEnds(c)) /\ WF_vars(ChildEnds(c))
  /\ \A r \in RootIds :
       /\ TurnsEnd => WF_vars(RootEnds(r))
       /\ SF_vars(TitleStart(r)) /\ SF_vars(TitleCall(r)) /\ WF_vars(TitleEnds(r))
       /\ SF_vars(WakeDequeue(r)) /\ SF_vars(WakeClaim(r)) /\ WF_vars(WakeRefused(r))
       /\ WF_vars(WakeEnds(r))

Spec == Init /\ [][Next]_vars /\ Fairness

\* The server never runs more of the backend's calls than it admits.
ServerWithinLimit == ServerInFlight <= BackendLimit

\* A config with `ReleaseOnWait` off pins a request that holds its worker from
\* admission to its end, so no request is ever in a phase only the release has.
OldPhasesOnly == ~ReleaseOnWait => \A q \in Requests : phase[q] \notin {"returning", "working"}

WorkersWithinLevels == \A l \in 0..(Levels - 1) : Live(l) <= LevelWorkers

\* A level never lends more workers than its cap: with the cap the daemons a
\* level starts stay within its workers and its cap, not grow with its requests.
WaitsWithinCap == \A l \in 0..(Levels - 1) : Workerless(l) <= WaitCap

\* A wait whose batch also runs a call in the request's own process keeps the
\* worker, so that call runs on one (Lean
\* `WorkerCapacity.inProcessCallsKeepTheWorker`).
InProcessCallsHoldTheWorker ==
  \A q \in Requests : (SiblingInProcessCall /\ WaitPhase(q)) => HoldsWorker(q)

\* Every turn gets its delegate's result: no turn waits forever on a delegate
\* that cannot start.
AllDone ==
  <>(/\ \A q \in Requests : phase[q] = "done"
     /\ \A r \in RootIds : wake[r] = "done")

\* A session runs one turn at a time: its wake never runs beside its turn.
OneTurnPerSession == \A r \in RootIds : ~(TurnOpen(r) /\ wake[r] = "running")

\* A request queued for a worker is not passed over by one that has not
\* started: neither a request nor a wake is dequeued while its level returns
\* from a wait (Lean `WorkerCapacity.resumers_go_first`, `acquire_unbound`).
ResumersGoFirst ==
  [][(\A q \in Requests :
        (phase[q] = "queued" /\ phase'[q] = "ready")
          => Returning(Level(q)) = 0)
     /\ (\A r \in RootIds :
        (wake[r] = "queued" /\ wake'[r] = "claiming")
          => Returning(0) = 0)]_vars

\* A returning request takes a worker only where its level has room for it, so
\* a level never runs more requests than its workers.
ReturnHasRoom ==
  [][\A q \in Requests :
       (phase[q] = "returning" /\ phase'[q] = "working")
         => Live(Level(q)) < LevelWorkers]_vars

\* Every request gets a worker: no request waits on a long tool or on a
\* delegate and keeps the place another request needs.
EveryRequestStarts ==
  \A q \in Requests : (phase[q] = "queued") ~> (phase[q] # "queued")

\* A session's title audit starts however long its turn stays open.
TitlesStart == \A r \in RootIds : (title[r] = "queued") ~> (title[r] # "queued")
====
