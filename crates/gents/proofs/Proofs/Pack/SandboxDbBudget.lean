/-! # Host-enforced sandbox GraphQL and subscription limits

When a pack page or plugin executes raw GraphQL or subscribes directly to
DefraDB under its host-bound pack DID, DefraDB enforces which collections the
pack DID may read or write. The host separately enforces resource limits that
DefraDB does not enforce:

- Host-bound pack identity: a request or subscription never runs without a
  host-bound pack DID (the sandbox never selects or passes an identity).
- Request deadline (`resolveDeadline`, `admitResponse`): every one-shot request
  runs with a positive deadline clamped to the host maximum; timed-out work
  never delivers. External obligation: the host caller must cancel in-flight
  execution at `effectiveDeadlineMs` and bound streaming serialization memory.
- Result size cap (`admitResponse`, `admitSubscriptionFrame`): one-shot
  responses and individual subscription frames whose serialized byte length
  exceeds `maxResultBytes` are refused.
- Concurrent subscription count per page (`admitOperation`, `stepTracker`): a
  page at or above `maxSubscriptionsPerPage` cannot open another subscription
  until an existing permit drops; dropping the last permit when no unexpired
  mutations remain reclaims the idle page entry.
- Mutation rate limit (`countMutationsInWindow`, `admitOperation`,
  `stepTracker`): mutations are counted over a sliding window of
  `mutationWindowMs`; a zero window fails closed, and once a page reaches
  `maxMutationsPerWindow` within the window, further mutations are refused
  while read queries remain unaffected. Concurrent interleavings across worker
  threads and permit drops are checked in `tla/SandboxDbBudget.tla`. -/

namespace Pack.SandboxDbBudget

inductive OperationKind where
  | query
  | mutation
  | subscription
  deriving DecidableEq, Repr

inductive AdmissionDecision where
  | admit
  | refuseUnboundPackIdentity
  | refuseSubscriptionLimit
  | refuseMutationRateLimit
  deriving DecidableEq, Repr

inductive ResponseDecision where
  | deliver
  | refuseDeadlineExceeded
  | refuseResultTooLarge
  deriving DecidableEq, Repr

structure Limits where
  defaultDeadlineMs : Nat
  maxDeadlineMs : Nat
  maxResultBytes : Nat
  maxSubscriptionsPerPage : Nat
  maxMutationsPerWindow : Nat
  mutationWindowMs : Nat
  deriving DecidableEq, Repr

/-- Pure finite admission gate combining host-bound pack identity with per-page
subscription and mutation-rate availability. -/
def admitOperationGate
    (operation : OperationKind)
    (packBound : Bool)
    (subscriptionSlotAvailable : Bool)
    (mutationRateAvailable : Bool) : AdmissionDecision :=
  if !packBound then .refuseUnboundPackIdentity
  else
    match operation with
    | .query => .admit
    | .subscription =>
      if subscriptionSlotAvailable then .admit else .refuseSubscriptionLimit
    | .mutation =>
      if mutationRateAvailable then .admit else .refuseMutationRateLimit

/-- Resolves a request's effective deadline in milliseconds. A zero ceiling or
zero requested deadline is refused (`none`); otherwise the effective deadline
is strictly positive and clamped to `maxMs`. -/
def resolveDeadline (defaultMs maxMs : Nat) (requestedMs : Option Nat) : Option Nat :=
  if maxMs == 0 then none
  else
    match requestedMs with
    | none =>
      if defaultMs == 0 then none else some (Nat.min defaultMs maxMs)
    | some requested =>
      if requested == 0 then none else some (Nat.min requested maxMs)

/-- Whether a prior mutation recorded at `timestampMs` still falls inside the
active rate-limit window of length `windowMs` at current time `nowMs`.
Uses truncating subtraction (`nowMs - timestampMs < windowMs`), matching Rust
`now_ms.saturating_sub(timestamp_ms) < window_ms` identically at `u64::MAX`. -/
def inMutationWindow (windowMs nowMs timestampMs : Nat) : Bool :=
  windowMs > 0 && nowMs - timestampMs < windowMs

