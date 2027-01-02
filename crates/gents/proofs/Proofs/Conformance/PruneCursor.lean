import Proofs.Session.Compaction.PruneCursor
import Proofs.Conformance.Family

namespace Conformance.PruneCursor

open Lean
open Configuration (PruningMode validPruneCacheTtlSeconds)
open Compaction.PruneCursor
open Compaction.ImmutableEntry (PinnedSourceMessage)

deriving instance ToJson for PruningMode, OpenAiRetention,
  CacheTemperature, WriteOutcome, ExistingMatch

attribute [conformance_function]
  Compaction.PruneCursor.shouldAdvancePruneCursor
  Compaction.PruneCursor.preserveResultGate
  Compaction.PruneCursor.decidePruneWriteFinite

structure PruneTtlValidInput where
  pruneCacheTtlSeconds : Option Nat
  deriving ToJson

@[conformance_family]
def validPruneCacheTtlCases : Conformance.Family PruneTtlValidInput Bool where
  inputs := [⟨none⟩, ⟨some 0⟩, ⟨some 1⟩, ⟨some 300⟩, ⟨some 1800⟩, ⟨some 3600⟩]
  model := fun i => validPruneCacheTtlSeconds i.pruneCacheTtlSeconds

structure ColdReclaimFloorInput where
  netReclaimedBytes : Nat
  deriving ToJson

@[conformance_family]
def coldReclaimFloorCases : Conformance.Family ColdReclaimFloorInput Bool where
  inputs := [⟨0⟩, ⟨2048⟩, ⟨4095⟩, ⟨4096⟩, ⟨4097⟩, ⟨16384⟩]
  model := fun i => meetsColdReclaimFloor i.netReclaimedBytes

inductive CacheEvidenceKind where
  | unknown
  | noPriorTouch
  | touched
  deriving DecidableEq, Repr, ToJson

structure CacheFreshnessInput where
  kind : CacheEvidenceKind
  startedAtSec : Option Nat
  writeTtlSec : Option Nat
  nowSec : Nat
  deriving ToJson

private def toEvidence (i : CacheFreshnessInput) : CacheEvidence :=
  match i.kind, i.startedAtSec, i.writeTtlSec with
  | .unknown, _, _ => .unknown
  | .noPriorTouch, _, _ => .noPriorTouch
  | .touched, some s, some t => .touched s t
  | .touched, _, _ => .unknown

@[conformance_family]
def cacheFreshnessCases : Conformance.Family CacheFreshnessInput CacheTemperature where
  inputs :=
    [ ⟨.unknown, none, none, 1000⟩
    , ⟨.noPriorTouch, none, none, 1000⟩
    , ⟨.touched, some 1000, some 300, 1000⟩
    , ⟨.touched, some 1000, some 300, 1299⟩
    , ⟨.touched, some 1000, some 300, 1300⟩
    , ⟨.touched, some 1000, some 300, 1500⟩
    , ⟨.touched, some 1000, some 300, 900⟩
    , ⟨.touched, some 1000, some 3600, 4599⟩
    , ⟨.touched, some 1000, some 3600, 4600⟩
    , ⟨.touched, some 1000, some 1800, 2799⟩
    , ⟨.touched, some 1000, some 1800, 2800⟩
    ]
  model := fun i => classifyCache (toEvidence i) i.nowSec

structure ProviderTtlInput where
  provider : String
  claudeSubscriber : Bool
  claudeMainThread : Bool
  claudeUsingOverage : Bool
  openAiRetention : OpenAiRetention
  overrideSeconds : Option Nat
  deriving ToJson

@[conformance_family]
def providerTtlCases : Conformance.Family ProviderTtlInput Nat where
  inputs :=
    [ ⟨"ClaudeCliSubscription", true, true, false, .unknown, none⟩
    , ⟨"ClaudeCliSubscription", true, true, true, .unknown, none⟩
    , ⟨"ClaudeCliSubscription", true, false, false, .unknown, none⟩
    , ⟨"AnthropicApiKey", false, true, false, .unknown, none⟩
    , ⟨"AnthropicCompatible", false, true, false, .unknown, none⟩
    , ⟨"ClaudeBedrock", false, true, false, .unknown, none⟩
    , ⟨"ChatGptCodex", false, true, false, .legacyInMemory, none⟩
    , ⟨"ChatGptCodex", false, true, false, .default30m, none⟩
    , ⟨"ChatGptCodex", false, true, false, .extended24h, none⟩
    , ⟨"OpenAiCompatible", false, true, false, .unknown, none⟩
    , ⟨"Vllm", false, true, false, .unknown, none⟩
    , ⟨"XaiGrokOAuth", false, true, false, .unknown, none⟩
    , ⟨"OpenRouter", false, true, false, .unknown, none⟩
    , ⟨"Vllm", false, true, false, .unknown, some 900⟩
    , ⟨"ClaudeCliSubscription", true, true, false, .unknown, some 120⟩
    ]
  model := fun i =>
    effectiveTtlSeconds i.provider i.claudeSubscriber i.claudeMainThread
      i.claudeUsingOverage i.openAiRetention i.overrideSeconds

