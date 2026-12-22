import Proofs.Shared.Basic
import Proofs.Documents.Configuration
import Proofs.Session.Compaction.Strip
import Proofs.Session.Compaction.Prefix
import Proofs.Session.Compaction.Cursor
import Proofs.Session.Compaction.ImmutableEntry
import Proofs.Session.PromptAssembly.ClaudeCache
import Proofs.Session.PromptAssembly.RequestContext

/-!
# Sticky Tool-History Pruning Cursor & Cache-TTL Freshness

Models cross-request tool-history pruning as a single durable, forward-only
cursor (`PruneEntry`) layered directly on `Compaction.Strip.preservingSizes`,
`Compaction.Cursor`, `Compaction.ImmutableEntry`, `PromptAssembly.ClaudeCache`,
and `PromptAssembly.RequestContext`:

- **Single authority:** The durable sticky cursor is the sole preservation
  boundary. There is no separate `resume && sameRequest` override that can
  disagree with a committed cursor on park/resume.
- **Core adds only the seam:** Individual tools (native tools and host-observed
  `script` child receipts) declare whether their outputs are protected in
  history (`protectedTool : Bool`), keeping capability names out of core Lean.
- **Constant projection policy:** `minResultBytes` and tool-declared protection
  are fixed for a given binary rather than mutable per-session config snapshots,
  so `CompactionConfig` only governs *when* the cursor advances (`prune_mode`,
  `prune_cache_ttl_seconds`, and the shared `keep_recent_tokens` tail).
- **Cost asymmetry:** A false cold classification prunes and invalidates a warm
  KV prefix (9x-19x write vs read penalty); a false warm merely defers one free
  prune until the next idle gap. Unknown cache evidence, unknown retention tiers,
  and backwards clock skew therefore classify conservatively as `.warm`.
- **Write-time TTL:** Expiry is evaluated against the TTL that was active when
  the cache entry was written (`CacheEvidence.touched startedAtSec ttlSec`), so
  a mid-session tier flip (e.g. Claude subscriber entering overage) never
  misclassifies a still-warm 1h cache entry as expired after 5m.
- **Persist before send:** Any pruned projection dispatched to a provider must
  first commit its `PruneEntry` at the observed `(pruneGen, compactionGen)` so
  a crash and resume reproduces the exact dispatched prefix.
-/

namespace Compaction.PruneCursor

open Transcript (MessageRow MessageKind ToolResultKey)
open Configuration (PruningMode)
open PromptAssembly.RequestContext (HistoryReader keepsStoredContext)

/-- Tool results strictly smaller than 2 KiB are kept verbatim even behind the
sticky prune cursor: stubbing tiny outputs saves negligible tokens while risking
unnecessary re-runs. -/
def minResultBytes : Nat := 2048

/-- Minimum net measured bytes (tool-result byte savings plus dropped `<context>`
bytes) required to commit a cold-cache `PruneEntry`, avoiding durable DB churn
for trivial drops. -/
def coldMinReclaimBytes : Nat := 4096

def meetsColdReclaimFloor (netReclaimedBytes : Nat) : Bool :=
  coldMinReclaimBytes ≤ netReclaimedBytes

theorem below_cold_floor_rejected (n : Nat) (h : n < coldMinReclaimBytes) :
    meetsColdReclaimFloor n = false := by
  simp [meetsColdReclaimFloor, Nat.not_le.mpr h]

theorem at_cold_floor_accepted (n : Nat) (h : coldMinReclaimBytes ≤ n) :
    meetsColdReclaimFloor n = true := by
  simp [meetsColdReclaimFloor, h]

/-- OpenAI / compatible route retention regime.
External premise (OpenAI prompt-caching docs, 2026-12):
- Legacy in-memory models retain prefixes ~5-10m (600s upper end).
- GPT-5.6+ defaults to a 30m minimum retention (`default30m`, 1800s).
- Explicit 24h retention (`extended24h`, 86400s) only applies when confirmed sent
  or configured.
- Unknown retention defaults conservatively to 1800s (matching local/modern
  defaults) so unknown routes do not prematurely bust warm caches. -/
inductive OpenAiRetention where
  | legacyInMemory
  | default30m
  | extended24h
  | unknown
  deriving DecidableEq, Repr

/-- Default cache TTL in seconds mapped directly from Gents' provider string
vocabulary (`Runtime.CompletionParameters.cache`).
Claude routes delegate directly to `PromptAssembly.ClaudeCache.ttl`.

