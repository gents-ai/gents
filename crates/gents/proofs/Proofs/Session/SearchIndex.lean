import Mathlib.Data.Multiset.AddSub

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

/-- Who wrote a set of messages, the unindexed tail or a whole session: at
    least one of them native (non-`ExternalImport`), or only the external
    importer. -/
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

/-- Decision: an import owns a session's index when the importer wrote every
    message of the session, and either the source it read holds every turn the
    index covers or the last import of it failed. A session continued natively
    holds turns the source does not. An index reaching past the source was
    otherwise written by a later read of it, such as another import's. In both
    cases the import only appends. -/
def importOwnsIndex (messages : TailOwnership) (sourceCoversIndex lastImportFailed : Bool) : Bool :=
  messages == .externalImportOnly && (sourceCoversIndex || lastImportFailed)

/-- An import that owns an index writes the chunks the session should hold at
    the current cut and that it lacks, and retires those it should not hold.
    Whatever it held, exactly the chunks it should hold are left. -/
theorem owned_import_leaves_the_desired_chunks {chunk : Type} [DecidableEq chunk]
    (held desired : Multiset chunk) :
    held - (held - desired) + (desired - held) = desired := by
  ext c
  simp only [Multiset.count_add, Multiset.count_sub]
  omega

/-- What asks the sweep scheduler to consider a full sweep of every saved
    session: an event that invalidates the incremental change feed, or the
    idle tick. -/
inductive SweepCause where
  /-- Runtime startup, before any session was swept. -/
  | startup
  /-- The change feed overflowed: row changes were dropped outright. -/
  | overflow
  /-- The change feed closed: no further row changes arrive. -/
  | feedClosed
  /-- Access changed: rows the last sweep never saw may now be visible. -/
  | accessChanged
  /-- Node settings changed: chunks already written may be stale. -/
  | settingsChanged
  /-- An idle scheduler tick with no change event. -/
  | tick
  deriving DecidableEq, Repr

/-- Whether an event owes a full sweep that has not run yet. -/
inductive SweepOwed where
  /-- Nothing owes a full sweep. -/
  | settled
  /-- An access change owed a full sweep; it waits out the quiet window. -/
  | accessOwed
  /-- A full sweep failed; it retries on the next tick. -/
  | retryOwed
  deriving DecidableEq, Repr

/-- How long since the last full sweep finished, coarsely: under 5 minutes,
    from 5 minutes, from 1 hour. -/
inductive SweepAge where
  | fresh
  | pastQuiet
  | pastSafety
  deriving DecidableEq, Repr

/-- Whether the scheduler runs a full sweep of every saved session now. -/
inductive SweepDecision where
  | runFull
  | wait
  deriving DecidableEq, Repr

/-- Pure decision for whether a change event or idle tick runs a full sweep
    of every saved session.

    - Startup, a feed overflow and a closed feed run one immediately: the
      incremental feed no longer names what changed.
    - Changed Node settings run one immediately: they can make the chunks of
      any session stale.
    - An access change only owes a full sweep; it never runs one itself, so
      any number of them before the window passes costs one sweep.
    - A tick runs an owed access sweep once 5 minutes passed since the last
      full sweep finished, retries a failed sweep at once, and runs the 1 hour
      safety sweep even with nothing owed. -/
def decideSweep (cause : SweepCause) (owed : SweepOwed) (age : SweepAge) :
    SweepDecision :=
  match cause with
  | .startup | .overflow | .feedClosed | .settingsChanged => .runFull
  | .accessChanged => .wait
  | .tick =>
      match owed with
      | .retryOwed => .runFull
      | .accessOwed =>
          match age with
          | .fresh => .wait
          | .pastQuiet => .runFull
          | .pastSafety => .runFull
      | .settled =>
          match age with
          | .fresh => .wait
          | .pastQuiet => .wait
          | .pastSafety => .runFull

/-- A feed that dropped or stopped delivering row changes runs a full sweep at
    once, whatever else is owed or how recently one finished. -/
theorem lost_updates_run_full_now (owed : SweepOwed) (age : SweepAge) :
    decideSweep .overflow owed age = .runFull ∧
      decideSweep .feedClosed owed age = .runFull :=
  ⟨rfl, rfl⟩

/-- A settings change recuts stale chunks without waiting for a tick. -/
theorem settings_change_runs_full_now (owed : SweepOwed) (age : SweepAge) :
    decideSweep .settingsChanged owed age = .runFull :=
  rfl

/-- An owed access sweep waits only inside the quiet window: every tick from
    5 minutes after the last full sweep runs it. -/
theorem owed_access_sweep_runs_once_past_the_window (age : SweepAge) :
    decideSweep .tick .accessOwed age = .wait ↔ age = .fresh := by
  cases age <;> simp [decideSweep]

/-- An idle tick with nothing owed normally waits, and runs the safety sweep
    only once an hour has passed. -/
theorem idle_tick_runs_only_past_an_hour (age : SweepAge) :
    decideSweep .tick .settled age = .wait ↔ age ≠ .pastSafety := by
  cases age <;> simp [decideSweep]

/-- A failed full sweep retries on the next tick, without waiting out the
    quiet window again. -/
theorem failed_sweep_retries_on_the_next_tick (age : SweepAge) :
    decideSweep .tick .retryOwed age = .runFull := by
  cases age <;> rfl

end SessionSearchIndex