structure AnchorCompatibleInput where
  anchorPruneGen : Nat
  activePruneGen : Nat
  deriving ToJson

@[conformance_family]
def anchorCompatibleCases : Conformance.Family AnchorCompatibleInput Bool where
  inputs := [⟨0, 0⟩, ⟨0, 1⟩, ⟨2, 2⟩, ⟨2, 3⟩, ⟨3, 2⟩]
  model := fun i => anchorCompatible i.anchorPruneGen i.activePruneGen

structure EffectiveCursorInput where
  compactionCursor : Option Nat
  latestPruneCursor : Option Nat
  deriving ToJson

@[conformance_family]
def effectivePruneCursorCases : Conformance.Family EffectiveCursorInput (Option Nat) where
  inputs :=
    [ ⟨none, none⟩
    , ⟨none, some 10⟩
    , ⟨some 5, some 10⟩
    , ⟨some 10, some 10⟩
    , ⟨some 12, some 10⟩
    , ⟨some 10, none⟩
    ]
  model := fun i =>
    let chain := match i.latestPruneCursor with
      | none => []
      | some c => [⟨1, c, 0, 1, 4096, []⟩]
    effectivePruneCursor i.compactionCursor chain

/-! ### Candidate Cursor Family (including split-pair counterexample, context rows, tail protection) -/

inductive CandidateRowKindWire where
  | ordinary
  | runtimeContext
  | assistantCall
  | toolResult
  deriving DecidableEq, Repr, ToJson

structure CandidateRowWire where
  sequence : Nat
  kind : CandidateRowKindWire
  callId : Option Nat
  tokens : Nat
  deriving DecidableEq, Repr, ToJson

structure CandidateCursorInput where
  name : String
  rows : List CandidateRowWire
  compactionCursor : Option Nat
  priorPruneCursor : Option Nat
  activeRequestMinSeq : Option Nat
  keepRecentTokens : Nat
  deriving ToJson

private def toMessageRow (w : CandidateRowWire) : Transcript.MessageRow :=
  let cid := w.callId.getD 0
  let (role, kind) := match w.kind with
    | .ordinary => (Transcript.MessageRole.assistant, Transcript.MessageKind.ordinary)
    | .runtimeContext => (Transcript.MessageRole.user, Transcript.MessageKind.ordinary)
    | .assistantCall => (Transcript.MessageRole.assistant, Transcript.MessageKind.assistantToolCalls {cid})
    | .toolResult => (Transcript.MessageRole.user, Transcript.MessageKind.toolResult cid ⟨0, cid, 1⟩)
  ⟨w.sequence, 0, w.sequence, role, kind⟩

private def evalCandidateInput (i : CandidateCursorInput) : Option Nat :=
  let msgs := i.rows.map toMessageRow
  let tokMap := i.rows.map fun w => (w.sequence, w.tokens)
  let ctxSeqs := i.rows.filterMap fun w => match w.kind with | .runtimeContext => some w.sequence | _ => none
  candidatePruneCursor msgs
    (fun r => (tokMap.lookup r.sequence).getD 0)
    (fun r => ctxSeqs.contains r.sequence)
    i.compactionCursor i.priorPruneCursor i.activeRequestMinSeq i.keepRecentTokens