External premise (Gemini API caching docs, 2026-12): Google AI Ultra's implicit
cache keeps a prefix best effort with no fixed retention; from 2027-01-12
Gemini 4 models keep it at least five minutes, the only documented floor. -/
def defaultTtlSeconds
    (provider : String)
    (claudeSubscriber claudeMainThread claudeUsingOverage : Bool)
    (openAiRetention : OpenAiRetention) : Nat :=
  match provider with
  | "ClaudeCliSubscription" =>
      match PromptAssembly.ClaudeCache.ttl claudeSubscriber claudeMainThread claudeUsingOverage with
      | .oneHour => 3600
      | .fiveMinutes => 300
  | "AnthropicApiKey" | "AnthropicCompatible" | "ClaudeBedrock" | "ClaudeVertex" | "ClaudeFoundry"
  | "ClaudeAnthropicAws" | "ClaudeMantle" | "ClaudeGoogleCloud" | "ClaudeGateway" =>
      300
  | "ChatGptCodex" | "OpenAiCompatible" =>
      match openAiRetention with
      | .legacyInMemory => 600
      | .default30m => 1800
      | .extended24h => 86400
      | .unknown => 1800
  | "Vllm" => 1800
  | "XaiGrokOAuth" | "OpenRouter" | "GoogleAiUltra" => 300
  | _ => 1800

/-- Effective write-time TTL in seconds. `override` is validated strictly
positive at document publication (`Configuration.validPruneCacheTtlSeconds`). -/
def effectiveTtlSeconds
    (provider : String)
    (claudeSubscriber claudeMainThread claudeUsingOverage : Bool)
    (openAiRetention : OpenAiRetention)
    (override : Option Nat) : Nat :=
  override.getD (defaultTtlSeconds provider claudeSubscriber claudeMainThread
    claudeUsingOverage openAiRetention)

theorem default_ttl_positive (provider : String) (s m o : Bool) (r : OpenAiRetention) :
    0 < defaultTtlSeconds provider s m o r := by
  unfold defaultTtlSeconds
  split <;> first | (cases s <;> cases m <;> cases o <;> decide) | (cases r <;> decide)

theorem effective_ttl_positive (provider : String) (s m o : Bool) (r : OpenAiRetention)
    (override : Option Nat)
    (hValid : Configuration.validPruneCacheTtlSeconds override = true) :
    0 < effectiveTtlSeconds provider s m o r override := by
  cases override with
  | none => exact default_ttl_positive provider s m o r
  | some secs =>
      simpa [effectiveTtlSeconds, Configuration.validPruneCacheTtlSeconds] using hValid

/-- Per-session durable observation of the newest provider-reached `InferenceCall`
for this `(node_did, session_id, agent_did, model_name, backend_id)` tuple
(`started_at.is_some()`).
- `unknown`: storage query failed or evidence is indeterminate; treated
  conservatively as `.warm` so transient errors never bust a live cache.
- `noPriorTouch`: no prior call reached this provider route in this session.
- `touched startedAtSec writeTtlSec`: newest provider-reached call started at
  `startedAtSec` under write-time cache TTL `writeTtlSec`. -/
inductive CacheEvidence where
  | unknown
  | noPriorTouch
  | touched (startedAtSec writeTtlSec : Nat)
  deriving DecidableEq, Repr

inductive CacheTemperature where
  | warm
  | cold
  deriving DecidableEq, Repr

def classifyCache (evidence : CacheEvidence) (nowSec : Nat) : CacheTemperature :=
  match evidence with
  | .unknown => .warm
  | .noPriorTouch => .cold
  | .touched startedAtSec writeTtlSec =>
      if startedAtSec + writeTtlSec ≤ nowSec then .cold else .warm

theorem unknown_evidence_is_warm (nowSec : Nat) :
    classifyCache .unknown nowSec = .warm := rfl

theorem no_prior_touch_is_cold (nowSec : Nat) :
    classifyCache .noPriorTouch nowSec = .cold := rfl

theorem clock_skew_backwards_is_warm (startedAtSec writeTtlSec nowSec : Nat)
    (hSkew : nowSec < startedAtSec) :
    classifyCache (.touched startedAtSec writeTtlSec) nowSec = .warm := by
  have hnot : ¬ (startedAtSec + writeTtlSec ≤ nowSec) := by omega
  simp [classifyCache, hnot]

theorem ttl_expired_is_cold (startedAtSec writeTtlSec nowSec : Nat)
    (hExp : startedAtSec + writeTtlSec ≤ nowSec) :
    classifyCache (.touched startedAtSec writeTtlSec) nowSec = .cold := by
  simp [classifyCache, hExp]

/-- Finite-domain decision owner (`@[conformance_function]`, exported to TLA+):
whether Turn-0 request entry should advance the sticky prune cursor. -/
def shouldAdvancePruneCursor
    (mode : PruningMode)
    (resumeSameRequest cacheCold meetsReclaimFloor hasCandidate : Bool) : Bool :=
  if resumeSameRequest || !hasCandidate || !meetsReclaimFloor then false
  else match mode with
  | .off => false
  | .cacheTtl => cacheCold

theorem off_never_advances (r c m h : Bool) :
    shouldAdvancePruneCursor .off r c m h = false := by
  cases r <;> cases h <;> cases m <;> rfl

theorem resume_never_advances (mode : PruningMode) (c m h : Bool) :
    shouldAdvancePruneCursor mode true c m h = false := rfl

theorem warm_never_advances (mode : PruningMode) (r m h : Bool) :
    shouldAdvancePruneCursor mode r false m h = false := by
  cases mode <;> cases r <;> cases h <;> cases m <;> rfl