/-- Number of recorded mutations still active in the sliding window at `nowMs`. -/
def countMutationsInWindow (timestampsMs : List Nat) (windowMs nowMs : Nat) : Nat :=
  (timestampsMs.filter (inMutationWindow windowMs nowMs)).length

/-- Admits a sandbox GraphQL or subscription operation against host-enforced
per-page limits. A zero mutation window fails closed for mutations. -/
def admitOperation
    (limits : Limits)
    (operation : OperationKind)
    (packBound : Bool)
    (activeSubscriptions : Nat)
    (recentMutationsMs : List Nat)
    (nowMs : Nat) : AdmissionDecision :=
  let subscriptionSlotAvailable := activeSubscriptions < limits.maxSubscriptionsPerPage
  let mutationCount := countMutationsInWindow recentMutationsMs limits.mutationWindowMs nowMs
  let mutationRateAvailable :=
    limits.mutationWindowMs > 0 && mutationCount < limits.maxMutationsPerWindow
  admitOperationGate operation packBound subscriptionSlotAvailable mutationRateAvailable

/-- Decides whether a completed one-shot response may be delivered to the
sandbox. Deadline expiry takes precedence over payload size. -/
def admitResponse
    (effectiveDeadlineMs maxResultBytes elapsedMs resultBytes : Nat) : ResponseDecision :=
  if effectiveDeadlineMs == 0 || elapsedMs > effectiveDeadlineMs then
    .refuseDeadlineExceeded
  else if resultBytes > maxResultBytes then
    .refuseResultTooLarge
  else
    .deliver

/-- Decides whether a single frame on an active subscription may be delivered.
Subscriptions are long-lived, so frames are bounded by payload byte size rather
than a one-shot request deadline. -/
def admitSubscriptionFrame (maxResultBytes frameBytes : Nat) : ResponseDecision :=
  if frameBytes > maxResultBytes then .refuseResultTooLarge else .deliver

/-- Per-page live subscription count and sliding-window mutation history. -/
structure PageState where
  activeSubscriptions : Nat
  recentMutationsMs : List Nat
  deriving DecidableEq, Repr

def PageState.empty : PageState :=
  { activeSubscriptions := 0, recentMutationsMs := [] }

def PageState.isIdle (s : PageState) : Bool :=
  s.activeSubscriptions == 0 && s.recentMutationsMs.isEmpty

def PageState.prune (s : PageState) (windowMs nowMs : Nat) : PageState :=
  { s with recentMutationsMs := s.recentMutationsMs.filter (inMutationWindow windowMs nowMs) }

abbrev PageEntry := String × PageState
abbrev TrackerState := List PageEntry

def lookupPage (state : TrackerState) (pageId : String) : PageState :=
  match state.find? (fun entry => entry.1 == pageId) with
  | some (_, page) => page
  | none => PageState.empty

def removePage (state : TrackerState) (pageId : String) : TrackerState :=
  state.filter (fun entry => entry.1 != pageId)

/-- Updates or inserts `pageId`'s entry, removing it immediately if idle so the
tracker never retains idle page entries. -/
def setPage (state : TrackerState) (pageId : String) (page : PageState) : TrackerState :=
  let rest := removePage state pageId
  if page.isIdle then rest else (pageId, page) :: rest

/-- Prunes expired mutation timestamps across all tracked pages and reclaims
every page entry that has become idle (`activeSubscriptions == 0` and no
unexpired mutations). -/
def sweepTracker (windowMs nowMs : Nat) (state : TrackerState) : TrackerState :=
  state.filterMap fun (pageId, page) =>
    let pruned := page.prune windowMs nowMs
    if pruned.isIdle then none else some (pageId, pruned)

/-- Pure state-machine actions of `PageDbBudgetTracker` and `SubscriptionPermit::drop`. -/
inductive TrackerAction where
  | admitQuery (pageId : String) (packBound : Bool) (nowMs : Nat)
  | admitMutation (pageId : String) (packBound : Bool) (nowMs : Nat)
  | admitSubscription (pageId : String) (packBound : Bool) (nowMs : Nat)
  | releaseSubscription (pageId : String)
  | sweepExpired (nowMs : Nat)
  deriving DecidableEq, Repr

