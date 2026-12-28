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

/-- Whether a session's active chunks were all cut with the size and overlap the
    Node configures now. A chunk row records its own cut, so a changed setting
    is read from the rows and needs no separate reindex marker. -/
inductive CutCheck where
  | current
  | stale
  deriving DecidableEq, Repr

/-- Decision: coverage by a competing append only completes this pass if
    its active chunks use the prepared cut. An old-cut append requires a
    fresh snapshot even when it covers the whole sequence range.
    Decide how to finalize a prepared chunk batch inside the write transaction
    after re-reading the durable `SessionSearchChunk` watermark. -/
def decideCommit (check : WatermarkCheck) (cut : CutCheck) : CommitDecision :=
  match check, cut with
  | .matchesSnapshot, _ => .commitChunks
  | .alreadyCovered, .current => .dropCovered
  | _, _ => .retryFromFreshWatermark

/-- Classify commit-time watermark observation from exact durable sequence numbers. -/
def classifyWatermark (snapshotWatermark currentWatermark targetEndSeq : Nat) :
    WatermarkCheck :=
  if currentWatermark == snapshotWatermark then
    .matchesSnapshot
  else if currentWatermark >= targetEndSeq then
    .alreadyCovered
  else
    .advancedPartially

/-- Who wrote the session's messages: only this Node's requests, or at least
    some of them the external importer. -/
inductive SessionContents where
  | native
  | holdsImport
  deriving DecidableEq, Repr

/-- What to do with chunks already written, before their tail is considered. -/
inductive RebuildDecision where
  | keep
  /-- Leave the old cut searchable until the active request settles. -/
  | defer
  /-- Cut every committed message again, superseding the old chunks in the
      transaction that writes the new ones, so no search finds neither. -/
  | rebuild
  deriving DecidableEq, Repr

/-- When a changed cut reaches chunks already written.

    - The sweep rebuilds a native session once it is quiet.
    - The importer writes one session over several transactions, so a background
      rebuild of its session could collide with it; those wait for the
      operator's explicit reindex.
    - An explicit reindex rebuilds any stale session. -/
def decideRebuild (cut : CutCheck) (activity : RequestActivity)
    (trigger : TriggerKind) (contents : SessionContents) : RebuildDecision :=
  match cut, trigger, contents, activity with
  | .current, _, _, _ => .keep
  | .stale, .explicitReindex, _, _ => .rebuild
  | .stale, .background, .holdsImport, _ => .keep
  | .stale, .background, .native, .active => .defer
  | .stale, .background, .native, .quiet => .rebuild

theorem current_cut_is_never_rebuilt (a : RequestActivity) (t : TriggerKind)
    (c : SessionContents) : decideRebuild .current a t c = .keep := by
  cases a <;> cases t <;> cases c <;> rfl

theorem stale_native_cut_is_rebuilt_once_quiet (t : TriggerKind) :
    decideRebuild .stale .quiet t .native = .rebuild := by
  cases t <;> rfl

theorem explicit_reindex_rebuilds_any_stale_cut (a : RequestActivity)
    (c : SessionContents) :
    decideRebuild .stale a .explicitReindex c = .rebuild := by
  cases a <;> cases c <;> rfl

theorem background_never_rebuilds_an_import (cut : CutCheck) (a : RequestActivity) :
    decideRebuild cut a .background .holdsImport = .keep := by
  cases cut <;> cases a <;> rfl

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

theorem commit_only_when_watermark_matches (c : WatermarkCheck) (cut : CutCheck) :
    decideCommit c cut = .commitChunks ↔ c = .matchesSnapshot := by
  cases c <;> cases cut <;> simp [decideCommit]

/-- An append step `(w, t]` guarded by `decideCommit (classifyWatermark w cur t) cut = .commitChunks`
    strictly requires `cur = w`, so the new range starts immediately after the
    prior durable watermark with zero overlap and zero gap. -/
theorem fenced_append_contiguous (w cur t : Nat) (cut : CutCheck)
    (h : decideCommit (classifyWatermark w cur t) cut = .commitChunks) :
    cur = w := by
  unfold classifyWatermark at h
  split at h
  · rename_i heq
    exact beq_iff_eq.mp heq
  · split at h <;> cases cut <;> simp [decideCommit] at h

theorem stale_coverage_retries : decideCommit .alreadyCovered .stale = .retryFromFreshWatermark := by
  rfl

/-- Decision: a forced import can replace the whole active cut only when
    the external source covers every indexed turn. A continuation beyond
    that source requires a full session reindex. -/
def recutImport (cut : CutCheck) (coversIndexed : Bool) : Bool :=
  cut == .stale && coversIndexed

theorem partial_import_preserves_chunks (cut : CutCheck) :
    recutImport cut false = false := by cases cut <;> rfl

end SessionSearchIndex