@[conformance_family]
def candidatePruneCursorCases : Conformance.Family CandidateCursorInput (Option Nat) where
  inputs :=
    [ -- 1. Completed request 1 (seq 1..4) + request 2 (seq 5..8), tail keeps req 2
      { name := "protects_recent_request_tail"
        rows :=
          [ ⟨1, .runtimeContext, none, 500⟩, ⟨2, .assistantCall, some 1, 500⟩, ⟨3, .toolResult, some 1, 5000⟩, ⟨4, .ordinary, none, 500⟩
          , ⟨5, .runtimeContext, none, 500⟩, ⟨6, .assistantCall, some 2, 500⟩, ⟨7, .toolResult, some 2, 5000⟩, ⟨8, .ordinary, none, 500⟩ ]
        compactionCursor := none, priorPruneCursor := none, activeRequestMinSeq := some 9, keepRecentTokens := 6000 }
    , -- 2. Split-pair counterexample: [call 7, ordinary, result 7] must NOT cut at seq 2
      { name := "rejects_ordinary_row_splitting_call_and_result"
        rows := [ ⟨1, .assistantCall, some 7, 100⟩, ⟨2, .ordinary, none, 100⟩, ⟨3, .toolResult, some 7, 5000⟩, ⟨4, .ordinary, none, 100⟩ ]
        compactionCursor := none, priorPruneCursor := none, activeRequestMinSeq := none, keepRecentTokens := 5000 }
    , -- 3. Never lands on a runtimeContext row
      { name := "skips_runtime_context_boundary"
        rows := [ ⟨1, .ordinary, none, 100⟩, ⟨2, .runtimeContext, none, 100⟩, ⟨3, .ordinary, none, 5000⟩ ]
        compactionCursor := none, priorPruneCursor := none, activeRequestMinSeq := none, keepRecentTokens := 4000 }
    , -- 4. Active request exclusion (seq >= 5 excluded even if keepRecentTokens = 0)
      { name := "excludes_active_request_rows"
        rows := [ ⟨1, .ordinary, none, 100⟩, ⟨2, .ordinary, none, 100⟩, ⟨5, .ordinary, none, 100⟩, ⟨6, .ordinary, none, 100⟩ ]
        compactionCursor := none, priorPruneCursor := none, activeRequestMinSeq := some 5, keepRecentTokens := 0 }
    , -- 5. Already pruned through seq 4 -> no advance
      { name := "no_regression_at_prior_cursor"
        rows := [ ⟨1, .ordinary, none, 100⟩, ⟨4, .ordinary, none, 100⟩, ⟨5, .ordinary, none, 8000⟩ ]
        compactionCursor := none, priorPruneCursor := some 4, activeRequestMinSeq := none, keepRecentTokens := 5000 }
    , -- 6. Whole history fits inside keepRecentTokens -> none
      { name := "entire_history_protected"
        rows := [ ⟨1, .ordinary, none, 1000⟩, ⟨2, .ordinary, none, 1000⟩ ]
        compactionCursor := none, priorPruneCursor := none, activeRequestMinSeq := none, keepRecentTokens := 20000 }
    , -- 7. Notice 3, published inside call 7, stands behind the turn: the cursor is the turn's newest row
      { name := "cursor_on_a_moved_notice_covers_the_turn_before_it"
        rows := [ ⟨1, .ordinary, none, 100⟩, ⟨2, .assistantCall, some 7, 100⟩, ⟨4, .toolResult, some 7, 100⟩, ⟨5, .ordinary, none, 100⟩, ⟨3, .ordinary, none, 100⟩, ⟨6, .ordinary, none, 5000⟩ ]
        compactionCursor := none, priorPruneCursor := none, activeRequestMinSeq := none, keepRecentTokens := 5000 }
    , -- 8. The tail holds notice 3, so no cursor may cover it: the turn before it stays too
      { name := "tail_protects_a_moved_notice"
        rows := [ ⟨1, .ordinary, none, 100⟩, ⟨2, .assistantCall, some 7, 100⟩, ⟨4, .toolResult, some 7, 100⟩, ⟨5, .ordinary, none, 100⟩, ⟨3, .ordinary, none, 100⟩, ⟨6, .ordinary, none, 100⟩ ]
        compactionCursor := none, priorPruneCursor := none, activeRequestMinSeq := none, keepRecentTokens := 200 }
    ]
  model := evalCandidateInput

/-! ### Durable `PruneEntry` Write Family (mirroring `ImmutableCompaction.lean`) -/

structure PinnedMessageWire where
  docId : Nat
  sequence : Nat
  commitCid : Nat
  deriving DecidableEq, Repr, ToJson

structure PruneFactWire where
  requestDocId : Nat
  prunedThroughSequence : Nat
  compactionGenerationLen : Nat
  messagesPruned : Nat
  bytesReclaimed : Nat
  sourceMessages : List PinnedMessageWire
  deriving DecidableEq, Repr, ToJson

structure PruneWriteInput where
  name : String
  priorEntries : List PruneFactWire
  expectedPruneGenLen : Nat
  actualCompactionGenLen : Nat
  compactionCursor : Option Nat
  activeRequestMinSeq : Option Nat
  pairSafe : Bool
  candidate : PruneFactWire
  stored : List PinnedMessageWire
  deriving ToJson