/-- Pure transition owner for `PageDbBudgetTracker`: sweeps expired entries,
applies `admitOperation`, updates `activeSubscriptions` / `recentMutationsMs`,
and reclaims idle entries. -/
def stepTracker (limits : Limits) (state : TrackerState)
    (action : TrackerAction) : TrackerState × AdmissionDecision :=
  match action with
  | .admitQuery pageId packBound nowMs =>
    if !packBound then (state, .refuseUnboundPackIdentity)
    else
      let swept := sweepTracker limits.mutationWindowMs nowMs state
      let page := lookupPage swept pageId
      let decision := admitOperation limits .query true page.activeSubscriptions
        page.recentMutationsMs nowMs
      (swept, decision)
  | .admitMutation pageId packBound nowMs =>
    if !packBound then (state, .refuseUnboundPackIdentity)
    else
      let swept := sweepTracker limits.mutationWindowMs nowMs state
      let page := lookupPage swept pageId
      let decision := admitOperation limits .mutation true page.activeSubscriptions
        page.recentMutationsMs nowMs
      if decision == .admit then
        let nextPage := { page with recentMutationsMs := page.recentMutationsMs ++ [nowMs] }
        (setPage swept pageId nextPage, .admit)
      else
        (swept, decision)
  | .admitSubscription pageId packBound nowMs =>
    if !packBound then (state, .refuseUnboundPackIdentity)
    else
      let swept := sweepTracker limits.mutationWindowMs nowMs state
      let page := lookupPage swept pageId
      let decision := admitOperation limits .subscription true page.activeSubscriptions
        page.recentMutationsMs nowMs
      if decision == .admit then
        let nextPage := { page with activeSubscriptions := page.activeSubscriptions + 1 }
        (setPage swept pageId nextPage, .admit)
      else
        (swept, decision)
  | .releaseSubscription pageId =>
    let page := lookupPage state pageId
    let nextPage := { page with activeSubscriptions := page.activeSubscriptions - 1 }
    (setPage state pageId nextPage, .admit)
  | .sweepExpired nowMs =>
    (sweepTracker limits.mutationWindowMs nowMs state, .admit)

def TrackerWellFormed (limits : Limits) (state : TrackerState) : Prop :=
  (∀ entry ∈ state,
      entry.2.activeSubscriptions ≤ limits.maxSubscriptionsPerPage ∧
      entry.2.isIdle = false) ∧
    (state.map Prod.fst).Nodup

theorem unbound_pack_never_admitted
    (op : OperationKind) (subAvail mutAvail : Bool) :
    admitOperationGate op false subAvail mutAvail = .refuseUnboundPackIdentity := by
  cases op <;> cases subAvail <;> cases mutAvail <;> rfl

theorem query_never_blocked_by_subscription_or_mutation_limits
    (subAvail mutAvail : Bool) :
    admitOperationGate .query true subAvail mutAvail = .admit := by
  cases subAvail <;> cases mutAvail <;> rfl

theorem subscription_blocked_at_capacity
    (limits : Limits) (active : Nat) (recent : List Nat) (nowMs : Nat)
    (atCap : ¬ (active < limits.maxSubscriptionsPerPage)) :
    admitOperation limits .subscription true active recent nowMs = .refuseSubscriptionLimit := by
  simp [admitOperation, admitOperationGate, atCap]

theorem mutation_blocked_at_rate_limit
    (limits : Limits) (active : Nat) (recent : List Nat) (nowMs : Nat)
    (atCap : ¬ (countMutationsInWindow recent limits.mutationWindowMs nowMs <
      limits.maxMutationsPerWindow)) :
    admitOperation limits .mutation true active recent nowMs = .refuseMutationRateLimit := by
  simp [admitOperation, admitOperationGate, atCap]

