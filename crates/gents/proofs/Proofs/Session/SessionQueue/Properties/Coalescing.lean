import Proofs.Session.SessionQueue.Properties.Ordering

namespace SessionQueue

theorem containsCoalescedQueueKey_false
    {entries : List QueueEntry}
    {source : QueueSource}
    {key : QueueKey}
    (h_missing : containsCoalescedQueueKey entries source key = false) :
    ∀ entry, entry ∈ entries → ¬ CoalescedKeyMatch entry source key := by
  induction entries with
  | nil =>
      intro entry h_mem
      simp at h_mem
  | cons head tail ih =>
      by_cases h_head : CoalescedKeyMatch head source key
      · simp [containsCoalescedQueueKey, h_head] at h_missing
      · simp [containsCoalescedQueueKey, h_head] at h_missing
        intro entry h_mem
        simp at h_mem
        rcases h_mem with h_eq | h_tail
        · rw [h_eq]
          exact h_head
        · exact ih h_missing entry h_tail

theorem uniqueCoalescedQueueKeys_append_append
    {entries : List QueueEntry}
    {entry : QueueEntry}
    (h_unique : UniqueCoalescedQueueKeys entries)
    (h_policy : entry.policy = .append) :
    UniqueCoalescedQueueKeys (entries ++ [entry]) := by
  induction entries with
  | nil =>
      simp [UniqueCoalescedQueueKeys]
  | cons head tail ih =>
      simp [UniqueCoalescedQueueKeys] at h_unique ⊢
      constructor
      · intro source key h_head_source h_head_policy h_head_key other h_other
        rcases h_other with h_tail | h_entry
        · exact h_unique.1 source key h_head_source h_head_policy h_head_key other h_tail
        · rw [h_entry]
          intro h_match
          have h_bad : QueuePolicy.append = QueuePolicy.coalesce := by
            rw [← h_policy]
            exact h_match.2.1
          cases h_bad
      · exact ih h_unique.2

theorem uniqueCoalescedQueueKeys_append_fresh
    {entries : List QueueEntry}
    {entry : QueueEntry}
    {key : QueueKey}
    (h_unique : UniqueCoalescedQueueKeys entries)
    (h_key : entry.queueKey = some key)
    (h_missing : containsCoalescedQueueKey entries entry.source key = false) :
    UniqueCoalescedQueueKeys (entries ++ [entry]) := by
  induction entries with
  | nil =>
      simp [UniqueCoalescedQueueKeys]
  | cons head tail ih =>
      simp [UniqueCoalescedQueueKeys] at h_unique ⊢
      constructor
      · intro source key' h_head_source h_head_policy h_head_key other h_other
        rcases h_other with h_tail | h_entry
        · exact h_unique.1 source key' h_head_source h_head_policy h_head_key other h_tail
        · rw [h_entry]
          intro h_match
          have h_entry_source : entry.source = source := h_match.1
          have h_entry_key : key = key' := by
            have h_some : some key = some key' := by
              rw [← h_key]
              exact h_match.2.2
            exact Option.some.inj h_some
          have h_no_head :=
            containsCoalescedQueueKey_false h_missing head (by simp)
          exact h_no_head (by
            rw [h_entry_source, h_entry_key]
            exact ⟨h_head_source, h_head_policy, h_head_key⟩)
      · apply ih h_unique.2
        have h_tail_missing : containsCoalescedQueueKey tail entry.source key = false := by
          by_cases h_head : CoalescedKeyMatch head entry.source key
          · simp [containsCoalescedQueueKey, CoalescedKeyMatch, h_head.1, h_head.2.1, h_head.2.2] at h_missing
          · simp [containsCoalescedQueueKey, CoalescedKeyMatch] at h_missing
            by_cases h_source : head.source = entry.source
            · by_cases h_head_policy : head.policy = QueuePolicy.coalesce
              · have h_head_key : head.queueKey ≠ some key := by
                  intro h_head_key
                  exact h_head ⟨h_source, h_head_policy, h_head_key⟩
                simp [h_source, h_head_policy, h_head_key] at h_missing
                exact h_missing
              · simp [h_source, h_head_policy] at h_missing
                exact h_missing
            · simp [h_source] at h_missing
              exact h_missing
        exact h_tail_missing

