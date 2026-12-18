---- MODULE StoreReopen ----
\* lean: none
\* crates: gents-store, gents-documents, gents-tools, gents-cli, gents-host, gents
\* models: StoreHandoff.mayRelease
(***************************************************************************)
(* One holder of a home's store lock building node after node over the     *)
(* same data directory: a fresh store's initialization, its preflight and  *)
(* the served node (`ServedHome::open_with_identity`, a `TestStore` or     *)
(* `SignedHome` template, `gents init`), and a node a test or              *)
(* `ServedHome::reopen` shuts down and starts again. No other opener       *)
(* reaches the engine while the store lock is held, so whatever holds the  *)
(* engine's own lock on the data directory (regolith's `<data dir>/LOCK`)  *)
(* is an engine of a node this holder built (`dir` here) or a thread of    *)
(* this holder waiting on that lock (`waiter`).                            *)
(*                                                                         *)
(* An engine takes the directory when its node opens and keeps it after    *)
(* `Node::shutdown` returned, until the engine drops with its last handle  *)
(* (the external premise of `StoreHandoff.mayRelease`). The caller's       *)
(* `Arc<Node>` is one handle; defra-node holds the database in handles of  *)
(* its own (`Tasks`), and its shutdown does not await every one of them    *)
(* (it waits at most a second for each background task), so one may let go *)
(* after the shutdown returned and after the caller dropped its last       *)
(* `Arc<Node>` (`TasksOutliveShutdown`). An opener that finds the          *)
(* directory held fails: "database directory is already locked for         *)
(* read-write access", read-only or read-write.                            *)
(*                                                                         *)
(* A held directory is awaited by a waiter thread blocked on the engine's  *)
(* lock itself: the kernel hands it the lock the moment the engine lets    *)
(* go, whether or not anyone still awaits it, and it lets go at once       *)
(* (`Take`, `Drop`); the build proceeds on its answer (`Waited`). Premise  *)
(* (deadline): a release whose engine's tasks are letting go finishes      *)
(* within `STORE_RELEASE_WAIT`, so `Deadline` ends a wait only on an       *)
(* engine a wedged task keeps, and the build fails with its waiter         *)
(* abandoned. A task kept past the deadline may still let go later         *)
(* (`LateLetGo`), and the abandoned waiter then takes and drops the lock,  *)
(* refusing an open that comes meanwhile. The holder may start the failed  *)
(* build again (`Retry`), and it releases the store lock once it built     *)
(* every node or stopped (`BeginRelease`, `FinishRelease`: the `StoreLock` *)
(* drop, whose release thread waits for the engine's lock); the next       *)
(* holder, another process or this one, then builds its first node the     *)
(* same way (`SuccessorObserve`, `SuccessorWaited`, `SuccessorOpen`).      *)
(*                                                                         *)
(* Rule: an abandoned waiter is awaited, never forgotten. It cannot be     *)
(* withdrawn once blocked in the OS lock: a flag it read before blocking   *)
(* is stale when the lock is handed to it, so the later observers wait for *)
(* it instead. With `RetryJoins` the holder's next build first awaits an   *)
(* outstanding waiter (`Joined`, bounded by the same deadline) and starts  *)
(* no second one; with `ReleaseJoins` the store lock's release awaits it   *)
(* too. On a host that is not unix `engine_directory` reports the          *)
(* directory free (regolith excludes by share mode there, which no waiter  *)
(* can block on), so neither a build nor the store lock's release waits,   *)
(* and a build there is `NoWait`'s.                                        *)
(*                                                                         *)
(* Code (gents-store `local/backend_protection.rs`, `local/home/lock.rs`): *)
(* `Observe` is `engine_directory`, a try of the engine's lock taken       *)
(* before every node build over the locked store (`build_configured`), and *)
(* with `WaitForEngine` a held directory is awaited by                     *)
(* `wait_for_engine_release`, for at most `STORE_RELEASE_WAIT` when        *)
(* `BoundedWait`. `Open` is the node builder opening the engine.           *)
(* `BeginShutdown` and `ShutdownReturns` are `Node::shutdown`;             *)
(* `DropHandle` is the caller's `drop(node)` before its next build;        *)
(* `LetGo` is defra-node dropping one of its own handles; `Wedge` is one   *)
(* it keeps past the deadline. Before the first fix the next build opened  *)
(* at once (`WaitForEngine = FALSE`); before the second an abandoned       *)
(* waiter was forgotten (`RetryJoins = FALSE`, `ReleaseJoins = FALSE`);    *)
(* before the third (`KeepWaiterRegistered = FALSE`),                      *)
(* `join_abandoned_release_waiter` removed the waiter from                 *)
(* `release_waiters()` before awaiting, so cancelling that future lost it  *)
(* and let a subsequent retry or `StoreLock::drop` race the live waiter    *)
(* (`MCStoreReopenCancelLosesWaiter`).                                     *)
(***************************************************************************)
EXTENDS Naturals

CONSTANTS
  N,                    \* nodes the holder builds one after another
  Tasks,                \* defra-node's own handles of a node's database
  WaitForEngine,        \* a build first awaits a held engine directory
  BoundedWait,          \* that wait ends at the opening operation's deadline
  TasksOutliveShutdown, \* `Node::shutdown` may return while one is still held
  CanWedge,             \* one may be kept past the deadline
  LateRelease,          \* a task kept past the deadline may let go after it
  Retries,              \* builds the holder starts again after a wait expired
  RetryJoins,           \* the next build first awaits an abandoned waiter
  ReleaseJoins,         \* the store lock's release first awaits it too
  CanCancel,            \* an async wait or abandoned-waiter join may be cancelled
  KeepWaiterRegistered  \* `join_abandoned_release_waiter` keeps the waiter registered until done

Gens == 1..N

\* Each build and each retry observes the directory once: one waiter at most.
Waits == 1..(N + Retries)

\* The engine of the next holder's first node.
Successor == N + 1

VARIABLES
  gen,      \* the node the holder is building or holds
  hp,       \* holder: observing | joining | waiting | opening | open | stopping
            \*         | closed | refused | timedOut | done
  dir,      \* 0, or the node whose engine holds the data directory
  holders,  \* the live handles of each node's engine
  signaled, \* each node's shutdown began: its tasks may let go
  wedged,   \* the task of a node kept past the deadline
  expired,  \* the nodes whose engine a wait gave up on
  waiter,     \* each wait's thread: idle | blocked | holding | done
  registered, \* waiters currently present in `release_waiters()`
  spawned,    \* the waiter threads started
  mine,       \* the wait the holder awaits, or 0
  retried,    \* the builds started again
  store,      \* the store lock: held | releasing | released
  sp          \* the next holder: idle | waiting | opening | open | refused

vars == <<gen, hp, dir, holders, signaled, wedged, expired, waiter, registered, spawned, mine,
          retried, store, sp>>

engineVars == <<dir, holders, signaled, wedged, expired>>

Handles == {"caller"} \cup Tasks

TypeOK ==
  /\ gen \in 1..(N + 1)
  /\ hp \in {"observing", "joining", "waiting", "opening", "open", "stopping", "closed",
             "refused", "timedOut", "done"}
  /\ dir \in 0..Successor
  /\ holders \in [Gens -> SUBSET Handles]
  /\ signaled \in [Gens -> BOOLEAN]
  /\ wedged \subseteq Gens \X Tasks
  /\ expired \subseteq Gens
  /\ waiter \in [Waits -> {"idle", "blocked", "holding", "done"}]
  /\ registered \subseteq Waits
  /\ spawned \in 0..(N + Retries)
  /\ mine \in 0..(N + Retries)
  /\ retried \in 0..Retries
  /\ store \in {"held", "releasing", "released"}
  /\ sp \in {"idle", "waiting", "opening", "open", "refused"}

Init ==
  /\ gen = 1
  /\ hp = "observing"
  /\ dir = 0
  /\ holders = [g \in Gens |-> {}]
  /\ signaled = [g \in Gens |-> FALSE]
  /\ wedged = {}
  /\ expired = {}
  /\ waiter = [w \in Waits |-> "idle"]
  /\ registered = {}
  /\ spawned = 0
  /\ mine = 0
  /\ retried = 0
  /\ store = "held"
  /\ sp = "idle"

\* Engine `g` drops with its last handle, and its directory lock with it.
Released(g, left) == IF dir = g /\ left = {} THEN 0 ELSE dir

\* Nobody holds the engine's lock: no engine and no waiter thread.
Free == dir = 0 /\ \A w \in Waits : waiter[w] # "holding"

\* Registered waiter threads nobody awaits that have not let go of the lock yet.
Abandoned == {w \in registered : w # mine /\ waiter[w] \in {"blocked", "holding"}}

(* The holder. *)

\* Lean `StoreHandoff.mayRelease`, for the holder's own next node: the build
\* proceeds only once the engine's directory is free. With `RetryJoins` it
\* first awaits a waiter an earlier build abandoned, and starts no other.
Observe ==
  /\ hp = "observing"
  /\ IF RetryJoins /\ Abandoned # {}
       THEN /\ LET w == CHOOSE x \in Abandoned : TRUE
               IN /\ hp' = "joining"
                  /\ mine' = w
                  /\ registered' = IF KeepWaiterRegistered THEN registered ELSE registered \ {w}
            /\ UNCHANGED <<waiter, spawned>>
       ELSE IF WaitForEngine /\ ~Free
       THEN /\ spawned < N + Retries
            /\ LET w == spawned + 1
               IN /\ hp' = "waiting"
                  /\ spawned' = w
                  /\ mine' = w
                  /\ waiter' = [waiter EXCEPT ![w] = "blocked"]
                  /\ registered' = registered \cup {w}
       ELSE /\ hp' = "opening"
            /\ UNCHANGED <<waiter, registered, spawned, mine>>
  /\ UNCHANGED <<gen, retried, store, sp>>
  /\ UNCHANGED engineVars

\* The abandoned waiter let go of the lock: the build observes again.
Joined ==
  /\ hp = "joining" /\ waiter[mine] = "done"
  /\ hp' = "observing"
  /\ registered' = registered \ {mine}
  /\ mine' = 0
  /\ UNCHANGED <<gen, waiter, spawned, retried, store, sp>>
  /\ UNCHANGED engineVars

\* The build's own waiter took the lock and let go of it.
Waited ==
  /\ hp = "waiting" /\ waiter[mine] = "done"
  /\ hp' = "opening"
  /\ registered' = registered \ {mine}
  /\ mine' = 0
  /\ UNCHANGED <<gen, waiter, spawned, retried, store, sp>>
  /\ UNCHANGED engineVars

Open ==
  /\ hp = "opening"
  /\ IF Free
       THEN /\ dir' = gen
            /\ holders' = [holders EXCEPT ![gen] = Handles]
            /\ hp' = "open"
       ELSE /\ hp' = "refused"
            /\ UNCHANGED <<dir, holders>>
  /\ UNCHANGED <<gen, signaled, wedged, expired, waiter, registered, spawned, mine, retried,
                 store, sp>>

BeginShutdown ==
  /\ hp = "open"
  /\ hp' = "stopping"
  /\ signaled' = [signaled EXCEPT ![gen] = TRUE]
  /\ UNCHANGED <<gen, dir, holders, wedged, expired, waiter, registered, spawned, mine, retried,
                 store, sp>>

\* The store is closed; the engine still holds the directory.
ShutdownReturns ==
  /\ hp = "stopping"
  /\ TasksOutliveShutdown \/ holders[gen] \subseteq {"caller"}
  /\ hp' = "closed"
  /\ UNCHANGED <<gen, waiter, registered, spawned, mine, retried, store, sp>>
  /\ UNCHANGED engineVars

DropHandle ==
  /\ hp = "closed"
  /\ LET left == holders[gen] \ {"caller"}
     IN /\ holders' = [holders EXCEPT ![gen] = left]
        /\ dir' = Released(gen, left)
  /\ gen' = gen + 1
  /\ hp' = IF gen = N THEN "done" ELSE "observing"
  /\ UNCHANGED <<signaled, wedged, expired, waiter, registered, spawned, mine, retried, store, sp>>

\* Premise (deadline): the deadline outlasts any engine that is letting go,
\* so it ends a wait only on one a wedged task keeps. The build fails and its
\* waiter stays blocked on the lock, abandoned (and re-registered if taken).
Deadline ==
  /\ BoundedWait /\ hp \in {"waiting", "joining"} /\ dir # 0
  /\ \E t \in Tasks : <<dir, t>> \in wedged
  /\ hp' = "timedOut"
  /\ registered' = IF KeepWaiterRegistered THEN registered ELSE registered \cup {mine}
  /\ mine' = 0
  /\ expired' = expired \cup {dir}
  /\ UNCHANGED <<gen, dir, holders, signaled, wedged, waiter, spawned, retried, store, sp>>

\* The async caller cancels the wait or abandoned-waiter join mid-await:
\* post-await re-registration never runs, so only a waiter kept in
\* `registered` remains visible to retries and `StoreLock::drop`.
CancelWait ==
  /\ CanCancel /\ hp \in {"waiting", "joining"} /\ mine # 0
  /\ hp' = "timedOut"
  /\ mine' = 0
  /\ UNCHANGED <<gen, waiter, registered, spawned, retried, store, sp>>
  /\ UNCHANGED engineVars

\* The failed build is started again over the same store lock.
Retry ==
  /\ hp = "timedOut" /\ retried < Retries /\ store = "held"
  /\ hp' = "observing"
  /\ retried' = retried + 1
  /\ UNCHANGED <<gen, waiter, registered, spawned, mine, store, sp>>
  /\ UNCHANGED engineVars

\* The holder lets go of the store lock once it built every node or stopped
\* on a failure.
BeginRelease ==
  /\ store = "held" /\ hp \in {"done", "refused", "timedOut"}
  /\ store' = "releasing"
  /\ UNCHANGED <<gen, hp, waiter, registered, spawned, mine, retried, sp>>
  /\ UNCHANGED engineVars

\* The release thread takes the engine's lock once nobody holds it and lets
\* go of it before the store is released (`StoreHandoff.mayRelease`); with
\* `ReleaseJoins` it first awaits every registered waiter of the holder.
FinishRelease ==
  /\ store = "releasing" /\ Free
  /\ ReleaseJoins => \A w \in registered : waiter[w] \in {"idle", "done"}
  /\ store' = "released"
  /\ UNCHANGED <<gen, hp, waiter, registered, spawned, mine, retried, sp>>
  /\ UNCHANGED engineVars

(* The next holder of the store lock, through a waiter it never abandons. *)

SuccessorObserve ==
  /\ store = "released" /\ sp = "idle"
  /\ sp' = IF WaitForEngine /\ ~Free THEN "waiting" ELSE "opening"
  /\ UNCHANGED <<gen, hp, waiter, registered, spawned, mine, retried, store>>
  /\ UNCHANGED engineVars

SuccessorWaited ==
  /\ sp = "waiting" /\ Free
  /\ sp' = "opening"
  /\ UNCHANGED <<gen, hp, waiter, registered, spawned, mine, retried, store>>
  /\ UNCHANGED engineVars

SuccessorOpen ==
  /\ sp = "opening"
  /\ IF Free
       THEN /\ dir' = Successor
            /\ sp' = "open"
       ELSE /\ sp' = "refused"
            /\ UNCHANGED dir
  /\ UNCHANGED <<gen, hp, holders, signaled, wedged, expired, waiter, registered, spawned, mine,
                 retried, store>>

(* The waiter threads. *)

\* The kernel hands a blocked waiter the lock the moment nobody holds it,
\* whether or not anyone still awaits the waiter.
Take(w) ==
  /\ waiter[w] = "blocked" /\ Free
  /\ waiter' = [waiter EXCEPT ![w] = "holding"]
  /\ UNCHANGED <<gen, hp, registered, spawned, mine, retried, store, sp>>
  /\ UNCHANGED engineVars

Drop(w) ==
  /\ waiter[w] = "holding"
  /\ waiter' = [waiter EXCEPT ![w] = "done"]
  /\ UNCHANGED <<gen, hp, registered, spawned, mine, retried, store, sp>>
  /\ UNCHANGED engineVars

(* defra-node's tasks. *)

LetGo(g, t) ==
  /\ signaled[g] /\ t \in holders[g] /\ <<g, t>> \notin wedged
  /\ LET left == holders[g] \ {t}
     IN /\ holders' = [holders EXCEPT ![g] = left]
        /\ dir' = Released(g, left)
  /\ UNCHANGED <<gen, hp, signaled, wedged, expired, waiter, registered, spawned, mine, retried,
                 store, sp>>

Wedge(g, t) ==
  /\ CanWedge /\ wedged = {} /\ expired = {} /\ t \in holders[g]
  /\ wedged' = {<<g, t>>}
  /\ UNCHANGED <<gen, hp, dir, holders, signaled, expired, waiter, registered, spawned, mine,
                 retried, store, sp>>

\* The task a wait gave up on lets go after all.
LateLetGo(g, t) ==
  /\ LateRelease /\ <<g, t>> \in wedged /\ g \in expired
  /\ LET left == holders[g] \ {t}
     IN /\ holders' = [holders EXCEPT ![g] = left]
        /\ dir' = Released(g, left)
  /\ wedged' = wedged \ {<<g, t>>}
  /\ UNCHANGED <<gen, hp, signaled, expired, waiter, registered, spawned, mine, retried, store, sp>>

Next ==
  \/ Observe \/ Joined \/ Waited \/ Open \/ BeginShutdown \/ ShutdownReturns
  \/ DropHandle \/ Deadline \/ CancelWait \/ Retry \/ BeginRelease \/ FinishRelease
  \/ SuccessorObserve \/ SuccessorWaited \/ SuccessorOpen
  \/ \E w \in Waits : Take(w) \/ Drop(w)
  \/ \E g \in Gens, t \in Tasks : LetGo(g, t) \/ Wedge(g, t) \/ LateLetGo(g, t)

Fairness ==
  /\ WF_vars(Observe) /\ WF_vars(Joined) /\ WF_vars(Waited) /\ WF_vars(Open)
  /\ WF_vars(BeginShutdown) /\ WF_vars(ShutdownReturns)
  /\ WF_vars(DropHandle) /\ WF_vars(Deadline) /\ WF_vars(Retry)
  /\ WF_vars(BeginRelease) /\ WF_vars(FinishRelease)
  /\ WF_vars(SuccessorObserve) /\ WF_vars(SuccessorWaited) /\ WF_vars(SuccessorOpen)
  /\ \A w \in Waits : WF_vars(Take(w)) /\ WF_vars(Drop(w))
  /\ \A g \in Gens, t \in Tasks : WF_vars(LetGo(g, t))

Spec == Init /\ [][Next]_vars /\ Fairness

(* Properties. *)

\* No node build, the holder's or the next holder's, finds the directory still
\* held by an engine of a node this holder stopped or by one of its waiters.
ReopenFindsDirectoryFree == hp # "refused" /\ sp # "refused"

\* Every wait ends: the awaited waiter lets go of the lock, or the deadline
\* reports an engine a wedged task keeps.
ReopenSettles == hp \in {"waiting", "joining"} ~> hp \in {"observing", "opening", "timedOut"}

\* The holder never hangs: it builds every node, or one of its builds ends.
HolderSettles == <>(hp \in {"done", "timedOut", "refused"})

====
