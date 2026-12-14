import Proofs.Runtime.CanonicalOutput.Execution.WorkerCapacity
import Proofs.Automation.Triggers.Queue

/-!
An Agent's request workers: one `WorkerCapacity` pool per causal level. A
worker is held while a request works and given back while it sits through a
tool call on an external process (`WorkerCapacity.wait`), while a model call
also takes its backend's admission permit for as long as its stream runs. The
workers are sized per Agent here and never from a backend's `max_concurrent`,
so the backend's limit bounds what its server runs at once however many
requests are live.
-/
namespace CanonicalOutput.Execution.WorkerLevels

open WorkerCapacity

/-- Decision: a request's level is its causal hop (`CausalHop.nextHop`), and
hops at or past the last level share it. A turn, the delegate it starts and
that delegate's own delegate each take a worker at a level of their own, so
none of them waits for a worker held at the level of the request that caused
it. Runs a turn fires and the wakes returning results to its session keep hop
zero and share the first level with other sessions. -/
def levels : Nat := 3

/-- Decision: one agent runs at least 16 sessions on its first level at once,
so the whole fan-out of one turn (`MAX_BACKGROUNDED_TOOLS_PER_PARENT`) starts
at once on the next level. An Agent may set its own count. -/
def defaultLevelWorkers : Nat := 16

/-- Decision: an Agent may set up to 256 workers per level; more only starves
the host's threads and database connections without running more at once. -/
def maxLevelWorkers : Nat := 256

def requestWorkersValid (n : Nat) : Bool := 1 ≤ n && n ≤ maxLevelWorkers

/-- The most requests of one level that may wait with their worker given back, as
an Agent's operator may set it. -/
def waitCapValid (n : Nat) : Bool := n ≤ maxLevelWorkers

/-- Decision: an Agent's cap on workerless waits is its own count when it sets a
valid one and the level's workers otherwise, so a level waits at most as widely
as it works and never starts a daemon per waiting request. -/
def resolveWaitCap (levelWorkers : Nat) (requested : Option Nat) : Nat :=
  match requested with
  | some n => if waitCapValid n then n else levelWorkers
  | none => levelWorkers

theorem resolveWaitCap_le_max (levelWorkers : Nat) (requested : Option Nat)
    (h : levelWorkers ≤ maxLevelWorkers) : resolveWaitCap levelWorkers requested ≤ maxLevelWorkers := by
  unfold resolveWaitCap waitCapValid maxLevelWorkers at *
  split <;> (try split) <;> simp_all

/-- The workers per level an Agent runs: its own count when it is valid, else
the default. -/
def resolveLevelWorkers : Option Nat → Nat
  | some n => if requestWorkersValid n then n else defaultLevelWorkers
  | none => defaultLevelWorkers

theorem resolveLevelWorkers_pos (requested : Option Nat) : 0 < resolveLevelWorkers requested := by
  unfold resolveLevelWorkers requestWorkersValid defaultLevelWorkers
  split <;> (try split) <;> simp_all <;> omega

theorem resolveLevelWorkers_le_max (requested : Option Nat) :
    resolveLevelWorkers requested ≤ maxLevelWorkers := by
  unfold resolveLevelWorkers requestWorkersValid defaultLevelWorkers maxLevelWorkers
  split <;> (try split) <;> simp_all

def level (hop : Nat) : Nat := min hop (levels - 1)

/-- The most requests one Agent runs at once. -/
def workers (levelWorkers : Nat) : Nat := levels * levelWorkers

inductive Lane where
  | auxiliary
  | level (index : Nat)
  deriving DecidableEq, Repr

/-- Decision: a session-title audit or an access review (an auxiliary request)
takes no worker; it has a lane of its own whose worker only starts it. It is
the one request the session queue offers while its session has a request
running (`SessionQueueState.active`), so on a worker level it would wait for
that request, its own session's turn, to end. -/
def lane (auxiliary : Bool) (hop : Nat) : Lane :=
  if auxiliary then .auxiliary else .level (level hop)

theorem auxiliary_requests_wait_for_no_worker (hop : Nat) : lane true hop = .auxiliary := rfl

abbrev Pools := List State

def initial (levelWorkers : Nat) : Pools :=
  List.replicate levels (WorkerCapacity.initial levelWorkers)

theorem initial_waitCap (levelWorkers : Nat) :
    (WorkerCapacity.initial levelWorkers).waitCap = levelWorkers := rfl

def admit (pools : Pools) (hop : Nat) (ticket : Ticket) : Option Pools :=
  (pools[level hop]?.bind (acquire · ticket)).map (pools.set (level hop))