theorem uniqueCoalescedQueueKeys_tail
    {entry : QueueEntry}
    {rest : List QueueEntry}
    (h_unique : UniqueCoalescedQueueKeys (entry :: rest)) :
    UniqueCoalescedQueueKeys rest := by
  simpa [UniqueCoalescedQueueKeys] using h_unique.2

theorem uniqueCoalescedQueueKeys_drop
    {entries : List QueueEntry} (count : Nat)
    (h_unique : UniqueCoalescedQueueKeys entries) :
    UniqueCoalescedQueueKeys (entries.drop count) := by
  induction entries generalizing count with
  | nil => simpa using h_unique
  | cons head tail ih =>
      cases count with
      | zero => simpa using h_unique
      | succ count =>
          simpa using ih count (uniqueCoalescedQueueKeys_tail h_unique)

theorem pendingAfterDrain_preserves_uniqueCoalescedQueueKeys
    {source : QueueSource}
    {queueKey : Option QueueKey}
    {entries : List QueueEntry}
    (h_unique : UniqueCoalescedQueueKeys entries) :
    UniqueCoalescedQueueKeys (pendingAfterDrain source queueKey entries) := by
  induction entries with
  | nil =>
      simp [UniqueCoalescedQueueKeys]
  | cons head tail ih =>
      simp [UniqueCoalescedQueueKeys] at h_unique
      by_cases h_match : head.matchesAutomatedWakeup source queueKey = true
      · simp [h_match]
        exact ih h_unique.2
      · simp [h_match, UniqueCoalescedQueueKeys]
        constructor
        · intro matchSource key h_head_source h_head_policy h_head_key other h_other
          exact h_unique.1 matchSource key h_head_source h_head_policy h_head_key other
            (pendingAfterDrain_mem_original h_other)
        · exact ih h_unique.2

theorem pendingAfterDrainMatching_preserves_uniqueCoalescedQueueKeys
    {source : QueueSource} {queueKey : Option QueueKey}
    {allowed : QueueEntry → Bool} {entries : List QueueEntry}
    (h_unique : UniqueCoalescedQueueKeys entries) :
    UniqueCoalescedQueueKeys
      (pendingAfterDrainMatching source queueKey allowed entries) := by
  induction entries with
  | nil => simp [pendingAfterDrainMatching, UniqueCoalescedQueueKeys]
  | cons head tail ih =>
      simp [UniqueCoalescedQueueKeys] at h_unique
      simp only [pendingAfterDrainMatching]
      split
      · exact ih h_unique.2
      · simp only [UniqueCoalescedQueueKeys]
        constructor
        · intro matchSource key h_head_source h_head_policy h_head_key other h_other
          exact h_unique.1 matchSource key h_head_source h_head_policy h_head_key other
            (pendingAfterDrainMatching_mem_original h_other)
        · exact ih h_unique.2

theorem uniqueCoalescedQueueKeys_sublist
    {entries smaller : List QueueEntry}
    (h_sub : smaller.Sublist entries)
    (h_unique : UniqueCoalescedQueueKeys entries) :
    UniqueCoalescedQueueKeys smaller := by
  induction h_sub with
  | slnil => exact h_unique
  | cons head _ ih => exact ih (uniqueCoalescedQueueKeys_tail h_unique)
  | cons₂ head h_rest ih =>
      simp only [UniqueCoalescedQueueKeys] at h_unique ⊢
      exact ⟨fun source key h_source h_policy h_key other h_mem =>
        h_unique.1 source key h_source h_policy h_key other (h_rest.subset h_mem),
        ih h_unique.2⟩

def CoalesceDistinct (a b : QueueEntry) : Prop :=
  ∀ source key, a.source = source → a.policy = .coalesce → a.queueKey = some key →
    ¬ CoalescedKeyMatch b source key

theorem coalesceDistinct_symm {a b : QueueEntry} (h : CoalesceDistinct a b) :
    CoalesceDistinct b a := by
  intro source key hs hp hk hm
  exact h source key hm.1 hm.2.1 hm.2.2 ⟨hs, hp, hk⟩

theorem uniqueCoalescedQueueKeys_iff_pairwise (entries : List QueueEntry) :
    UniqueCoalescedQueueKeys entries ↔ entries.Pairwise CoalesceDistinct := by
  induction entries with
  | nil => simp [UniqueCoalescedQueueKeys]
  | cons entry rest ih =>
      rw [List.pairwise_cons, ← ih]
      simp only [UniqueCoalescedQueueKeys]
      constructor
      · rintro ⟨h, hr⟩
        exact ⟨fun other ho source key hs hp hk => h source key hs hp hk other ho, hr⟩
      · rintro ⟨h, hr⟩
        exact ⟨fun source key hs hp hk other ho => h other ho source key hs hp hk, hr⟩

