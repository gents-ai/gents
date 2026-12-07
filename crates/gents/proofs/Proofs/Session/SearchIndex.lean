namespace SessionSearchIndex

/-- How far a session's durable `AgentMessage` sequence has moved relative to
    the highest `turn_end` recorded in active `SessionSearchChunk` rows. -/
inductive Backlog where
  /-- No committed messages exist after `indexedThroughSeq`. -/
  | empty
  /-- Committed messages exist after `indexedThroughSeq`, below the live-turn
      batch threshold (`LIVE_BATCH_MIN_MESSAGES` and `CHUNK_CHARS`). -/
  | underBatch
  /-- Committed messages after `indexedThroughSeq` meet or exceed the live
      batch threshold, so an immutable prefix can be flushed without waiting
      for the active request to finish. -/
  | batchReady
  deriving DecidableEq, Repr

/-- Whether the session currently has an active (non-terminal) `AgentRequest`. -/
inductive RequestActivity where
  | active
  | quiet
  deriving DecidableEq, Repr

/-- Who requested the indexing pass. -/
inductive TriggerKind where
  /-- Automatic background daemon wakeup (request update or periodic sweep). -/
  | background
  /-- Explicit operator `gents sessions reindex` command. -/
  | explicitReindex
  deriving DecidableEq, Repr

/-- Whether the unindexed tail contains native (non-`ExternalImport`) messages
    or only `ExternalImport` messages owned by the external importer. -/
inductive TailOwnership where
  | native
  | externalImportOnly
  deriving DecidableEq, Repr

/-- What the indexer should do for this session on this pass. -/
inductive IndexDecision where
  /-- Nothing to index right now; leave watermark unchanged. -/
  | skip
  /-- Wait for more messages or for the active request to settle before
      flushing, avoiding tiny 1-message chunks during live streaming. -/
  | defer
  /-- Read, chunk, embed, and append `SessionSearchChunk` rows covering
      `(indexedThroughSeq ..= committedMaxSeq]`. -/
  | flush
  deriving DecidableEq, Repr

/-- Pure decision for whether a session's unindexed `AgentMessage` tail should
    be flushed into `SessionSearchChunk` rows now.

    - External-import-only tails belong to `external_import` (avoiding mid-import
      races with multi-transaction imports), unless an explicit operator reindex
      asks to repair missing chunks.
    - When there is no backlog, always `skip`.
    - When a full chunk batch is ready (`batchReady`), flush immediately even
      while a request is `active` so long ongoing sessions become searchable
      in real time.
    - When only a below-threshold tail exists (`underBatch`), `defer` while a
      request is `active`, and `flush` as soon as the session is `quiet` or on
      `explicitReindex`. -/
def decideIndex (backlog : Backlog) (activity : RequestActivity)
    (trigger : TriggerKind) (ownership : TailOwnership) : IndexDecision :=
  match backlog with
  | .empty => .skip
  | .underBatch =>
      match ownership, trigger with
      | .externalImportOnly, .background => .skip
      | _, .explicitReindex => .flush
      | .native, .background =>
          match activity with
          | .active => .defer
          | .quiet => .flush
  | .batchReady =>
      match ownership, trigger with
      | .externalImportOnly, .background => .skip
      | _, _ => .flush

/-- Relationship between the durable active chunk watermark re-read inside the
    commit transaction (`currentWatermark`) and the snapshot watermark
    (`snapshotWatermark`) used to prepare chunks off-thread. -/
inductive WatermarkCheck where
  /-- Still equal to the snapshot watermark: safe to append prepared chunks. -/
  | matchesSnapshot
  /-- Another writer already advanced the watermark to or past `targetEndSeq`:
      this prepared batch is completely covered. -/
  | alreadyCovered
  /-- Another writer advanced the watermark partway
      (`snapshotWatermark < currentWatermark < targetEndSeq`): committing the
      prepared chunks would duplicate `(snapshotWatermark ..= currentWatermark]`
      or collide on `chunk_index`. Abort and re-read from the fresh watermark. -/
  | advancedPartially
  deriving DecidableEq, Repr

/-- Commit-time fencing action after off-thread embedding finishes. -/
inductive CommitDecision where
  | commitChunks
  | dropCovered
  | retryFromFreshWatermark
  deriving DecidableEq, Repr

/-- Decide how to finalize a prepared chunk batch inside the write transaction
    after re-reading the durable `SessionSearchChunk` watermark. -/
def decideCommit (check : WatermarkCheck) : CommitDecision :=
  match check with
  | .matchesSnapshot => .commitChunks
  | .alreadyCovered => .dropCovered
  | .advancedPartially => .retryFromFreshWatermark

/-- Classify commit-time watermark observation from exact durable sequence numbers. -/
def classifyWatermark (snapshotWatermark currentWatermark targetEndSeq : Nat) :
    WatermarkCheck :=
  if currentWatermark == snapshotWatermark then
    .matchesSnapshot
  else if currentWatermark >= targetEndSeq then
    .alreadyCovered
  else
    .advancedPartially

theorem empty_backlog_always_skips (a : RequestActivity) (t : TriggerKind)
    (o : TailOwnership) : decideIndex .empty a t o = .skip := by
  rfl

theorem quiet_native_backlog_always_flushes (b : Backlog) (hb : b ≠ .empty) :
    decideIndex b .quiet .background .native = .flush := by
  cases b <;> simp [decideIndex] at hb ⊢

theorem batch_ready_native_flushes_even_when_active (a : RequestActivity)
    (t : TriggerKind) : decideIndex .batchReady a t .native = .flush := by
  cases a <;> cases t <;> rfl

theorem under_batch_active_background_defers :
    decideIndex .underBatch .active .background .native = .defer := by
  rfl

theorem background_never_races_external_import (b : Backlog) (a : RequestActivity) :
    decideIndex b a .background .externalImportOnly = .skip := by
  cases b <;> cases a <;> rfl

theorem explicit_reindex_flushes_any_backlog (b : Backlog) (hb : b ≠ .empty)
    (a : RequestActivity) (o : TailOwnership) :
    decideIndex b a .explicitReindex o = .flush := by
  cases b <;> cases a <;> cases o <;> simp [decideIndex] at hb ⊢

theorem commit_only_when_watermark_matches (c : WatermarkCheck) :
    decideCommit c = .commitChunks ↔ c = .matchesSnapshot := by
  cases c <;> simp [decideCommit]

/-- An append step `(w, t]` guarded by `decideCommit (classifyWatermark w cur t) = .commitChunks`
    strictly requires `cur = w`, so the new range starts immediately after the
    prior durable watermark with zero overlap and zero gap. -/
theorem fenced_append_contiguous (w cur t : Nat)
    (h : decideCommit (classifyWatermark w cur t) = .commitChunks) :
    cur = w := by
  unfold classifyWatermark at h
  split at h
  · rename_i heq
    exact beq_iff_eq.mp heq
  · split at h <;> simp [decideCommit] at h

end SessionSearchIndex