def release (pools : Pools) (hop : Nat) (ticket : Ticket) : Pools :=
  match pools[level hop]? with
  | some pool => pools.set (level hop) (WorkerCapacity.release pool ticket)
  | none => pools

/-- The request of `ticket` at `hop` sits through a tool call on `toolName`;
only one on an external process gives its worker back (`WorkerCapacity.wait`),
and only while the level is under its cap of workerless waits. -/
def wait (pools : Pools) (hop : Nat) (ticket : Ticket) (toolName : String) : Pools :=
  match pools[level hop]? with
  | some pool => pools.set (level hop) (WorkerCapacity.wait pool ticket toolName)
  | none => pools

/-- The request of `ticket` at `hop` has work again. -/
def wake (pools : Pools) (hop : Nat) (ticket : Ticket) : Pools :=
  match pools[level hop]? with
  | some pool => pools.set (level hop) (WorkerCapacity.wake pool ticket)
  | none => pools

/-- Requests holding a worker; a request waiting on an external process is not
one. -/
def live (pools : Pools) : Nat := (pools.map fun pool => pool.active.card).sum

def Safe (levelWorkers : Nat) (pools : Pools) : Prop :=
  pools.length = levels ∧
    ∀ pool ∈ pools, WorkerCapacity.Safe pool ∧ pool.activeLimit = levelWorkers

theorem level_lt_levels (hop : Nat) : level hop < levels := by
  unfold level levels; omega

theorem cause_and_caused_levels_differ (hop : Nat) (h : hop + 1 < levels) :
    level (hop + 1) ≠ level hop := by
  unfold level at *; omega

/-- A request is admitted exactly when its own level has a free worker,
whatever runs at every other level. -/
theorem admit_reads_only_its_level (p q : Pools) (hop : Nat) (ticket : Ticket)
    (h : p[level hop]? = q[level hop]?) :
    (admit p hop ticket).isSome = (admit q hop ticket).isSome := by
  unfold admit
  rw [h]
  cases (q[level hop]?.bind fun pool => acquire pool ticket) <;> rfl

/-- A full level never refuses the requests its own requests cause: changing
the cause's level leaves the caused request's admission as it was. -/
theorem caused_admission_ignores_the_cause_level (p : Pools) (pool : State) (hop : Nat)
    (h : hop + 1 < levels) (ticket : Ticket) :
    (admit (p.set (level hop) pool) (hop + 1) ticket).isSome =
      (admit p (hop + 1) ticket).isSome := by
  apply admit_reads_only_its_level
  rw [List.getElem?_set]
  simp [cause_and_caused_levels_differ hop h |>.symm]

theorem initial_safe (levelWorkers : Nat) : Safe levelWorkers (initial levelWorkers) := by
  refine ⟨by simp [initial], ?_⟩
  intro pool hpool
  simp only [initial, List.mem_replicate] at hpool
  rw [hpool.2]
  exact ⟨WorkerCapacity.initial_safe _, rfl⟩

private theorem safe_set (levelWorkers : Nat) (pools : Pools) (index : Nat) (pool : State)
    (hs : Safe levelWorkers pools)
    (hpool : WorkerCapacity.Safe pool ∧ pool.activeLimit = levelWorkers) :
    Safe levelWorkers (pools.set index pool) := by
  refine ⟨by simp [hs.1], ?_⟩
  intro member hmember
  rcases List.mem_or_eq_of_mem_set hmember with hold | hnew
  · exact hs.2 member hold
  · rw [hnew]; exact hpool

theorem admit_safe {levelWorkers : Nat} {p q : Pools} {hop : Nat} {ticket : Ticket}
    (hs : Safe levelWorkers p) (h : admit p hop ticket = some q) : Safe levelWorkers q := by
  unfold admit at h
  cases hget : p[level hop]? with
  | none => simp [hget] at h
  | some pool =>
    cases hacquire : acquire pool ticket with
    | none => simp [hget, hacquire] at h
    | some next =>
      simp [hget, hacquire] at h
      subst h
      have hmem : pool ∈ p := List.mem_of_getElem? hget
      have hpool := hs.2 pool hmem
      refine safe_set levelWorkers p (level hop) next hs ⟨acquire_safe hpool.1 hacquire, ?_⟩
      unfold acquire at hacquire
      split at hacquire
      · cases hacquire; exact hpool.2
      · contradiction

theorem release_safe {levelWorkers : Nat} {p : Pools} (hs : Safe levelWorkers p) (hop : Nat)
    (ticket : Ticket) : Safe levelWorkers (release p hop ticket) := by
  unfold release
  cases hget : p[level hop]? with
  | none => exact hs
  | some pool =>
    have hpool := hs.2 pool (List.mem_of_getElem? hget)
    refine safe_set levelWorkers p (level hop) _ hs
      ⟨WorkerCapacity.release_safe hpool.1 ticket, ?_⟩
    rw [WorkerCapacity.release_activeLimit]; exact hpool.2