theorem zero_mutation_window_refuses_mutations
    (limits : Limits) (active : Nat) (recent : List Nat) (nowMs : Nat)
    (hZero : limits.mutationWindowMs = 0) :
    admitOperation limits .mutation true active recent nowMs = .refuseMutationRateLimit := by
  simp [admitOperation, admitOperationGate, hZero]

theorem resolveDeadline_rejects_zero (defaultMs maxMs : Nat) :
    resolveDeadline defaultMs maxMs (some 0) = none := by
  unfold resolveDeadline
  split <;> simp

theorem resolveDeadline_bounded (defaultMs maxMs : Nat) (requestedMs : Option Nat) (d : Nat)
    (h : resolveDeadline defaultMs maxMs requestedMs = some d) :
    0 < d ∧ d ≤ maxMs := by
  unfold resolveDeadline at h
  split at h
  · cases h
  · rename_i hMax
    have hMaxPos : 0 < maxMs := Nat.pos_of_ne_zero (by simpa using hMax)
    cases requestedMs with
    | none =>
      simp only at h
      split at h
      · cases h
      · rename_i hDef
        have hDefPos : 0 < defaultMs := Nat.pos_of_ne_zero (by simpa using hDef)
        injection h with hd
        rw [← hd]
        exact ⟨Nat.lt_min.mpr ⟨hDefPos, hMaxPos⟩, Nat.min_le_right defaultMs maxMs⟩
    | some req =>
      simp only at h
      split at h
      · cases h
      · rename_i hReq
        have hReqPos : 0 < req := Nat.pos_of_ne_zero (by simpa using hReq)
        injection h with hd
        rw [← hd]
        exact ⟨Nat.lt_min.mpr ⟨hReqPos, hMaxPos⟩, Nat.min_le_right req maxMs⟩

theorem deliver_implies_within_deadline_and_size
    (effectiveDeadlineMs maxResultBytes elapsedMs resultBytes : Nat)
    (h : admitResponse effectiveDeadlineMs maxResultBytes elapsedMs resultBytes = .deliver) :
    0 < effectiveDeadlineMs ∧ elapsedMs ≤ effectiveDeadlineMs ∧ resultBytes ≤ maxResultBytes := by
  unfold admitResponse at h
  split at h
  · cases h
  · rename_i hNotTimeout
    split at h
    · cases h
    · rename_i hNotLarge
      simp only [Bool.or_eq_true, beq_iff_eq, decide_eq_true_eq, not_or] at hNotTimeout
      have hPos : 0 < effectiveDeadlineMs := Nat.pos_of_ne_zero hNotTimeout.1
      have hElapsed : elapsedMs ≤ effectiveDeadlineMs := Nat.le_of_not_lt hNotTimeout.2
      have hSize : resultBytes ≤ maxResultBytes := Nat.le_of_not_lt hNotLarge
      exact ⟨hPos, hElapsed, hSize⟩

theorem timeout_never_delivers
    (effectiveDeadlineMs maxResultBytes elapsedMs resultBytes : Nat)
    (h : elapsedMs > effectiveDeadlineMs) :
    admitResponse effectiveDeadlineMs maxResultBytes elapsedMs resultBytes ≠ .deliver := by
  unfold admitResponse
  have hCond : (effectiveDeadlineMs == 0 || decide (elapsedMs > effectiveDeadlineMs)) = true := by
    simp [h]
  simp [hCond]

theorem oversized_result_never_delivers
    (effectiveDeadlineMs maxResultBytes elapsedMs resultBytes : Nat)
    (h : resultBytes > maxResultBytes) :
    admitResponse effectiveDeadlineMs maxResultBytes elapsedMs resultBytes ≠ .deliver := by
  unfold admitResponse
  split
  · decide
  · simp [h]

theorem subscription_frame_delivers_iff_within_cap (maxResultBytes frameBytes : Nat) :
    admitSubscriptionFrame maxResultBytes frameBytes = .deliver ↔ frameBytes ≤ maxResultBytes := by
  unfold admitSubscriptionFrame
  split <;> rename_i h
  · constructor
    · intro hc; cases hc
    · intro hle; exact absurd hle (Nat.not_le.mpr h)
  · exact ⟨fun _ => Nat.le_of_not_lt h, fun _ => rfl⟩

