---- MODULE StoreDirectoryLocks ----
\* lean: none
\* crates: gents-store, gents-documents, gents-tools, gents-cli, gents-host, gents
\* models: StoreHandoff.mayRelease
(***************************************************************************)
(* One holder of a home's store lock building node after node over the     *)
(* same data directory, where each node holds two independent directory    *)
(* locks: the storage engine's (`engine` = regolith's `<data>/LOCK`) and   *)
(* the compiled-query cache's (`cache` = sagax's                           *)
(* `<data>/compiled-queries/.sgax.lock`).                                  *)
(*                                                                         *)
(* Each subsystem keeps its directory lock until its last handle drops.    *)
(* The caller's `Arc<Node>` holds both; background tasks hold them         *)
(* independently (defra-node's database tasks hold `engine`, and           *)
(* `compiled-queries`'s blocking `run_round` holds `Arc<SagaxRuntime>` /   *)
(* `cache` without holding the database). After `Node::shutdown` returns   *)
(* and `drop(node)` runs, `engine` can release `<data>/LOCK` while `cache` *)
(* still holds `<data>/compiled-queries/.sgax.lock` (and vice versa).      *)
(*                                                                         *)
(* Opening a node (the holder's next build, e.g. `preflight` followed by   *)
(* `start_node_with_projection`, `FreshBackendStore::initialize` followed  *)
(* by `preflight`, or `ServedHome::reopen`; or a successor holder after    *)
(* `StoreLock::drop` / `wait_for_store_release`) acquires BOTH locks with  *)
(* non-blocking `flock` and fails if either is still held:                 *)
(*   - `engine`: "database directory is already locked"                    *)
(*   - `cache`: "compiled queries could not start: cache directory is      *)
(*     locked by another process"                                          *)
(*                                                                         *)
(* Rule: `wait_for_engine_release` and `StoreLock::drop` must observe and  *)
(* await every directory lock a node holds (`WatchedLocks = Locks`,        *)
(* `ReleaseWatchedLocks = Locks`), taking and dropping each held lock one  *)
(* at a time so no waiter ever holds two locks simultaneously, and joining *)
(* any waiter an expired build abandoned (`RetryJoins`, `ReleaseJoins`).   *)
(*                                                                         *)
(* Code (gents-store `local/home/lock.rs`, `local/backend_protection.rs`): *)
(* `Observe` is `held_directory_locks` before every node build; `Take`/    *)
(* `Drop` is the `gents-store-engine-wait` thread acquiring and dropping   *)
(* each held lock in turn; `FinishRelease` is `release_when_engine_free`   *)
(* on `StoreLock::drop`. Before the fix (`WatchedLocks = {"engine"}`,      *)
(* `ReleaseWatchedLocks = {"engine"}`), only `<data>/LOCK` was watched,    *)
(* allowing the next build or successor to open while `compiled-queries`   *)
(* still held `.sgax.lock`.                                                *)
(***************************************************************************)
EXTENDS Naturals

CONSTANTS
  N,                   \* sequential nodes the holder builds over the same directory
  Locks,               \* independent directory locks held by a node: {"engine", "cache"}
  WatchedLocks,        \* directory locks awaited by `wait_for_engine_release`
  ReleaseWatchedLocks, \* directory locks awaited by `StoreLock::drop`
  BoundedWait,         \* a build's wait ends at the opening operation's deadline
  CanWedge,            \* a background task may stay held past the deadline
  LateRelease,         \* a task kept past the deadline may let go later
  Retries,             \* builds the holder starts again after a wait expired
  RetryJoins,          \* the next build first awaits an abandoned waiter
  ReleaseJoins         \* the store lock's release first awaits an abandoned waiter

Gens == 1..N
Waits == 1..(N + Retries)
Successor == N + 1
Handles == {"caller", "bg"}

VARIABLES
  gen,           \* the node generation the holder is building or holds
  hp,            \* holder phase
  dir,           \* [Locks -> 0..Successor]: 0 if free, else owner generation
  holders,       \* [Gens -> [Locks -> SUBSET Handles]]: live handles per lock
  signaled,      \* [Gens -> BOOLEAN]: Node::shutdown began for gen
  wedged,        \* SUBSET (Gens \X Locks): at most one subsystem kept past deadline
  expired,       \* SUBSET (Gens \X Locks): wedged subsystems a wait gave up on
  waiterState,   \* [Waits -> {"idle", "blocked", "holding", "done"}]
  waiterPending, \* [Waits -> SUBSET Locks]: locks this waiter still has to await
  waiterLock,    \* [Waits -> Locks \cup {"none"}]: the one lock held by this waiter
  spawned,       \* number of waiter threads started
  mine,          \* waiter currently awaited by the holder, or 0
  retried,       \* retries started by the holder
  store,         \* store lock: "held" | "releasing" | "released"
  sp             \* next holder: "idle" | "waiting" | "opening" | "open" | "refused"

vars == <<gen, hp, dir, holders, signaled, wedged, expired,
          waiterState, waiterPending, waiterLock, spawned, mine,
          retried, store, sp>>

engineVars == <<dir, holders, signaled, wedged, expired>>
waiterVars == <<waiterState, waiterPending, waiterLock, spawned, mine>>

TypeOK ==
  /\ gen \in 1..(N + 1)
  /\ hp \in {"observing", "joining", "waiting", "opening", "open", "stopping",
             "closed", "refused", "timedOut", "done"}
  /\ dir \in [Locks -> 0..Successor]
  /\ holders \in [Gens -> [Locks -> SUBSET Handles]]
  /\ signaled \in [Gens -> BOOLEAN]
  /\ wedged \subseteq Gens \X Locks
  /\ expired \subseteq Gens \X Locks
  /\ waiterState \in [Waits -> {"idle", "blocked", "holding", "done"}]
  /\ waiterPending \in [Waits -> SUBSET Locks]
  /\ waiterLock \in [Waits -> Locks \cup {"none"}]
  /\ spawned \in 0..(N + Retries)
  /\ mine \in 0..(N + Retries)
  /\ retried \in 0..Retries
  /\ store \in {"held", "releasing", "released"}
  /\ sp \in {"idle", "waiting", "opening", "open", "refused"}

Init ==
  /\ gen = 1
  /\ hp = "observing"
  /\ dir = [l \in Locks |-> 0]
  /\ holders = [g \in Gens |-> [l \in Locks |-> {}]]
  /\ signaled = [g \in Gens |-> FALSE]
  /\ wedged = {}
  /\ expired = {}
  /\ waiterState = [w \in Waits |-> "idle"]
  /\ waiterPending = [w \in Waits |-> {}]
  /\ waiterLock = [w \in Waits |-> "none"]
  /\ spawned = 0
  /\ mine = 0
  /\ retried = 0
  /\ store = "held"
  /\ sp = "idle"

LockFree(l) ==
  /\ dir[l] = 0
  /\ \A w \in Waits : ~(waiterState[w] = "holding" /\ waiterLock[w] = l)

AllFree == \A l \in Locks : LockFree(l)

HeldWatched == {l \in WatchedLocks : ~LockFree(l)}

Abandoned ==
  {w \in Waits : w # mine /\ waiterState[w] \in {"blocked", "holding"}}

ReleasedLock(g, l, left) ==
  IF dir[l] = g /\ left = {} THEN 0 ELSE dir[l]

(* The holder. *)

Observe ==
  /\ hp = "observing"
  /\ IF RetryJoins /\ Abandoned # {}
       THEN /\ hp' = "joining"
            /\ mine' = CHOOSE w \in Abandoned : TRUE
            /\ UNCHANGED <<waiterState, waiterPending, waiterLock, spawned>>
       ELSE IF HeldWatched # {}
       THEN /\ hp' = "waiting"
            /\ spawned' = spawned + 1
            /\ mine' = spawned + 1
            /\ waiterState' = [waiterState EXCEPT ![spawned + 1] = "blocked"]
            /\ waiterPending' = [waiterPending EXCEPT ![spawned + 1] = HeldWatched]
            /\ UNCHANGED waiterLock
       ELSE /\ hp' = "opening"
            /\ UNCHANGED waiterVars
  /\ UNCHANGED <<gen, retried, store, sp>>
  /\ UNCHANGED engineVars

Joined ==
  /\ hp = "joining" /\ waiterState[mine] = "done"
  /\ hp' = "observing"
  /\ mine' = 0
  /\ UNCHANGED <<gen, waiterState, waiterPending, waiterLock, spawned, retried, store, sp>>
  /\ UNCHANGED engineVars

Waited ==
  /\ hp = "waiting" /\ waiterState[mine] = "done"
  /\ hp' = "opening"
  /\ mine' = 0
  /\ UNCHANGED <<gen, waiterState, waiterPending, waiterLock, spawned, retried, store, sp>>
  /\ UNCHANGED engineVars

Open ==
  /\ hp = "opening"
  /\ IF AllFree
       THEN /\ dir' = [l \in Locks |-> gen]
            /\ holders' = [holders EXCEPT ![gen] = [l \in Locks |-> Handles]]
            /\ hp' = "open"
       ELSE /\ hp' = "refused"
            /\ UNCHANGED <<dir, holders>>
  /\ UNCHANGED <<gen, signaled, wedged, expired, retried, store, sp>>
  /\ UNCHANGED waiterVars

BeginShutdown ==
  /\ hp = "open"
  /\ hp' = "stopping"
  /\ signaled' = [signaled EXCEPT ![gen] = TRUE]
  /\ UNCHANGED <<gen, dir, holders, wedged, expired, retried, store, sp>>
  /\ UNCHANGED waiterVars

ShutdownReturns ==
  /\ hp = "stopping"
  /\ hp' = "closed"
  /\ UNCHANGED <<gen, retried, store, sp>>
  /\ UNCHANGED engineVars
  /\ UNCHANGED waiterVars

DropHandle ==
  /\ hp = "closed"
  /\ LET nextHolders == [l \in Locks |-> holders[gen][l] \ {"caller"}]
     IN /\ holders' = [holders EXCEPT ![gen] = nextHolders]
        /\ dir' = [l \in Locks |-> ReleasedLock(gen, l, nextHolders[l])]
  /\ gen' = gen + 1
  /\ hp' = IF gen = N THEN "done" ELSE "observing"
  /\ UNCHANGED <<signaled, wedged, expired, retried, store, sp>>
  /\ UNCHANGED waiterVars

Deadline ==
  /\ BoundedWait
  /\ hp \in {"waiting", "joining"}
  /\ mine # 0
  /\ \E l \in waiterPending[mine] :
       dir[l] \in Gens /\ <<dir[l], l>> \in wedged
  /\ hp' = "timedOut"
  /\ mine' = 0
  /\ expired' = expired \cup {<<dir[l], l>> : l \in {k \in waiterPending[mine] :
       dir[k] \in Gens /\ <<dir[k], k>> \in wedged}}
  /\ UNCHANGED <<gen, dir, holders, signaled, wedged, waiterState, waiterPending,
                 waiterLock, spawned, retried, store, sp>>

Retry ==
  /\ hp = "timedOut" /\ retried < Retries /\ store = "held"
  /\ hp' = "observing"
  /\ retried' = retried + 1
  /\ UNCHANGED <<gen, store, sp>>
  /\ UNCHANGED engineVars
  /\ UNCHANGED waiterVars

BeginRelease ==
  /\ store = "held" /\ hp \in {"done", "refused", "timedOut"}
  /\ store' = "releasing"
  /\ UNCHANGED <<gen, hp, retried, sp>>
  /\ UNCHANGED engineVars
  /\ UNCHANGED waiterVars

FinishRelease ==
  /\ store = "releasing"
  /\ \A l \in ReleaseWatchedLocks : LockFree(l)
  /\ ReleaseJoins => \A w \in Waits : waiterState[w] \in {"idle", "done"}
  /\ store' = "released"
  /\ UNCHANGED <<gen, hp, retried, sp>>
  /\ UNCHANGED engineVars
  /\ UNCHANGED waiterVars

(* The next holder of the store lock. *)

SuccessorObserve ==
  /\ store = "released" /\ sp = "idle"
  /\ sp' = IF HeldWatched # {} THEN "waiting" ELSE "opening"
  /\ UNCHANGED <<gen, hp, retried, store>>
  /\ UNCHANGED engineVars
  /\ UNCHANGED waiterVars

SuccessorWaited ==
  /\ sp = "waiting"
  /\ \A l \in WatchedLocks : LockFree(l)
  /\ sp' = "opening"
  /\ UNCHANGED <<gen, hp, retried, store>>
  /\ UNCHANGED engineVars
  /\ UNCHANGED waiterVars

SuccessorOpen ==
  /\ sp = "opening"
  /\ IF AllFree
       THEN /\ dir' = [l \in Locks |-> Successor]
            /\ sp' = "open"
       ELSE /\ sp' = "refused"
            /\ UNCHANGED dir
  /\ UNCHANGED <<gen, hp, holders, signaled, wedged, expired, retried, store>>
  /\ UNCHANGED waiterVars

(* The waiter threads: acquire and immediately drop each pending lock one at a time. *)

Take(w, l) ==
  /\ waiterState[w] = "blocked"
  /\ l \in waiterPending[w]
  /\ LockFree(l)
  /\ waiterState' = [waiterState EXCEPT ![w] = "holding"]
  /\ waiterLock' = [waiterLock EXCEPT ![w] = l]
  /\ UNCHANGED <<gen, hp, waiterPending, spawned, mine, retried, store, sp>>
  /\ UNCHANGED engineVars

Drop(w) ==
  /\ waiterState[w] = "holding"
  /\ LET rem == waiterPending[w] \ {waiterLock[w]}
     IN /\ waiterPending' = [waiterPending EXCEPT ![w] = rem]
        /\ waiterLock' = [waiterLock EXCEPT ![w] = "none"]
        /\ waiterState' = [waiterState EXCEPT ![w] = IF rem = {} THEN "done" ELSE "blocked"]
  /\ UNCHANGED <<gen, hp, spawned, mine, retried, store, sp>>
  /\ UNCHANGED engineVars

(* Independent background tasks holding `engine` (`LOCK`) and `cache` (`.sgax.lock`). *)

LetGo(g, l) ==
  /\ signaled[g]
  /\ "bg" \in holders[g][l]
  /\ <<g, l>> \notin wedged
  /\ LET left == holders[g][l] \ {"bg"}
     IN /\ holders' = [holders EXCEPT ![g][l] = left]
        /\ dir' = [dir EXCEPT ![l] = ReleasedLock(g, l, left)]
  /\ UNCHANGED <<gen, hp, signaled, wedged, expired, retried, store, sp>>
  /\ UNCHANGED waiterVars

Wedge(g, l) ==
  /\ CanWedge /\ wedged = {} /\ expired = {}
  /\ "bg" \in holders[g][l]
  /\ wedged' = {<<g, l>>}
  /\ UNCHANGED <<gen, hp, dir, holders, signaled, expired, retried, store, sp>>
  /\ UNCHANGED waiterVars

LateLetGo(g, l) ==
  /\ LateRelease /\ <<g, l>> \in wedged /\ <<g, l>> \in expired
  /\ LET left == holders[g][l] \ {"bg"}
     IN /\ holders' = [holders EXCEPT ![g][l] = left]
        /\ dir' = [dir EXCEPT ![l] = ReleasedLock(g, l, left)]
  /\ wedged' = wedged \ {<<g, l>>}
  /\ UNCHANGED <<gen, hp, signaled, expired, retried, store, sp>>
  /\ UNCHANGED waiterVars

Next ==
  \/ Observe \/ Joined \/ Waited \/ Open \/ BeginShutdown \/ ShutdownReturns
  \/ DropHandle \/ Deadline \/ Retry \/ BeginRelease \/ FinishRelease
  \/ SuccessorObserve \/ SuccessorWaited \/ SuccessorOpen
  \/ \E w \in Waits, l \in Locks : Take(w, l)
  \/ \E w \in Waits : Drop(w)
  \/ \E g \in Gens, l \in Locks : LetGo(g, l) \/ Wedge(g, l) \/ LateLetGo(g, l)

Fairness ==
  /\ WF_vars(Observe) /\ WF_vars(Joined) /\ WF_vars(Waited) /\ WF_vars(Open)
  /\ WF_vars(BeginShutdown) /\ WF_vars(ShutdownReturns)
  /\ WF_vars(DropHandle) /\ WF_vars(Deadline) /\ WF_vars(Retry)
  /\ WF_vars(BeginRelease) /\ WF_vars(FinishRelease)
  /\ WF_vars(SuccessorObserve) /\ WF_vars(SuccessorWaited) /\ WF_vars(SuccessorOpen)
  /\ \A w \in Waits, l \in Locks : WF_vars(Take(w, l))
  /\ \A w \in Waits : WF_vars(Drop(w))
  /\ \A g \in Gens, l \in Locks : WF_vars(LetGo(g, l))

Spec == Init /\ [][Next]_vars /\ Fairness

(* Properties. *)

\* Neither the holder's next build nor the next holder's first build ever finds
\* either `engine` (`LOCK`) or `cache` (`compiled-queries/.sgax.lock`) held.
ReopenFindsDirectoriesFree == hp # "refused" /\ sp # "refused"

\* Once the store lock is released, none of the holder's nodes still holds any
\* directory lock (`StoreHandoff.mayRelease`), so both `wait_for_store_release`
\* (e.g. template creation before cloning) and any successor opener observe a
\* quiescent store directory.
StoreReleaseImpliesDirectoriesFree ==
  store = "released" => \A l \in Locks : dir[l] \notin Gens

\* A waiter never holds a lock unless it is in the holding state for one pending lock.
WaiterHoldsAtMostOneLock ==
  \A w \in Waits :
    /\ (waiterState[w] = "holding") <=> (waiterLock[w] \in Locks)
    /\ waiterLock[w] \in Locks => waiterLock[w] \in waiterPending[w]

\* Every wait ends: all watched locks release, or the deadline reports a wedged task.
ReopenSettles ==
  hp \in {"waiting", "joining"} ~> hp \in {"observing", "opening", "timedOut"}

\* The holder never hangs.
HolderSettles == <>(hp \in {"done", "timedOut", "refused"})

====