theorem uniqueCoalescedQueueKeys_perm {xs ys : List QueueEntry} (h_perm : xs.Perm ys)
    (h : UniqueCoalescedQueueKeys xs) : UniqueCoalescedQueueKeys ys := by
  rw [uniqueCoalescedQueueKeys_iff_pairwise] at h ⊢
  exact h.perm h_perm (fun hab => coalesceDistinct_symm hab)

theorem transition_preserves_uniqueCoalescedQueueKeys
    {pre post : SessionQueueState}
    (h_trans : Transition pre post)
    (h_unique : UniqueCoalescedQueueKeys (pre.folding ++ pre.pending)) :
    UniqueCoalescedQueueKeys (post.folding ++ post.pending) := by
  cases h_trans with
  | append_pending h_policy _ _ _ h_post =>
      rw [h_post, SessionQueueState.appendPending, ← List.append_assoc]
      exact uniqueCoalescedQueueKeys_append_append h_unique h_policy
  | coalesce_pending_new h_well_formed _ h_missing _ h_post =>
      rw [h_post, SessionQueueState.appendPending, ← List.append_assoc]
      exact uniqueCoalescedQueueKeys_append_fresh h_unique h_well_formed.2.2 h_missing
  | coalesce_pending_existing _ _ h_post =>
      simpa [h_post] using h_unique
  | claim_next _ h_pending h_post =>
      rw [h_pending] at h_unique
      rw [h_post, SessionQueueState.claimHead]
      exact uniqueCoalescedQueueKeys_sublist
        (List.Sublist.append_left ((List.sublist_cons_self _ _)) _) h_unique
  | claim_folding _ h_pending h_post =>
      rw [h_pending] at h_unique
      rw [h_post, SessionQueueState.claimFolding]
      simp only [foldRun_append_drop]
      exact uniqueCoalescedQueueKeys_sublist
        ((List.sublist_cons_self _ _).trans (List.sublist_append_right _ _)) h_unique
  | consume_folded _ h_folding h_post =>
      rw [h_folding] at h_unique
      rw [h_post, SessionQueueState.consumeFolded]
      exact uniqueCoalescedQueueKeys_tail h_unique
  | finish_active _ h_post =>
      rw [h_post]
      show UniqueCoalescedQueueKeys ([] ++ pre.queued)
      rw [List.nil_append]
      exact uniqueCoalescedQueueKeys_perm (queued_perm pre).symm h_unique
  | drain_automated _ h_post =>
      rw [h_post, SessionQueueState.drainAutomatedWakeups]
      exact uniqueCoalescedQueueKeys_sublist
        (List.Sublist.append_left (pendingAfterDrainMatching_sublist _ _ _ _) _) h_unique
  | drain_observed_automated _ h_post =>
      rw [h_post, SessionQueueState.drainObservedAutomatedWakeups]
      exact uniqueCoalescedQueueKeys_sublist
        (List.Sublist.append_left (pendingAfterDrainMatching_sublist _ _ _ _) _) h_unique

theorem trace_preserves_uniqueCoalescedQueueKeys
    {pre post : SessionQueueState}
    (h_trace : Trace pre post)
    (h_unique : UniqueCoalescedQueueKeys (pre.folding ++ pre.pending)) :
    UniqueCoalescedQueueKeys (post.folding ++ post.pending) := by
  induction h_trace with
  | refl =>
      exact h_unique
  | step h_step _ ih =>
      exact ih (transition_preserves_uniqueCoalescedQueueKeys h_step h_unique)

theorem goal_queue_is_separate_from_background :
    let entry : QueueEntry := ⟨1, 0, 0, .queue, .goal, .coalesce, some 7, none, .scheduled, none, 0, none, none, true, true⟩
    entry.coalesceWellFormed 7 ∧
    containsCoalescedQueueKey [entry] .goal 7 = true ∧
    containsCoalescedQueueKey [entry] .backgroundCompletion 7 = false ∧
    entry.matchesAutomatedWakeup .backgroundCompletion (some 7) = false := by decide

end SessionQueue