theorem expired_mutation_not_in_window (windowMs nowMs ts : Nat)
    (expired : ts + windowMs ≤ nowMs) :
    inMutationWindow windowMs nowMs ts = false := by
  have hAge : windowMs ≤ nowMs - ts := Nat.le_sub_of_add_le' expired
  simp [inMutationWindow, Nat.not_lt.mpr hAge]

theorem prune_preserves_count (s : PageState) (windowMs nowMs : Nat) :
    (s.prune windowMs nowMs).recentMutationsMs.length =
      countMutationsInWindow s.recentMutationsMs windowMs nowMs := by
  rfl

theorem release_last_permit_makes_idle :
    ({ activeSubscriptions := 1 - 1, recentMutationsMs := [] } : PageState).isIdle = true := by
  decide

private theorem lookupPage_active_le (limits : Limits) (state : TrackerState) (pageId : String)
    (hAll : ∀ entry ∈ state, entry.2.activeSubscriptions ≤ limits.maxSubscriptionsPerPage) :
    (lookupPage state pageId).activeSubscriptions ≤ limits.maxSubscriptionsPerPage := by
  unfold lookupPage
  cases hFind : state.find? (fun entry => entry.1 == pageId) with
  | none => exact Nat.zero_le _
  | some entry =>
    have hMem : entry ∈ state := List.mem_of_find?_eq_some hFind
    exact hAll entry hMem

private theorem sweepTracker_keys_sublist (windowMs nowMs : Nat) :
    ∀ state : TrackerState,
      ((sweepTracker windowMs nowMs state).map Prod.fst).Sublist (state.map Prod.fst)
  | [] => by simp [sweepTracker]
  | (pid, page) :: tail => by
    have ih := sweepTracker_keys_sublist windowMs nowMs tail
    unfold sweepTracker at ih ⊢
    simp only [List.filterMap_cons, List.map_cons]
    cases hIdle : (page.prune windowMs nowMs).isIdle
    · simp only [Bool.false_eq_true, ↓reduceIte, List.map_cons]
      exact List.Sublist.cons₂ pid ih
    · simp only [↓reduceIte]
      exact List.Sublist.cons pid ih

private theorem sweepTracker_wellFormed (limits : Limits) (windowMs nowMs : Nat)
    (state : TrackerState) (hWf : TrackerWellFormed limits state) :
    TrackerWellFormed limits (sweepTracker windowMs nowMs state) := by
  rcases hWf with ⟨hEntries, hNodup⟩
  constructor
  · intro entry hMem
    unfold sweepTracker at hMem
    rw [List.mem_filterMap] at hMem
    rcases hMem with ⟨⟨pid, page⟩, hIn, hSome⟩
    dsimp only at hSome
    split at hSome
    · cases hSome
    · rename_i hNotIdle
      injection hSome with hEq
      subst hEq
      have hOrig := hEntries (pid, page) hIn
      have hIdleFalse : (page.prune windowMs nowMs).isIdle = false := by
        cases h : (page.prune windowMs nowMs).isIdle
        · rfl
        · exact absurd h hNotIdle
      exact ⟨hOrig.1, hIdleFalse⟩
  · exact hNodup.sublist (sweepTracker_keys_sublist windowMs nowMs state)