/-- Finite-domain per-result preservation gate (`@[conformance_function]`, 8 cases):
returns `true` iff a tool result must stay verbatim rather than be stubbed.
`protectedTool` is declared by the tool seam (native tool or host-observed
`script` child receipt). There is no separate resume override. -/
def preserveResultGate (coveredByPruneCursor protectedTool belowMinBytes : Bool) : Bool :=
  !coveredByPruneCursor || protectedTool || belowMinBytes

def preserveResult (pruneCursor : Option Nat) (rowSeq : Nat) (protectedTool : Bool)
    (originalBytes : Nat) : Bool :=
  let covered := pruneCursor.any (rowSeq ≤ ·)
  preserveResultGate covered protectedTool (decide (originalBytes < minResultBytes))

theorem uncovered_result_is_preserved (protectedTool belowMin : Bool) :
    preserveResultGate false protectedTool belowMin = true := rfl

theorem protected_tool_is_preserved (covered belowMin : Bool) :
    preserveResultGate covered true belowMin = true := by
  simp [preserveResultGate]

theorem small_result_is_preserved (covered protectedTool : Bool) :
    preserveResultGate covered protectedTool true = true := by
  simp [preserveResultGate]

theorem covered_large_ordinary_result_is_prunable :
    preserveResultGate true false false = false := rfl

/-- Per-result canonical metadata (no duplicated byte count: raw bytes come
solely from `rawSizes`). -/
structure ResultMeta where
  sequence : Nat
  protectedTool : Bool
  deriving DecidableEq, Repr

/-- Compiles the sticky pruning policy directly into `Compaction.Strip.preservingSizes`,
reading `originalBytes` solely from `rawSizes` so there is one source of truth. -/
def pruneSizes (pruneCursor : Option Nat) (metaOf : ToolResultKey → ResultMeta)
    (rawSizes : ResultSizes) : ResultSizes :=
  preservingSizes (fun key =>
    let m := metaOf key
    preserveResult pruneCursor m.sequence m.protectedTool (rawSizes key).originalBytes) rawSizes

theorem pruneSizes_preserves_after_cursor (c : Nat) (metaOf : ToolResultKey → ResultMeta)
    (rawSizes : ResultSizes) {key : ToolResultKey} (hAfter : c < (metaOf key).sequence) :
    stripKey (pruneSizes (some c) metaOf rawSizes) key = key := by
  apply stripKey_preservingSizes_of_preserved
  have hnot : ¬ ((metaOf key).sequence ≤ c) := Nat.not_le.mpr hAfter
  simp [preserveResult, preserveResultGate, Option.any, hnot]

/-! ### Tail-Protected, Pair-Closed Candidate Cursor Selection -/

private def rawTailWalkRev (totalLen : Nat) (rowTokens : MessageRow → Nat)
    (keepRecentTokens : Nat) : List MessageRow → Nat → Nat → Nat
  | [], _, kept => totalLen - kept
  | r :: rest, acc, kept =>
      let nextAcc := acc + rowTokens r
      let nextKept := kept + 1
      if keepRecentTokens ≤ nextAcc then totalLen - nextKept
      else rawTailWalkRev totalLen rowTokens keepRecentTokens rest nextAcc nextKept

private theorem rawTailWalkRev_le (totalLen : Nat) (rowTokens : MessageRow → Nat)
    (keepRecentTokens : Nat) (rev : List MessageRow) (acc kept : Nat) :
    rawTailWalkRev totalLen rowTokens keepRecentTokens rev acc kept ≤ totalLen := by
  induction rev generalizing acc kept with
  | nil => exact Nat.sub_le _ _
  | cons r rest ih =>
      unfold rawTailWalkRev
      dsimp only
      split
      · exact Nat.sub_le _ _
      · exact ih _ _

/-- Walks `rows` from the end and returns the number of leading rows strictly
before the protected tail of at least `keepRecentTokens` tokens (shared with
`CompactionConfig.keep_recent_tokens`). -/
def rawTailCutLength (rows : List MessageRow) (rowTokens : MessageRow → Nat)
    (keepRecentTokens : Nat) : Nat :=
  if keepRecentTokens == 0 then rows.length
  else rawTailWalkRev rows.length rowTokens keepRecentTokens rows.reverse 0 0

theorem rawTailCutLength_le_length (rows : List MessageRow) (rowTokens : MessageRow → Nat)
    (keepRecentTokens : Nat) :
    rawTailCutLength rows rowTokens keepRecentTokens ≤ rows.length := by
  unfold rawTailCutLength
  split
  · exact Nat.le_refl _
  · exact rawTailWalkRev_le rows.length rowTokens keepRecentTokens rows.reverse 0 0

