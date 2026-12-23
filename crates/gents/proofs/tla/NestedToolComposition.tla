---- MODULE NestedToolComposition ----
\* lean: none
\* crates: gents-loop, gents-toolcalls
\* models: ToolPolicy.PluginCalls.childDispatcherAt, ToolPolicy.CallEnvelope.derive

\* Concurrent interleaving of nested plugin `tool_calls` (depth 0 -> depth 1 ->
\* depth 2, up to `MaxDepth`), concurrent interruption/cancellation with
\* separate per-slot durable writes, descendant-first settlement, and shared
\* fatal hook termination propagation across dropped intermediate futures.
\*
\* Safeguards, each removed by one constant:
\*   EnforceDepthCap              no call reaching `MaxDepth` receives a child
\*                                dispatcher (`DepthBounded`).
\*   SettleChildrenBeforeParent   every durable stop/interrupt/sweep write
\*                                settles running descendants before settling
\*                                their parent (`NoOrphanedDescendant`).
\*   PropagateFatalUp             fatal state is shared across the invocation
\*                                tree so a descendant fatal propagates upward
\*                                even if an outer future is dropped on timeout
\*                                (`FatalPropagatesToParent`).

EXTENDS Naturals

CONSTANTS
  MaxDepth,
  EnforceDepthCap,
  SettleChildrenBeforeParent,
  PropagateFatalUp

\* Call slots indexed 0..MaxDepth: slot 0 is the model-originated call (e.g.
\* `script`), slot d+1 is the nested child started by slot d.
Slots == 0..MaxDepth

VARIABLES
  state,          \* [Slots -> {"idle", "running", "terminal", "fatal"}]
  hasDispatcher,  \* [Slots -> BOOLEAN]
  stopping,       \* [Slots -> BOOLEAN]: stop/interrupt/deadline requested
  sharedFatal,    \* BOOLEAN: tree-wide fatal latch shared across dispatchers
  exceededDepth   \* BOOLEAN: TRUE if a call at depth >= MaxDepth delegated

vars == <<state, hasDispatcher, stopping, sharedFatal, exceededDepth>>

Init ==
  /\ state = [d \in Slots |-> IF d = 0 THEN "running" ELSE "idle"]
  /\ hasDispatcher = [d \in Slots |-> d = 0]
  /\ stopping = [d \in Slots |-> FALSE]
  /\ sharedFatal = FALSE
  /\ exceededDepth = FALSE

\* Slot `d` delegates to child slot `d + 1` (or attempts to delegate at `MaxDepth`).
SpawnChild(d) ==
  /\ state[d] = "running"
  /\ ~stopping[d]
  /\ hasDispatcher[d]
  /\ IF d < MaxDepth THEN
       /\ state[d + 1] = "idle"
       /\ state' = [state EXCEPT ![d + 1] = "running"]
       /\ hasDispatcher' =
            [hasDispatcher EXCEPT ![d + 1] =
              IF EnforceDepthCap THEN (d + 1 < MaxDepth) ELSE TRUE]
       /\ UNCHANGED <<stopping, sharedFatal, exceededDepth>>
     ELSE
       /\ exceededDepth' = TRUE
       /\ UNCHANGED <<state, hasDispatcher, stopping, sharedFatal>>

AnyDescendantFatal(d) ==
  \E m \in Slots : m > d /\ state[m] = "fatal"

ChildRunning(d) ==
  IF d < MaxDepth THEN state[d + 1] = "running" ELSE FALSE

\* Request interrupt, deadline, or outer future drop marks slot `d` and any
\* running descendants as stopping; durable terminal writes happen one slot at
\* a time via `SettleStoppedSlot`.
RequestStop(d) ==
  /\ state[d] = "running"
  /\ ~stopping[d]
  /\ stopping' =
       [k \in Slots |->
         IF k >= d /\ state[k] = "running" THEN TRUE ELSE stopping[k]]
  /\ UNCHANGED <<state, hasDispatcher, sharedFatal, exceededDepth>>

\* A hook termination records fatal on slot `d` (one durable write) and, when
\* `PropagateFatalUp` holds, latches `sharedFatal` immediately so even a
\* dropped intermediate future preserves fatal propagation to ancestors.
FatalAt(d) ==
  /\ state[d] = "running"
  /\ IF SettleChildrenBeforeParent THEN ~ChildRunning(d) ELSE TRUE
  /\ state' = [state EXCEPT ![d] = "fatal"]
  /\ sharedFatal' = IF PropagateFatalUp THEN TRUE ELSE sharedFatal
  /\ stopping' =
       [k \in Slots |->
         IF k < d /\ state[k] = "running" THEN TRUE ELSE stopping[k]]
  /\ UNCHANGED <<hasDispatcher, exceededDepth>>

\* One durable write settles a single running slot `d` (normal completion or
\* interruption/timeout sweep). With `SettleChildrenBeforeParent`, a parent
\* cannot commit its terminal state while its child is still running.
SettleSlot(d) ==
  /\ state[d] = "running"
  /\ IF SettleChildrenBeforeParent THEN ~ChildRunning(d) ELSE TRUE
  /\ state' =
       [state EXCEPT ![d] =
         IF PropagateFatalUp /\ (sharedFatal \/ AnyDescendantFatal(d)) THEN "fatal"
         ELSE "terminal"]
  /\ UNCHANGED <<hasDispatcher, stopping, sharedFatal, exceededDepth>>

Next ==
  \/ \E d \in Slots : SpawnChild(d)
  \/ \E d \in Slots : RequestStop(d)
  \/ \E d \in Slots : FatalAt(d)
  \/ \E d \in Slots : SettleSlot(d)

Spec == Init /\ [][Next]_vars

DepthBounded == ~exceededDepth

NoOrphanedDescendant ==
  \A d \in Slots :
    state[d] \in {"terminal", "fatal"} =>
      \A k \in Slots : k > d => state[k] # "running"

FatalPropagatesToParent ==
  \A d \in 1..MaxDepth :
    (state[d] = "fatal" /\ state[d - 1] \in {"terminal", "fatal"}) =>
      state[d - 1] = "fatal"
====