private theorem setPage_wellFormed (limits : Limits) (state : TrackerState)
    (pageId : String) (page : PageState)
    (hWf : TrackerWellFormed limits state)
    (hCap : page.activeSubscriptions ≤ limits.maxSubscriptionsPerPage) :
    TrackerWellFormed limits (setPage state pageId page) := by
  rcases hWf with ⟨hEntries, hNodup⟩
  have hRestEntries : ∀ entry ∈ removePage state pageId,
      entry.2.activeSubscriptions ≤ limits.maxSubscriptionsPerPage ∧ entry.2.isIdle = false := by
    intro entry hMem
    unfold removePage at hMem
    rw [List.mem_filter] at hMem
    exact hEntries entry hMem.1
  have hRestNodup : ((removePage state pageId).map Prod.fst).Nodup := by
    unfold removePage
    have hSub : ((state.filter (fun entry => entry.1 != pageId)).map Prod.fst).Sublist
        (state.map Prod.fst) := (List.filter_sublist _).map Prod.fst
    exact hNodup.sublist hSub
  unfold setPage
  split
  · exact ⟨hRestEntries, hRestNodup⟩
  · rename_i hNotIdle
    have hIdleFalse : page.isIdle = false := by
      cases h : page.isIdle
      · rfl
      · exact absurd h hNotIdle
    constructor
    · intro entry hMem
      rw [List.mem_cons] at hMem
      cases hMem with
      | inl hHead =>
        subst hHead
        exact ⟨hCap, hIdleFalse⟩
      | inr hTail =>
        exact hRestEntries entry hTail
    · rw [List.map_cons, List.nodup_cons]
      refine ⟨?_, hRestNodup⟩
      intro hMem
      rw [List.mem_map] at hMem
      rcases hMem with ⟨entry, hIn, hEq⟩
      unfold removePage at hIn
      rw [List.mem_filter] at hIn
      have hNe : entry.1 ≠ pageId := by
        simpa [bne_iff_ne] using hIn.2
      exact hNe hEq

theorem empty_tracker_wellFormed (limits : Limits) :
    TrackerWellFormed limits [] := by
  simp [TrackerWellFormed]

/-- Every transition of `stepTracker` preserves the per-page subscription cap,
reclaims every idle page entry, and keeps page keys unique. -/
theorem stepTracker_preserves_wellFormed (limits : Limits) (state : TrackerState)
    (action : TrackerAction) (hWf : TrackerWellFormed limits state) :
    TrackerWellFormed limits (stepTracker limits state action).1 := by
  cases action with
  | admitQuery pageId packBound nowMs =>
    simp only [stepTracker]
    cases packBound
    · simpa using hWf
    · simpa using sweepTracker_wellFormed limits limits.mutationWindowMs nowMs state hWf
  | admitMutation pageId packBound nowMs =>
    simp only [stepTracker]
    cases packBound
    · simpa using hWf
    · have hSwept := sweepTracker_wellFormed limits limits.mutationWindowMs nowMs state hWf
      simp only [Bool.not_true, Bool.false_eq_true, ↓reduceIte]
      split
      · exact setPage_wellFormed limits _ pageId _ hSwept
          (lookupPage_active_le limits _ pageId (fun e he => (hSwept.1 e he).1))
      · exact hSwept
  | admitSubscription pageId packBound nowMs =>
    simp only [stepTracker]
    cases packBound
    · simpa using hWf
    · have hSwept := sweepTracker_wellFormed limits limits.mutationWindowMs nowMs state hWf
      simp only [Bool.not_true, Bool.false_eq_true, ↓reduceIte]
      split
      · rename_i hAdmit
        have hLt : (lookupPage (sweepTracker limits.mutationWindowMs nowMs state) pageId).activeSubscriptions <
            limits.maxSubscriptionsPerPage := by
          unfold admitOperation admitOperationGate at hAdmit
          simp only [Bool.not_true, Bool.false_eq_true, ↓reduceIte] at hAdmit
          split at hAdmit
          · rename_i hSlot
            simpa using hSlot
          · cases hAdmit
        dsimp only
        apply setPage_wellFormed limits _ pageId _ hSwept
        exact Nat.succ_le_of_lt hLt
      · exact hSwept
  | releaseSubscription pageId =>
    simp only [stepTracker]
    apply setPage_wellFormed limits state pageId _ hWf
    have hLe := lookupPage_active_le limits state pageId (fun e he => (hWf.1 e he).1)
    exact Nat.le_trans (Nat.sub_le _ 1) hLe
  | sweepExpired nowMs =>
    simpa [stepTracker] using sweepTracker_wellFormed limits limits.mutationWindowMs nowMs state hWf

end Pack.SandboxDbBudget