private def toPinned (w : PinnedMessageWire) : PinnedSourceMessage :=
  ⟨w.docId, w.sequence, w.commitCid⟩

private def toFact (w : PruneFactWire) : PruneFact :=
  ⟨w.requestDocId, w.prunedThroughSequence, w.compactionGenerationLen,
   w.messagesPruned, w.bytesReclaimed, w.sourceMessages.map toPinned⟩

private def storedBase : List PinnedMessageWire :=
  [⟨10, 1, 101⟩, ⟨11, 2, 102⟩, ⟨12, 3, 103⟩, ⟨13, 4, 104⟩]

private def factSeq2 : PruneFactWire :=
  ⟨100, 2, 0, 2, 4096, [⟨10, 1, 101⟩, ⟨11, 2, 102⟩]⟩

private def factSeq4 : PruneFactWire :=
  ⟨200, 4, 0, 2, 8192, [⟨12, 3, 103⟩, ⟨13, 4, 104⟩]⟩

@[conformance_family]
def pruneWriteCases : Conformance.Family PruneWriteInput WriteOutcome where
  inputs :=
    [ { name := "fresh_create", priorEntries := [], expectedPruneGenLen := 0, actualCompactionGenLen := 0,
        compactionCursor := none, activeRequestMinSeq := some 3, pairSafe := true,
        candidate := factSeq2, stored := storedBase }
    , { name := "idempotent_redelivery_after_later_generation",
        priorEntries := [factSeq2, factSeq4], expectedPruneGenLen := 0, actualCompactionGenLen := 0,
        compactionCursor := none, activeRequestMinSeq := some 5, pairSafe := true,
        candidate := factSeq2, stored := storedBase }
    , { name := "same_request_mismatched_source_version_is_conflict",
        priorEntries := [factSeq2], expectedPruneGenLen := 0, actualCompactionGenLen := 0,
        compactionCursor := none, activeRequestMinSeq := some 3, pairSafe := true,
        candidate := { factSeq2 with sourceMessages := [⟨10, 1, 101⟩, ⟨11, 2, 999⟩] }, stored := storedBase }
    , { name := "different_request_race_is_stale",
        priorEntries := [factSeq2], expectedPruneGenLen := 0, actualCompactionGenLen := 0,
        compactionCursor := none, activeRequestMinSeq := some 3, pairSafe := true,
        candidate := { factSeq2 with requestDocId := 101 }, stored := storedBase }
    , { name := "compaction_generation_race_is_stale",
        priorEntries := [], expectedPruneGenLen := 0, actualCompactionGenLen := 1,
        compactionCursor := none, activeRequestMinSeq := some 3, pairSafe := true,
        candidate := factSeq2, stored := storedBase }
    , { name := "below_reclaim_floor_refused",
        priorEntries := [], expectedPruneGenLen := 0, actualCompactionGenLen := 0,
        compactionCursor := none, activeRequestMinSeq := some 3, pairSafe := true,
        candidate := { factSeq2 with bytesReclaimed := 4095 }, stored := storedBase }
    , { name := "invalid_source_manifest_refused",
        priorEntries := [], expectedPruneGenLen := 0, actualCompactionGenLen := 0,
        compactionCursor := none, activeRequestMinSeq := some 3, pairSafe := true,
        candidate := { factSeq2 with sourceMessages := [⟨10, 1, 101⟩, ⟨11, 2, 999⟩] }, stored := storedBase }
    , { name := "active_request_overlap_is_invalid_cursor",
        priorEntries := [], expectedPruneGenLen := 0, actualCompactionGenLen := 0,
        compactionCursor := none, activeRequestMinSeq := some 2, pairSafe := true,
        candidate := factSeq2, stored := storedBase }
    , { name := "unsafe_pair_cut_is_invalid_cursor",
        priorEntries := [], expectedPruneGenLen := 0, actualCompactionGenLen := 0,
        compactionCursor := none, activeRequestMinSeq := some 3, pairSafe := false,
        candidate := factSeq2, stored := storedBase }
    ]
  model := fun i =>
    decideWrite (i.priorEntries.map toFact) i.expectedPruneGenLen i.actualCompactionGenLen
      i.compactionCursor i.activeRequestMinSeq i.pairSafe (toFact i.candidate)
      (i.stored.map toPinned)

end Conformance.PruneCursor