/-- True iff no tool call announced in `prefixRows` has a matching tool result
in `suffixRows`. Unlike `pendingAfter ∅ prefixRows = ∅` alone (which resets at
any `.ordinary` row), this catches non-standard `[call, ordinary, result]`
interleavings so a cursor never splits a call from its result. -/
def noSplitToolCalls (prefixRows suffixRows : List MessageRow) : Bool :=
  decide ((PromptAssembly.callsIn prefixRows ∩ PromptAssembly.resolvedIn suffixRows) = ∅)

/-- Whether splitting `eligible` at prefix length `k` yields a valid, pair-closed,
non-context turn boundary strictly past `compactionCursor` and `priorPruneCursor`
and strictly before `activeRequestMinSeq` (which excludes both the active request
and any failed retry parent's published rows). -/
def validCandidateSplit
    (eligible : List MessageRow) (k : Nat)
    (isRuntimeContext : MessageRow → Bool)
    (compactionCursor priorPruneCursor activeRequestMinSeq : Option Nat) : Bool :=
  let prefixRows := eligible.take k
  let suffixRows := eligible.drop k
  match prefixRows.getLast? with
  | none => false
  | some last =>
      PromptView.endsAtTurnBoundary prefixRows &&
        !isRuntimeContext last &&
        decide (pendingAfter ∅ prefixRows = ∅) &&
        noSplitToolCalls prefixRows suffixRows &&
        compactionCursor.all (· < last.sequence) &&
        priorPruneCursor.all (· < last.sequence) &&
        activeRequestMinSeq.all (last.sequence < ·)

def findCandidateCursor
    (eligible : List MessageRow)
    (isRuntimeContext : MessageRow → Bool)
    (compactionCursor priorPruneCursor activeRequestMinSeq : Option Nat) :
    Nat → Option Nat
  | 0 => none
  | k + 1 =>
      if validCandidateSplit eligible (k + 1) isRuntimeContext compactionCursor
          priorPruneCursor activeRequestMinSeq then
        (eligible.take (k + 1)).getLast?.map (·.sequence)
      else
        findCandidateCursor eligible isRuntimeContext compactionCursor
          priorPruneCursor activeRequestMinSeq k

def candidatePruneCursor
    (msgs : List MessageRow)
    (rowTokens : MessageRow → Nat)
    (isRuntimeContext : MessageRow → Bool)
    (compactionCursor priorPruneCursor activeRequestMinSeq : Option Nat)
    (keepRecentTokens : Nat) : Option Nat :=
  let eligible := msgs.filter fun r => activeRequestMinSeq.all (r.sequence < ·)
  let rawCut := rawTailCutLength eligible rowTokens keepRecentTokens
  findCandidateCursor eligible isRuntimeContext compactionCursor
    priorPruneCursor activeRequestMinSeq rawCut

private theorem findCandidateCursor_spec
    (eligible : List MessageRow) (isRuntimeContext : MessageRow → Bool)
    (compactionCursor priorPruneCursor activeRequestMinSeq : Option Nat)
    (limit c : Nat)
    (h : findCandidateCursor eligible isRuntimeContext compactionCursor priorPruneCursor
          activeRequestMinSeq limit = some c) :
    ∃ k, k ≤ limit ∧
      validCandidateSplit eligible k isRuntimeContext compactionCursor
        priorPruneCursor activeRequestMinSeq = true ∧
      (eligible.take k).getLast?.map (·.sequence) = some c := by
  induction limit with
  | zero => simp [findCandidateCursor] at h
  | succ k ih =>
      unfold findCandidateCursor at h
      split at h
      · rename_i hval
        exact ⟨k + 1, Nat.le_refl _, hval, h⟩
      · obtain ⟨k', hk', hval, hlast⟩ := ih h
        exact ⟨k', Nat.le_trans hk' (Nat.le_succ k), hval, hlast⟩

theorem candidatePruneCursor_properties
    (msgs : List MessageRow) (rowTokens : MessageRow → Nat)
    (isRuntimeContext : MessageRow → Bool)
    (compactionCursor priorPruneCursor activeRequestMinSeq : Option Nat)
    (keepRecentTokens c : Nat)
    (h : candidatePruneCursor msgs rowTokens isRuntimeContext compactionCursor
          priorPruneCursor activeRequestMinSeq keepRecentTokens = some c) :
    let eligible := msgs.filter fun r => activeRequestMinSeq.all (r.sequence < ·)
    let rawCut := rawTailCutLength eligible rowTokens keepRecentTokens
    ∃ k, k ≤ rawCut ∧
      let p := eligible.take k
      let s := eligible.drop k
      PromptView.endsAtTurnBoundary p = true ∧
      pendingAfter ∅ p = ∅ ∧
      noSplitToolCalls p s = true ∧
      compactionCursor.all (· < c) = true ∧
      priorPruneCursor.all (· < c) = true ∧
      activeRequestMinSeq.all (c < ·) = true ∧
      Compaction.Cursor.namesStoredMessage (msgs.map (·.sequence)) c = true ∧
      p.getLast?.map (·.sequence) = some c := by
  unfold candidatePruneCursor at h
  dsimp only at h ⊢
  obtain ⟨k, hk, hval, hlast⟩ := findCandidateCursor_spec
    (msgs.filter fun r => activeRequestMinSeq.all (r.sequence < ·))
    isRuntimeContext compactionCursor priorPruneCursor activeRequestMinSeq
    (rawTailCutLength (msgs.filter fun r => activeRequestMinSeq.all (r.sequence < ·))
      rowTokens keepRecentTokens) c h
  set eligible := msgs.filter fun r => activeRequestMinSeq.all (r.sequence < ·)
  cases hget : (eligible.take k).getLast? with
  | none => simp [validCandidateSplit, hget] at hval
  | some last =>
      rw [hget] at hlast
      simp only [Option.map_some', Option.some.injEq] at hlast
      subst hlast
      simp only [validCandidateSplit, hget, Bool.and_eq_true, decide_eq_true_eq] at hval
      have hmemP : last ∈ eligible.take k := List.mem_of_getLast? hget
      have hmemElig : last ∈ eligible := List.mem_of_mem_take hmemP
      have hmemMsgs : last ∈ msgs := (List.mem_filter.mp hmemElig).1
      have hnamed : Compaction.Cursor.namesStoredMessage (msgs.map (·.sequence)) last.sequence = true := by
        rw [Compaction.Cursor.namesStoredMessage_iff]
        exact List.mem_map.mpr ⟨last, hmemMsgs, rfl⟩
      exact ⟨k, hk, hval.1.1.1.1.1.1, hval.1.1.1.1.2, hval.1.1.1.2, hval.1.1.2, hval.1.2,
        hval.2, hnamed, by simp [hget]⟩

theorem candidatePruneCursor_protects_tail
    (msgs : List MessageRow) (rowTokens : MessageRow → Nat)
    (isRuntimeContext : MessageRow → Bool)
    (compactionCursor priorPruneCursor activeRequestMinSeq : Option Nat)
    (keepRecentTokens c : Nat)
    (hInc : ∀ i j, (hi : i < msgs.length) → (hj : j < msgs.length) → i < j →
      msgs[i].sequence < msgs[j].sequence)
    (h : candidatePruneCursor msgs rowTokens isRuntimeContext compactionCursor
          priorPruneCursor activeRequestMinSeq keepRecentTokens = some c) :
    let eligible := msgs.filter fun r => activeRequestMinSeq.all (r.sequence < ·)
    let rawCut := rawTailCutLength eligible rowTokens keepRecentTokens
    ∀ r ∈ eligible.drop rawCut, c < r.sequence := by
  dsimp only
  obtain ⟨k, hk, _, _, _, _, _, _, _, hlast⟩ :=
    candidatePruneCursor_properties msgs rowTokens isRuntimeContext compactionCursor
      priorPruneCursor activeRequestMinSeq keepRecentTokens c h
  set eligible := msgs.filter fun r => activeRequestMinSeq.all (r.sequence < ·)
  set rawCut := rawTailCutLength eligible rowTokens keepRecentTokens
  have hEligInc : ∀ i j, (hi : i < eligible.length) → (hj : j < eligible.length) → i < j →
      eligible[i].sequence < eligible[j].sequence := by
    have hSub : eligible.Sublist msgs := List.filter_sublist msgs
    have hPair : msgs.Pairwise (fun a b => a.sequence < b.sequence) :=
      List.pairwise_iff_getElem.mpr fun i j hi hj hij => hInc i j hi hj hij
    have hEligPair : eligible.Pairwise (fun a b => a.sequence < b.sequence) :=
      hPair.sublist hSub
    exact List.pairwise_iff_getElem.mp hEligPair
  intro r hr
  obtain ⟨idx, hidx, hrEq⟩ := List.getElem_of_mem hr
  rw [List.length_drop] at hidx
  have hTailIdx : rawCut + idx < eligible.length := by omega
  have hrAt : eligible[rawCut + idx] = r := by
    simpa [List.getElem_drop] using hrEq
  cases htake : (eligible.take k).getLast? with
  | none =>
      have hlast' : (eligible.take k).getLast?.map (·.sequence) = some c := hlast
      rw [htake] at hlast'
      simp at hlast'
  | some last =>
      have hlast' : (eligible.take k).getLast?.map (·.sequence) = some c := hlast
      rw [htake] at hlast'
      simp only [Option.map_some', Option.some.injEq] at hlast'
      subst hlast'
      obtain ⟨init, hInitEq⟩ := List.getLast?_eq_some_iff.mp htake
      have hLenEq : (eligible.take k).length = init.length + 1 := by
        rw [hInitEq]; simp
      have hLeK : (eligible.take k).length ≤ k := List.length_take_le k eligible
      have hLeElig : (eligible.take k).length ≤ eligible.length := List.length_take_le' k eligible
      have hLastIdx : init.length < eligible.length := by omega
      have hLastInTake : (eligible.take k)[init.length]'(by omega) = last := by
        simp [hInitEq]
      have hLastEq : eligible[init.length] = last := by
        simpa [List.getElem_take] using hLastInTake
      have hLtIdx : init.length < rawCut + idx := by omega
      have hSeqLt := hEligInc init.length (rawCut + idx) hLastIdx hTailIdx hLtIdx
      rw [hLastEq, hrAt] at hSeqLt
      exact hSeqLt

/-! ### Durable `PruneEntry` CAS & Idempotence (reusing `ImmutableEntry`) -/

/-- Complete immutable payload of one session `PruneEntry` fact.
Sequence index is derived as `expectedGenerationLen + 1`. -/
structure PruneFact where
  requestDocId : Nat
  prunedThroughSequence : Nat
  compactionGenerationLen : Nat
  messagesPruned : Nat
  bytesReclaimed : Nat
  sourceMessages : List ImmutableEntry.PinnedSourceMessage
  deriving DecidableEq, Repr

inductive WriteOutcome where
  | create
  | idempotentReplay
  | staleGeneration
  | integrityConflict
  | invalidCursor
  | invalidSourceVersions
  | belowReclaimFloor
  deriving DecidableEq, Repr

/-- Reachable comparison between a candidate write and any existing `PruneEntry`
already committed at `expectedPruneGenLen`. Eliminates impossible combinations
such as `(payloadEqual = true, sameRequest = false)`. -/
inductive ExistingMatch where
  | absent
  | differentRequest
  | sameRequestDifferentPayload
  | exactMatch
  deriving DecidableEq, Repr

/-- Finite-domain CAS decision (`@[conformance_function]`, exported to TLA+).
Every input tuple is reachable by a real writer. -/
def decidePruneWriteFinite
    (pruneTipMatches compactionTipMatches cursorValid sourceManifestValid
     reclaimMeetsFloor : Bool)
    (existing : ExistingMatch) : WriteOutcome :=
  if pruneTipMatches then
    if !compactionTipMatches then .staleGeneration
    else if !cursorValid then .invalidCursor
    else if !reclaimMeetsFloor then .belowReclaimFloor
    else if !sourceManifestValid then .invalidSourceVersions
    else .create
  else
    match existing with
    | .exactMatch => .idempotentReplay
    | .sameRequestDifferentPayload => .integrityConflict
    | .differentRequest | .absent => .staleGeneration

/-- Create-only idempotency and CAS decision for `PruneEntry`, delegating its
case split to `decidePruneWriteFinite` and reusing
`Compaction.ImmutableEntry.validSourceManifest` for pinned source versions. -/
def decideWrite
    (chain : List PruneFact)
    (expectedPruneGenLen actualCompactionGenLen : Nat)
    (compactionCursor activeRequestMinSeq : Option Nat)
    (pairSafe : Bool)
    (candidate : PruneFact)
    (stored : List ImmutableEntry.PinnedSourceMessage) : WriteOutcome :=
  let priorPrune := chain.getLast?.map (·.prunedThroughSequence)
  let effectivePrior :=
    match compactionCursor, priorPrune with
    | some cc, some pp => some (max cc pp)
    | some cc, none => some cc
    | none, some pp => some pp
    | none, none => none
  let pruneTipMatches := expectedPruneGenLen == chain.length
  let compactionTipMatches := candidate.compactionGenerationLen == actualCompactionGenLen
  let cursorValid :=
    effectivePrior.all (· < candidate.prunedThroughSequence) &&
      activeRequestMinSeq.all (candidate.prunedThroughSequence < ·) &&
      pairSafe &&
      Compaction.Cursor.namesStoredMessage (stored.map (·.sequence)) candidate.prunedThroughSequence
  let reclaimMeetsFloor := meetsColdReclaimFloor candidate.bytesReclaimed
  let sourceManifestValid :=
    ImmutableEntry.validSourceManifest effectivePrior candidate.prunedThroughSequence
      stored candidate.sourceMessages
  let existing :=
    match chain[expectedPruneGenLen]? with
    | none => ExistingMatch.absent
    | some persisted =>
        if persisted == candidate then ExistingMatch.exactMatch
        else if persisted.requestDocId == candidate.requestDocId then
          ExistingMatch.sameRequestDifferentPayload
        else ExistingMatch.differentRequest
  decidePruneWriteFinite pruneTipMatches compactionTipMatches cursorValid
    sourceManifestValid reclaimMeetsFloor existing

theorem exact_redelivery_is_idempotent
    (chain : List PruneFact) (expectedPruneGenLen actualCompactionGenLen : Nat)
    (compactionCursor activeRequestMinSeq : Option Nat) (pairSafe : Bool)
    (persisted : PruneFact) (stored : List ImmutableEntry.PinnedSourceMessage)
    (hbound : chain[expectedPruneGenLen]? = some persisted) :
    decideWrite chain expectedPruneGenLen actualCompactionGenLen compactionCursor
      activeRequestMinSeq pairSafe persisted stored = .idempotentReplay := by
  have hlt : expectedPruneGenLen < chain.length := by
    match Nat.lt_or_ge expectedPruneGenLen chain.length with
    | Or.inl h => exact h
    | Or.inr h => rw [List.getElem?_eq_none h] at hbound; contradiction
  have hne : (expectedPruneGenLen == chain.length) = false := by
    simp [Nat.ne_of_lt hlt]
  simp [decideWrite, hbound, hne, decidePruneWriteFinite]

theorem compaction_race_is_stale_generation
    (chain : List PruneFact) (actualCompactionGenLen : Nat)
    (compactionCursor activeRequestMinSeq : Option Nat) (pairSafe : Bool)
    (candidate : PruneFact) (stored : List ImmutableEntry.PinnedSourceMessage)
    (hNe : candidate.compactionGenerationLen ≠ actualCompactionGenLen) :
    decideWrite chain chain.length actualCompactionGenLen compactionCursor
      activeRequestMinSeq pairSafe candidate stored = .staleGeneration := by
  have hNone : chain[chain.length]? = none := List.getElem?_eq_none (Nat.le_refl _)
  have hNeBool : (candidate.compactionGenerationLen == actualCompactionGenLen) = false := by
    simp [beq_eq_false_iff_ne, hNe]
  simp [decideWrite, hNone, hNeBool, decidePruneWriteFinite]

theorem zero_reclaim_is_refused
    (chain : List PruneFact) (actualCompactionGenLen : Nat)
    (compactionCursor activeRequestMinSeq : Option Nat) (pairSafe : Bool)
    (candidate : PruneFact) (stored : List ImmutableEntry.PinnedSourceMessage)
    (hComp : candidate.compactionGenerationLen = actualCompactionGenLen)
    (hZero : candidate.bytesReclaimed = 0) :
    decideWrite chain chain.length actualCompactionGenLen compactionCursor
      activeRequestMinSeq pairSafe candidate stored ≠ .create := by
  have hNone : chain[chain.length]? = none := List.getElem?_eq_none (Nat.le_refl _)
  have hFloor : meetsColdReclaimFloor candidate.bytesReclaimed = false := by
    rw [hZero]; decide
  unfold decideWrite
  simp only [hNone, beq_self_eq_true, hComp, hFloor, decidePruneWriteFinite,
    Bool.not_true, Bool.false_eq_true, ↓reduceIte, Bool.not_false]
  split <;> (split <;> simp)

/-- Active sticky prune cursor after accounting for any newer `CompactionEntry`
over a validated monotonic `chain`. -/
def effectivePruneCursor (compactionCursor : Option Nat) (chain : List PruneFact) :
    Option Nat :=
  match chain.getLast? with
  | none => none
  | some latest =>
      if compactionCursor.all (· < latest.prunedThroughSequence) then
        some latest.prunedThroughSequence
      else none

theorem compaction_subsumes_prune_cursor (cc : Nat) (chain : List PruneFact)
    (latest : PruneFact) (hLast : chain.getLast? = some latest)
    (hSub : latest.prunedThroughSequence ≤ cc) :
    effectivePruneCursor (some cc) chain = none := by
  have hnot : decide (cc < latest.prunedThroughSequence) = false := by
    simp [Nat.not_lt.mpr hSub]
  simp [effectivePruneCursor, hLast, Option.all, hnot]

/-- Calibration anchor reuse requires the active prune generation to match the
prune generation in effect when the anchored call was dispatched. -/
def anchorCompatible (anchorPruneGen activePruneGen : Nat) : Bool :=
  anchorPruneGen == activePruneGen

theorem prune_commit_invalidates_prior_anchor (g : Nat) :
    anchorCompatible g (g + 1) = false := by
  simp [anchorCompatible]

theorem unchanged_prune_gen_keeps_anchor (g : Nat) :
    anchorCompatible g g = true := by
  simp [anchorCompatible]

/-! ### Persist-Before-Send Contract -/

def dispatchAuthorized (compactionCursor : Option Nat) (chain : List PruneFact)
    (dispatchedPruneCursor : Option Nat) : Prop :=
  dispatchedPruneCursor = effectivePruneCursor compactionCursor chain

/-! ### Cross-Request Canonical History Projection Prefix Stability -/

def filterStoredContext (reader : HistoryReader) (pruneCursor : Option Nat)
    (isRuntimeContext : MessageRow → Bool) (isCurrentRequest : MessageRow → Bool)
    (msgs : List MessageRow) : List MessageRow :=
  msgs.filter fun row =>
    !isRuntimeContext row ||
      keepsStoredContext reader (isCurrentRequest row) (pruneCursor.any (row.sequence ≤ ·))

def projectCanonicalHistory
    (pruneCursor : Option Nat)
    (isRuntimeContext : MessageRow → Bool)
    (isCurrentRequest : MessageRow → Bool)
    (metaOf : ToolResultKey → ResultMeta)
    (rawSizes : ResultSizes)
    (msgs : List MessageRow) : List MessageRow :=
  providerViewTurn (pruneSizes pruneCursor metaOf rawSizes)
    (filterStoredContext .dispatch pruneCursor isRuntimeContext isCurrentRequest msgs)

/-- Cross-request canonical history projection is prefix-preserving while the
sticky prune cursor is fixed: even when request `N`'s rows transition from
current (`cur1 row = true`) to prior (`cur2 row = false`) on request `N+1`,
as long as every runtime `<context>` row where `cur1` and `cur2` differ lies
strictly past `pruneCursor` (true because request `N`'s rows were never covered
by `pruneCursor`), request `N+1`'s projected history extends request `N`'s
projected history as an exact prefix.

Wire-level prefix equality additionally requires unchanged static system prompt,
ordered tool definitions, model/route, replay evidence, and rendering options
(validated end-to-end via rendered-request capture tests). -/
theorem history_projection_extends_across_requests_while_cursor_fixed
    (pruneCursor : Option Nat)
    (isRuntimeContext cur1 cur2 : MessageRow → Bool)
    (metaOf : ToolResultKey → ResultMeta)
    (rawSizes : ResultSizes)
    (msgs1 suffix : List MessageRow)
    (boundary : MessageRow)
    (hBoundaryKind : boundary.kind = .ordinary)
    (hBoundaryNotCtx : isRuntimeContext boundary = false)
    (hUncoveredFlip : ∀ row ∈ msgs1,
      isRuntimeContext row = true → cur1 row ≠ cur2 row →
        pruneCursor.any (row.sequence ≤ ·) = false) :
    projectCanonicalHistory pruneCursor isRuntimeContext cur2 metaOf rawSizes
        ((msgs1 ++ [boundary]) ++ suffix) =
      projectCanonicalHistory pruneCursor isRuntimeContext cur1 metaOf rawSizes
          (msgs1 ++ [boundary]) ++
        providerViewTurn (pruneSizes pruneCursor metaOf rawSizes)
          (filterStoredContext .dispatch pruneCursor isRuntimeContext cur2 suffix) := by
  dsimp only [projectCanonicalHistory, providerViewTurn, filterStoredContext]
  set sizes := pruneSizes pruneCursor metaOf rawSizes
  set keep1 : MessageRow → Bool := fun row =>
    !isRuntimeContext row ||
      keepsStoredContext .dispatch (cur1 row) (pruneCursor.any (row.sequence ≤ ·))
  set keep2 : MessageRow → Bool := fun row =>
    !isRuntimeContext row ||
      keepsStoredContext .dispatch (cur2 row) (pruneCursor.any (row.sequence ≤ ·))
  have hFilterEq : msgs1.filter keep2 = msgs1.filter keep1 := by
    apply List.filter_congr
    intro row hmem
    by_cases hCtx : isRuntimeContext row = true
    · by_cases hCur : cur1 row = cur2 row
      · simp [keep1, keep2, hCtx, hCur]
      · have hUncov := hUncoveredFlip row hmem hCtx hCur
        simp [keep1, keep2, hCtx, hUncov, keepsStoredContext]
    · have hCtxFalse : isRuntimeContext row = false := by
        cases h : isRuntimeContext row
        · rfl
        · exact absurd h hCtx
      simp [keep1, keep2, hCtxFalse]
  have hKeep1Boundary : keep1 boundary = true := by simp [keep1, hBoundaryNotCtx]
  have hKeep2Boundary : keep2 boundary = true := by simp [keep2, hBoundaryNotCtx]
  have hFilter1 : ((msgs1 ++ [boundary]) ++ suffix).filter keep2 =
      msgs1.filter keep1 ++ boundary :: suffix.filter keep2 := by
    simp [List.filter_append, hKeep2Boundary, hFilterEq]
  have hFilter2 : (msgs1 ++ [boundary]).filter keep1 =
      msgs1.filter keep1 ++ [boundary] := by
    simp [List.filter_append, hKeep1Boundary]
  rw [hFilter1, hFilter2]
  have hStripBoundary : stripRow sizes boundary = boundary := by
    cases boundary with
    | mk mid sid seq role kind =>
        simp only at hBoundaryKind
        subst hBoundaryKind
        rfl
  rw [strip_append, strip_cons, hStripBoundary,
      strip_append, strip_cons, strip_nil, hStripBoundary]
  rw [sanitizeTurn_append_new_turn (strip sizes (msgs1.filter keep1))
        (strip sizes (suffix.filter keep2)) boundary hBoundaryKind]
  have hNil : PromptAssembly.sanitizeTurn [] = [] := by
    simp [PromptAssembly.sanitizeTurn, PromptAssembly.dropUnpairedCallsTurn,
      PromptAssembly.dropOrphanedResults, PromptAssembly.dropOrphanedFrom_nil,
      PromptAssembly.filterCallsByTurn]
  have hClosed : PromptAssembly.sanitizeTurn (strip sizes (msgs1.filter keep1) ++ [boundary]) =
      PromptAssembly.sanitizeTurn (strip sizes (msgs1.filter keep1)) ++ [boundary] := by
    simpa [hNil] using
      sanitizeTurn_append_new_turn (strip sizes (msgs1.filter keep1)) [] boundary hBoundaryKind
  rw [hClosed]
  simp [List.append_assoc]

end Compaction.PruneCursor