theorem wait_safe {levelWorkers : Nat} {p : Pools} (hs : Safe levelWorkers p) (hop : Nat)
    (ticket : Ticket) (toolName : String) : Safe levelWorkers (wait p hop ticket toolName) := by
  unfold wait
  cases hget : p[level hop]? with
  | none => exact hs
  | some pool =>
    have hpool := hs.2 pool (List.mem_of_getElem? hget)
    refine safe_set levelWorkers p (level hop) _ hs
      ⟨WorkerCapacity.wait_safe hpool.1 ticket toolName, ?_⟩
    rw [WorkerCapacity.wait_activeLimit]; exact hpool.2

/-- A level's workerless waits stay within the cap its pool holds. -/
theorem wait_stays_within_the_cap {waitCap : Nat} {p : Pools}
    (hop : Nat) (ticket : Ticket) (toolName : String)
    (hcap : ∀ pool ∈ p, pool.waitCap = waitCap ∧ pool.waiting.card ≤ waitCap) :
    ∀ pool ∈ wait p hop ticket toolName, pool.waiting.card ≤ waitCap := by
  unfold wait
  cases hget : p[level hop]? with
  | none =>
    simp only [hget]
    exact fun pool hpool => (hcap pool hpool).2
  | some pool =>
    simp only [hget]
    intro member hmember
    rcases List.mem_or_eq_of_mem_set hmember with hmember | hnew
    · exact (hcap member hmember).2
    · subst hnew
      have hhere := hcap pool (List.mem_of_getElem? hget)
      have hle := WorkerCapacity.wait_respects_the_cap (s := pool) ticket toolName (by
        rw [hhere.1]; exact hhere.2)
      rwa [hhere.1] at hle

theorem wake_safe {levelWorkers : Nat} {p : Pools} (hs : Safe levelWorkers p) (hop : Nat)
    (ticket : Ticket) : Safe levelWorkers (wake p hop ticket) := by
  unfold wake
  cases hget : p[level hop]? with
  | none => exact hs
  | some pool =>
    have hpool := hs.2 pool (List.mem_of_getElem? hget)
    refine safe_set levelWorkers p (level hop) _ hs
      ⟨WorkerCapacity.wake_safe hpool.1 ticket, ?_⟩
    rw [WorkerCapacity.wake_activeLimit]; exact hpool.2

private theorem sum_bounded (levelWorkers : Nat) (pools : Pools)
    (h : ∀ pool ∈ pools, pool.active.card ≤ levelWorkers) :
    (pools.map fun pool => pool.active.card).sum ≤ pools.length * levelWorkers := by
  induction pools with
  | nil => simp
  | cons head tail ih =>
    simp only [List.map_cons, List.sum_cons, List.length_cons]
    have hhead := h head (List.mem_cons_self _ _)
    have htail := ih fun pool hpool => h pool (List.mem_cons_of_mem _ hpool)
    rw [Nat.succ_mul]
    omega

/-- An Agent never runs more than `workers levelWorkers` requests at once, and
a waiting request is not one of them. -/
theorem live_bounded {levelWorkers : Nat} {p : Pools} (hs : Safe levelWorkers p) :
    live p ≤ workers levelWorkers := by
  unfold live workers
  rw [← hs.1]
  apply sum_bounded levelWorkers
  intro pool hpool
  have hsafe := hs.2 pool hpool
  have := hsafe.1
  unfold WorkerCapacity.Safe at this
  omega

/-- Decision: a worker admits a request to run; whether it runs its session's
turn is the claim's (`Triggers.Durable.observedClaimAllowed`), taken in the
claim transaction, which writes the session's document so two claims of one
session commit one at a time. However many workers hold requests of one
session, a request of a session another request is running is refused and
returns to pending, so a session runs one request at a time, in arrival order;
parallelism is across sessions. -/
theorem a_session_runs_one_request_whatever_the_workers
    (candidate running : Triggers.Durable.ClaimObservation)
    (rows : List Triggers.Durable.ClaimObservation) (hm : running ∈ rows)
    (hd : running.document ≠ candidate.document)
    (howner : candidate.owner = running.owner) (hsession : candidate.session = running.session)
    (hr : running.running = true) (ht : running.terminal = false) :
    Triggers.Durable.observedClaimAllowed candidate rows = false :=
  Triggers.Durable.running_conflict_prevents_claim candidate running rows hm hd
    (by simp [Triggers.Durable.claimConflict, howner, hsession]) hr ht

end CanonicalOutput.Execution.WorkerLevels
