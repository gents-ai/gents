import Proofs.Session.Compaction.Summarize
import Proofs.Session.Compaction.Prefix

namespace Compaction

open Transcript (MessageRow StrictlyIncreasingMessages)

theorem stubFloor_cases :
    stubEligible 10 11 = false ∧ stubEligible 10 10 = false ∧
      stubEligible 11 10 = true := by decide

/-! ## Measured fixture sizes

Byte sizes the Rust reducer measures for the conformance fixtures: a fixture
tool result's payload is `originalBytes` bytes, and its stub names the call's
tool and path, the call id and that byte count. The replay asserts the real
measurements equal these inputs, so they are inputs, not expectations. -/

/-- A large output: its stub is smaller. -/
def largeOutput : StubSizes := ⟨4096, 158, false⟩
/-- A tiny output: its stub would be larger. -/
def tinyOutput : StubSizes := ⟨2, 155, false⟩
/-- An output exactly the size of its stub. -/
def stubSizedOutput : StubSizes := ⟨157, 157, false⟩
/-- An output one byte larger than its stub. -/
def oneOverStubOutput : StubSizes := ⟨158, 157, false⟩
/-- A large output whose call is unknown (an orphaned result). -/
def largeOrphanOutput : StubSizes := ⟨4096, 131, false⟩
/-- Text a tool wrote in a stub's shape, claiming 1 byte: the rebuilt stub is
smaller, so it is replaced, but it is never reported. -/
def spoofedStubOutput : StubSizes := ⟨600, 155, true⟩

def resultKeys (msgs : List MessageRow) : List Transcript.ToolResultKey :=
  msgs.filterMap fun row => row.kind.toolResultKey?

def uniformSizes (sizes : StubSizes) (msgs : List MessageRow) :
    List (Transcript.ToolResultKey × StubSizes) :=
  (resultKeys msgs).map fun key => (key, sizes)

def fixtureCallSymbol : Nat := PromptView.providerCallSymbol "1" none
def fixtureSecondCallSymbol : Nat := PromptView.providerCallSymbol "2" none

def fixtureNativeCallKey (symbol : Nat) : String :=
  if symbol == fixtureCallSymbol then "1"
  else if symbol == fixtureSecondCallSymbol then "2" else s!"unmapped-{symbol}"









def caseFixture : Nat → List Transcript.MessageRow
  | 1 => [⟨0, 0, 0, .user, .toolResult fixtureCallSymbol ⟨0, 0, 37⟩⟩]
  | 2 => [⟨0, 0, 0, .assistant, .assistantToolCalls {fixtureCallSymbol}⟩,
          ⟨1, 0, 1, .user, .toolResult fixtureCallSymbol ⟨0, 1, 37⟩⟩]
  | 3 => [⟨0, 0, 0, .user, .ordinary⟩,
          ⟨1, 0, 1, .assistant, .assistantToolCalls {fixtureCallSymbol}⟩,
          ⟨2, 0, 2, .user, .toolResult fixtureCallSymbol ⟨0, 2, 37⟩⟩]
  | 4 => [⟨0, 0, 0, .user, .ordinary⟩,
          ⟨1, 0, 1, .assistant, .assistantToolCalls {fixtureCallSymbol}⟩,
          ⟨2, 0, 2, .user, .toolResult fixtureCallSymbol ⟨0, 2, 37⟩⟩,
          ⟨3, 0, 3, .assistant, .ordinary⟩]
  -- A finished round followed by an authored message.
  | 5 => [⟨0, 0, 0, .user, .ordinary⟩,
          ⟨1, 0, 1, .assistant, .assistantToolCalls {fixtureCallSymbol}⟩,
          ⟨2, 0, 2, .user, .toolResult fixtureCallSymbol ⟨0, 2, 37⟩⟩,
          ⟨3, 0, 3, .user, .ordinary⟩]
  -- A call with no result, then the same before an authored message.
  | 6 => [⟨0, 0, 0, .user, .ordinary⟩,
          ⟨1, 0, 1, .assistant, .assistantToolCalls {fixtureCallSymbol}⟩]
  | 7 => [⟨0, 0, 0, .user, .ordinary⟩,
          ⟨1, 0, 1, .assistant, .assistantToolCalls {fixtureCallSymbol}⟩,
          ⟨2, 0, 2, .user, .ordinary⟩]
  -- A reply followed by one user message.
  | 8 => [⟨0, 0, 0, .assistant, .ordinary⟩,
          ⟨1, 0, 1, .user, .ordinary⟩]
  | _ => []




theorem caseFixture_boundaries_pinned :
    pairSafeBoundary (caseFixture 3) 2 = 1 ∧
      pairSafeBoundary (caseFixture 3) 1 = 1 ∧
      pairSafeBoundary (caseFixture 3) 3 = 3 ∧
      pairSafeBoundary (caseFixture 2) 1 = 0 := by
  refine ⟨?_, ?_, ?_, ?_⟩ <;> decide




structure ProtectedReplayCompactionCase where
  name : String
  messageCount : Nat
  /-- Positions that hold an earlier checkpoint. -/
  checkpoints : List Nat
  required : List PromptAssembly.ClaudeMap.ReplayTag
  rows : List PromptAssembly.ClaudeMap.TaggedReplayRow
  deriving Repr

structure ProtectedReplayCompactionDecision where
  shapeError : String
  shape : String
  split : Option Nat
  requiredAfter : Nat
  outcome : String
  deriving Repr, DecidableEq

/-- The split a running request's replay allows, and the replay requirement
that survives it. -/
def protectedReplayCompaction (c : ProtectedReplayCompactionCase) :
    ProtectedReplayCompactionDecision :=
  let msgs := caseFixture c.messageCount
  let refused (shapeError shape outcome : String) : ProtectedReplayCompactionDecision :=
    { shapeError, shape, split := none, requiredAfter := c.required.length, outcome }
  match replayReductionShape c.required c.rows with
  | .error error => refused (PromptAssembly.ClaudeMap.errorName error) "" "refused"
  | .ok .keepRecent => refused "" "keep_recent" "keeps_recent"
  | .ok .closeLoop =>
      match closedLoopSplit (fun row => c.checkpoints.contains row.messageId) msgs with
      | none => refused "" "close_loop" "cannot_fit"
      | some split =>
          let assistants :=
            (msgs.take split |>.filter (fun row => row.role == .assistant)).length
          let retained := c.required.filter fun tag =>
            (c.rows.drop assistants).any (fun row => row.source == some tag)
          let outcome := match PromptAssembly.ClaudeMap.prepareReplayCheckpoint retained c.rows
              assistants with
            | .ok _ => "closed"
            | .error error => PromptAssembly.ClaudeMap.errorName error
          { shapeError := "", shape := "close_loop", split := some split,
            requiredAfter := retained.length, outcome }

private def protectedTag : PromptAssembly.ClaudeMap.ReplayTag :=
  { request := 7, source := .provider 2 1 0 }


private def absentTag : PromptAssembly.ClaudeMap.ReplayTag :=
  { request := 7, source := .provider 2 2 0 }

private def thinkingRow (source : Option PromptAssembly.ClaudeMap.ReplayTag) :
    PromptAssembly.ClaudeMap.TaggedReplayRow :=
  { source, blocks :=
      [.reasoning none [.text [65] (some "sig")],
       .toolCall 9 "call" none "echo" [123, 125] none none] }

private def replyRow (source : Option PromptAssembly.ClaudeMap.ReplayTag) :
    PromptAssembly.ClaudeMap.TaggedReplayRow :=
  { source, blocks := [.text [66]] }

def protectedReplayCompactionCases : List ProtectedReplayCompactionCase :=
  [ ⟨"open-loop-is-closed", 4, [], [protectedTag],
      [thinkingRow (some protectedTag), replyRow none]⟩
  , ⟨"finished-round-is-closed", 3, [], [protectedTag], [thinkingRow (some protectedTag)]⟩
  , ⟨"trailing-authored-message-is-kept", 5, [], [protectedTag],
      [thinkingRow (some protectedTag)]⟩
  , ⟨"unfinished-round-is-not-split", 6, [], [protectedTag],
      [thinkingRow (some protectedTag)]⟩
  , ⟨"unfinished-round-before-a-message-is-not-split", 7, [], [protectedTag],
      [thinkingRow (some protectedTag)]⟩
  , ⟨"trailing-message-after-a-reply-is-kept", 8, [], [protectedTag],
      [replyRow (some protectedTag)]⟩
  , ⟨"trailing-checkpoint-is-reduced", 8, [1], [protectedTag],
      [replyRow (some protectedTag)]⟩
  , ⟨"no-required-replay-keeps-recent", 4, [], [],
      [thinkingRow (some protectedTag), replyRow none]⟩
  , ⟨"duplicate-required-coordinate", 4, [], [protectedTag, protectedTag],
      [thinkingRow (some protectedTag), replyRow none]⟩
  , ⟨"required-coordinate-absent-from-view", 4, [], [absentTag],
      [thinkingRow (some protectedTag), replyRow none]⟩ ]

theorem protectedReplayCompactionCases_owner_computed :
    protectedReplayCompactionCases.map
        (fun c =>
          let d := protectedReplayCompaction c
          (c.name, d.shapeError, d.shape, d.split, d.requiredAfter, d.outcome)) =
      [ ("open-loop-is-closed", "", "close_loop", some 4, 0, "closed")
      , ("finished-round-is-closed", "", "close_loop", some 3, 0, "closed")
      , ("trailing-authored-message-is-kept", "", "close_loop", some 3, 0, "closed")
      , ("unfinished-round-is-not-split", "", "close_loop", none, 1, "cannot_fit")
      , ("unfinished-round-before-a-message-is-not-split", "", "close_loop", none, 1,
         "cannot_fit")
      , ("trailing-message-after-a-reply-is-kept", "", "close_loop", some 1, 0, "closed")
      , ("trailing-checkpoint-is-reduced", "", "close_loop", some 2, 0, "closed")
      , ("no-required-replay-keeps-recent", "", "keep_recent", none, 0, "keeps_recent")
      , ("duplicate-required-coordinate", "duplicateReplayAssociation", "", none, 2,
         "refused")
      , ("required-coordinate-absent-from-view", "missingRequiredReplay", "", none, 1,
         "refused") ] := by
  native_decide

/-- A requirement kept past a closed loop names a row the checkpoint no longer
holds, and the next reduction of the same request refuses it. -/
theorem stale_requirement_refuses_the_next_reduction :
    replayReductionShape [protectedTag] [] = .error .missingRequiredReplay := by
  rfl

structure CompactionReducerCase where
  name                : String
  group               : String
  reducer             : String
  legal               : Bool
  inputRows           : List MessageRow
  /-- Measured sizes of each input tool result, in row order. -/
  inputSizes          : List (Transcript.ToolResultKey × StubSizes)
  projectedPrefixReady : Bool
  preMessageCount     : Nat
  postMessageCount    : Nat
  preservesPairs      : Bool
  preservesOrder      : Bool

  gateOpen            : Option Bool
  publicationReady    : Bool
  providerFixpoint    : Bool
  turnBoundary        : Bool
  safeToReduce        : Bool
  reducerIsIdentity   : Bool
  reducerIsIdempotent : Bool
  /-- Tool results the reducer replaced with a stub. -/
  stubbedResults      : Nat
  /-- The stubbing the reducer reports: `stripFigures`, or `providerViewFigures`. -/
  reported            : StubbingFigures

  splitIndex          : Nat


  safeBoundary        : Nat

  retainedCount       : Nat

private def pairsClosed (msgs : List MessageRow) : Bool :=
  msgs.all fun row => match row.kind with
    | .toolResult callId _ => msgs.any fun caller =>
        caller.role == .assistant && match caller.kind with
          | .assistantToolCalls ids => decide (callId ∈ ids)
          | _ => false
    | _ => true
private theorem pairsClosed_iff (msgs : List MessageRow) :
    pairsClosed msgs = true ↔ PromptView.PairsClosedInMessages msgs := by
  simp only [pairsClosed, List.all_eq_true, PromptView.PairsClosedInMessages]
  constructor
  · intro h row hr callId key hk
    have hh := h row hr
    simp only [hk, List.any_eq_true, Bool.and_eq_true, beq_iff_eq] at hh
    obtain ⟨caller, hc, role, hk⟩ := hh
    refine ⟨caller, hc, role, ?_⟩
    cases he : caller.kind <;> simp_all
  · intro h row hr
    cases hk : row.kind with
    | ordinary => rfl
    | assistantToolCalls ids => rfl
    | toolResult callId key =>
        obtain ⟨caller, hc, role, ids, hi, hm⟩ := h row hr callId key hk
        exact List.any_eq_true.mpr ⟨caller, hc, by simp [role, hi, hm]⟩
private instance (msgs : List MessageRow) : Decidable (StrictlyIncreasingMessages msgs) := by
  induction msgs with
  | nil => exact isTrue trivial
  | cons row rest ih =>
      unfold StrictlyIncreasingMessages
      exact instDecidableAnd

inductive Reducer where
  | strip | summarize | providerView

def Reducer.name : Reducer → String
  | .strip => "strip"
  | .summarize => "summarize"
  | .providerView => "provider_view"

private def fixtureSegment (id : Nat) (coordinate : CanonicalOutput.Coordinate)
    (writer : CanonicalOutput.Writer) (declaration : CanonicalOutput.Declaration)
    (bytes : List UInt8) : CanonicalOutput.Segment :=
  { id, coordinate, writer
  , flush := some ⟨0, [⟨0, bytes.length, some declaration⟩], bytes⟩
  , close := some (.closed .complete 1 [bytes.length]), createdAt := 0 }

private def ordinaryPublication (row : Transcript.MessageRow) :
    List CanonicalOutput.Segment × CanonicalOutput.MessageEnvelope :=
  let closeId := 1000 + row.messageId * 100
  let coordinate : CanonicalOutput.Coordinate := ⟨0, .provider 0 row.sequence 0⟩
  let record := fixtureSegment closeId coordinate (.request 0)
    { block := 0, part := 0, kind := .text } [65]
  let spec : CanonicalOutput.PayloadSpec := ⟨⟨closeId, 0⟩, .full⟩
  let role := match row.role with
    | .assistant => CanonicalOutput.MessageRole.assistant
    | .user => CanonicalOutput.MessageRole.user
  let message : CanonicalOutput.MessageEnvelope :=
    { header :=
        { id := row.messageId, session := row.sessionId, request := some 0, origin := none
        , refs := [spec.reference], outcome := .complete, role
        , publication := .requestExecution 0 }
    , key := s!"ordinary-{row.messageId}", sequence := row.sequence, nativeId := none
    , blocks := [.text spec], createdAt := 0 }
  ([record], message)

private def assistantCallPublication (row : Transcript.MessageRow)
    (callIds : Finset Nat) :
    List CanonicalOutput.Segment × CanonicalOutput.MessageEnvelope :=



  let indexed := ([fixtureCallSymbol, fixtureSecondCallSymbol].filter
    (fun call => call ∈ callIds)).zipIdx
  let records := indexed.map fun entry =>
    let symbol := entry.1
    let block := entry.2
    let nativeKey := fixtureNativeCallKey symbol
    fixtureSegment (1000 + row.messageId * 100 + block)
      ⟨0, .provider 0 row.sequence block⟩ (.request 0)
      { block, part := 0, kind := .arguments
      , tool := some ⟨nativeKey, none, "tool"⟩ } [123, 125]
  let blocks : List (CanonicalOutput.MessageBlock CanonicalOutput.PayloadSpec) :=
    indexed.map fun entry =>
      let symbol := entry.1
      let block := entry.2
      let nativeKey := fixtureNativeCallKey symbol
      .toolCall (10000 + symbol) nativeKey none "tool"
        ⟨⟨1000 + row.messageId * 100 + block, 0⟩, .full⟩ none none
  let message : CanonicalOutput.MessageEnvelope :=
    { header :=
        { id := row.messageId, session := row.sessionId, request := some 0, origin := none
        , refs := blocks.flatMap CanonicalOutput.blockRefs, outcome := .complete
        , role := .assistant, publication := .requestExecution 0 }
    , key := s!"assistant-{row.messageId}", sequence := row.sequence
    , nativeId := some s!"native-{row.messageId}", blocks, createdAt := 0 }
  (records, message)

private def toolResultPublication (row : Transcript.MessageRow) (call : Nat) :
    List CanonicalOutput.Segment × CanonicalOutput.MessageEnvelope :=
  let closeId := 1000 + row.messageId * 100
  let physicalCall := 10000 + call
  let nativeKey := fixtureNativeCallKey call
  let record := fixtureSegment closeId ⟨0, .tool physicalCall⟩ (.tool physicalCall)
    { block := 0, part := 0, kind := .toolOutput } [65]
  let spec : CanonicalOutput.PayloadSpec := ⟨⟨closeId, 0⟩, .full⟩
  let blocks : List (CanonicalOutput.MessageBlock CanonicalOutput.PayloadSpec) :=
    [.toolResult physicalCall nativeKey none [.text spec]]
  let message : CanonicalOutput.MessageEnvelope :=
    { header :=
        { id := row.messageId, session := row.sessionId, request := some 0, origin := none
        , refs := blocks.flatMap CanonicalOutput.blockRefs, outcome := .complete
        , role := .user, publication := .toolDelivery physicalCall }
    , key := s!"result-{row.messageId}", sequence := row.sequence, nativeId := none
    , blocks, createdAt := 0 }
  ([record], message)




private def publishedObservation
    (row : Transcript.MessageRow) : StreamingResponse.Observation :=
  let publication := match row.kind with
    | .ordinary => ordinaryPublication row
    | .assistantToolCalls callIds => assistantCallPublication row callIds
    | .toolResult call _ => toolResultPublication row call
  let records := publication.1
  let message := publication.2
  { request := 0, session := row.sessionId, records, messages := [message]
  , deniedHeaders := [], deniedSegments := [], dependencyDenials := []
  , owner := ⟨none, []⟩
  , target := ⟨⟨0, .provider 0 0 0⟩, .request 0, some row.messageId⟩
  , requestTerminal := false, terminalSelection := none }

private def emptyPublishedObservation (row : Transcript.MessageRow)
    (publication : CanonicalOutput.MessagePublication) : StreamingResponse.Observation :=
  let nativeRole := match row.role with
    | .assistant => CanonicalOutput.MessageRole.assistant
    | .user => CanonicalOutput.MessageRole.user
  let message : CanonicalOutput.MessageEnvelope :=
    { header :=
        { id := row.messageId, session := row.sessionId, request := some 0, origin := none
        , refs := [], outcome := .complete, role := nativeRole, publication }
    , key := "empty", sequence := row.sequence, nativeId := none, blocks := []
    , createdAt := 0 }
  { request := 0, session := row.sessionId, records := [], messages := [message]
  , deniedHeaders := [], deniedSegments := [], dependencyDenials := []
  , owner := ⟨none, []⟩
  , target := ⟨⟨0, .provider 0 0 0⟩, .request 0, some row.messageId⟩
  , requestTerminal := false, terminalSelection := none }

theorem empty_header_cannot_bless_assistant_calls :
    let row : Transcript.MessageRow :=
      ⟨20, 0, 4, .assistant, .assistantToolCalls {fixtureCallSymbol}⟩
    let view : PromptView :=
      ⟨0, [row], none, fun id =>
        if id == row.messageId then some (emptyPublishedObservation row (.requestExecution 0))
        else none⟩
    PromptView.rowPublished view row = false := by
  native_decide

theorem empty_header_cannot_bless_tool_result :
    let row : Transcript.MessageRow :=
      ⟨21, 0, 5, .user, .toolResult fixtureCallSymbol ⟨0, 1, 2⟩⟩
    let view : PromptView :=
      ⟨0, [row], none, fun id =>
        if id == row.messageId then some
          (emptyPublishedObservation row (.toolDelivery (10000 + fixtureCallSymbol)))
        else none⟩
    PromptView.rowPublished view row = false := by
  native_decide

theorem wrong_sequence_cannot_bless_row :
    let row : Transcript.MessageRow := ⟨22, 0, 6, .assistant, .ordinary⟩
    let other := { row with sequence := 7 }
    let view : PromptView :=
      ⟨0, [row], none, fun id =>
        if id == row.messageId then some (publishedObservation other) else none⟩
    PromptView.rowPublished view row = false := by
  native_decide

theorem multiple_native_results_cannot_fit_one_row :
    let physical := 10000 + fixtureCallSymbol
    let row : Transcript.MessageRow :=
      ⟨23, 0, 7, .user, .toolResult fixtureCallSymbol ⟨0, 1, 2⟩⟩
    let message : CanonicalOutput.MessageEnvelope :=
      { header :=
          { id := 23, session := 0, request := some 0, origin := none, refs := []
          , outcome := .complete, role := .user, publication := .toolDelivery physical }
      , key := "multi", sequence := 7, nativeId := none, blocks := [], createdAt := 0 }
    let native : CanonicalOutput.ReconstructedMessage :=
      ⟨.user, none, none,
        [.toolResult physical "1" none [], .toolResult physical "1" none []]⟩
    PromptView.kindMatches row message native = false := by
  native_decide

theorem native_call_id_precedes_fallback_id :
    PromptView.providerCallSymbol "left" (some "native") =
      PromptView.providerCallSymbol "right" (some "native") := by
  rfl

theorem distinct_native_keys_have_distinct_symbols :
    fixtureCallSymbol ≠ fixtureSecondCallSymbol := by
  native_decide



/-- Tool result rows carrying a stub's identity. Fixture inputs never do. -/
def stubbedResultCount (msgs : List MessageRow) : Nat :=
  (msgs.filter fun row => match row.kind with
    | .toolResult _ key => key.payloadHash == 0
    | _ => false).length

def reducerCase (name group : String) (reducer : Reducer)
    (count splitIndex : Nat) (publicationReady : Bool := true)
    (inputOverride : Option (List MessageRow) := none)
    (resultSizes : StubSizes := largeOutput)
    (sizeOverride : Option (List (Transcript.ToolResultKey × StubSizes)) := none) :
    CompactionReducerCase :=
  let source := inputOverride.getD (caseFixture count)
  let table := sizeOverride.getD (uniformSizes resultSizes source)
  let sizes := sizesOf table
  let view : PromptView := ⟨0, source, none, fun id =>
    if publicationReady then
      source.find? (fun row => row.messageId == id) |>.map
        publishedObservation
    else none⟩
  let reduce := fun (input : PromptView) => match reducer with
    | .strip => { input with messages := strip sizes input.messages }
    | .summarize => summarize (fun _ => splitIndex) ⟨1⟩ input
    | .providerView => { input with messages := providerViewTurn sizes input.messages }
  let reduced := reduce view
  let reapplied := reduce reduced
  let reported := match reducer with
    | .strip => stripFigures sizes source
    | .providerView => providerViewFigures sizes source
    | .summarize => ⟨0, 0, 0⟩
  { name, group, reducer := reducer.name, legal := true
  , inputRows := source
  , inputSizes := table
  , projectedPrefixReady := decide (PromptView.canCompactProjection view)
  , preMessageCount := source.length
  , postMessageCount := reduced.messages.length
  , preservesPairs := !pairsClosed source || pairsClosed reduced.messages
  , preservesOrder := decide
      (Transcript.StrictlyIncreasingMessages source →
       Transcript.StrictlyIncreasingMessages reduced.messages)
  , gateOpen := match reducer with
      | .summarize => some (@decide _ (IsValidReducer.decGate
          (r := summarize (fun _ => splitIndex) ⟨1⟩) view))
      | .strip | .providerView => none
  , publicationReady
  , providerFixpoint := decide (PromptAssembly.sanitizeTurn source = source)
  , turnBoundary := PromptView.endsAtTurnBoundary source
  , safeToReduce := decide (PromptView.safeToReduce view)
  , reducerIsIdentity := decide (reduced.messages = source ∧ reduced.summary = view.summary)
  , reducerIsIdempotent := decide
      (reapplied.messages = reduced.messages ∧ reapplied.summary = reduced.summary)
  , stubbedResults := stubbedResultCount reduced.messages
  , reported
  , splitIndex
  , safeBoundary := pairSafeBoundary source splitIndex
  , retainedCount := reduced.messages.length }

/-- One turn with two calls: the first returns a tiny output, the second a
large one. -/
def twoResultTurn : List MessageRow :=
  [ ⟨0, 0, 0, .assistant,
      .assistantToolCalls {fixtureCallSymbol, fixtureSecondCallSymbol}⟩
  , ⟨1, 0, 1, .user, .toolResult fixtureCallSymbol ⟨0, 1, 37⟩⟩
  , ⟨2, 0, 2, .user, .toolResult fixtureSecondCallSymbol ⟨0, 2, 37⟩⟩ ]

def twoResultTurnSizes : List (Transcript.ToolResultKey × StubSizes) :=
  [(⟨0, 1, 37⟩, tinyOutput), (⟨0, 2, 37⟩, largeOutput)]

/-- The same turn when the first call returned stub-shaped text. -/
def spoofedTurnSizes : List (Transcript.ToolResultKey × StubSizes) :=
  [(⟨0, 1, 37⟩, spoofedStubOutput), (⟨0, 2, 37⟩, largeOutput)]

def compactionReducerCases : List CompactionReducerCase :=
  [ reducerCase "strip_preserves_pair_atomicity" "witness" .strip 2 0
  , reducerCase "strip_preserves_message_order" "witness" .strip 3 0
  , reducerCase "strip_is_strictly_idempotent" "witness" .strip 2 0
  , reducerCase "reduction_blocked_when_header_loading" "publication" .summarize 2 2 false
  , reducerCase "reduction_allowed_for_stable_published_prefix" "publication" .summarize 4 2
  , reducerCase "no_orphaned_tool_results_after_strip" "contract" .strip 2 0
  , reducerCase "reapply_preserves_view_coherent" "contract" .strip 2 0
  , reducerCase "summarize_retains_straddling_turn" "summarize" .summarize 4 2
  , reducerCase "summarize_drops_whole_turns" "summarize" .summarize 4 1
  , reducerCase "summarize_oversized_complete_turn" "summarize" .summarize 4 4
  , reducerCase "summarize_blocked_when_header_loading" "summarize" .summarize 4 2 false
  , reducerCase "summarize_cannot_split_a_leading_turn" "summarize" .summarize 2 1
  , reducerCase "provider_view_is_idempotent" "provider_view" .providerView 3 0
  , reducerCase "provider_view_drops_orphaned_result" "provider_view" .providerView 1 0 true none
      largeOrphanOutput
  , reducerCase "strip_keeps_output_smaller_than_its_stub" "stub_floor" .strip 2 0 true none
      tinyOutput
  , reducerCase "strip_keeps_output_equal_to_its_stub" "stub_floor" .strip 2 0 true none
      stubSizedOutput
  , reducerCase "strip_replaces_output_one_byte_over_its_stub" "stub_floor" .strip 2 0 true none
      oneOverStubOutput
  , reducerCase "provider_view_keeps_output_no_larger_than_its_stub" "stub_floor"
      .providerView 3 0 true none stubSizedOutput
  , reducerCase "strip_decides_each_result_of_a_turn_by_its_own_size" "stub_floor" .strip 0 0
      true (some twoResultTurn) largeOutput (some twoResultTurnSizes)
  , reducerCase "strip_rebuilds_stub_shaped_output_without_reporting_it" "stub_report" .strip 2 0
      true none spoofedStubOutput
  , reducerCase "strip_reports_only_the_real_output_of_a_turn" "stub_report" .strip 0 0
      true (some twoResultTurn) largeOutput (some spoofedTurnSizes)
  , reducerCase "closed_turn_allows_projection_after_unresolved_history" "projection" .providerView 0 0 true
      (some [⟨0, 0, 0, .assistant, .assistantToolCalls {fixtureCallSymbol}⟩,
             ⟨1, 0, 1, .user, .ordinary⟩])
  , reducerCase "open_raw_tail_blocks_projected_prefix" "projection" .providerView 0 0 true
      (some [⟨0, 0, 0, .user, .ordinary⟩,
             ⟨1, 0, 1, .assistant, .assistantToolCalls {fixtureCallSymbol}⟩])
  , reducerCase "unpublished_closed_turn_blocks_projected_prefix" "projection" .providerView 0 0 false
      (some [⟨0, 0, 0, .assistant, .assistantToolCalls {fixtureCallSymbol}⟩,
             ⟨1, 0, 1, .user, .ordinary⟩]) ]

theorem compactionReducerCases_count : compactionReducerCases.length = 24 := by decide

theorem stable_published_prefix_gate_opens :
    (reducerCase "allowed" "publication" .summarize 4 2).safeToReduce = true := by
  native_decide

theorem strip_fixture_changes_payload :
    (reducerCase "strip" "witness" .strip 2 0).reducerIsIdentity = false := by decide

/-- The floor in the fixtures: a stub no smaller than its output leaves the
history untouched, one byte smaller replaces it, and a turn's results are
decided one by one. -/
theorem stub_floor_fixtures :
    (reducerCase "tiny" "stub_floor" .strip 2 0 true none tinyOutput).reducerIsIdentity = true ∧
    (reducerCase "equal" "stub_floor" .strip 2 0 true none stubSizedOutput).reducerIsIdentity
      = true ∧
    (reducerCase "over" "stub_floor" .strip 2 0 true none oneOverStubOutput).stubbedResults = 1 ∧
    (reducerCase "turn" "stub_floor" .strip 0 0 true (some twoResultTurn) largeOutput
      (some twoResultTurnSizes)).stubbedResults = 1 := by
  decide

/-- Reporting in the fixtures: a stub-shaped output is replaced but not
reported, a turn reports only its real output, a provider view reports the stub
it keeps and none for an orphan it drops, and a kept output reports nothing. -/
theorem stub_report_fixtures :
    (reducerCase "spoof" "stub_report" .strip 2 0 true none spoofedStubOutput).stubbedResults = 1 ∧
    (reducerCase "spoof" "stub_report" .strip 2 0 true none spoofedStubOutput).reported
      = ⟨0, 0, 0⟩ ∧
    (reducerCase "turn" "stub_report" .strip 0 0 true (some twoResultTurn) largeOutput
      (some spoofedTurnSizes)).reported = ⟨1, 4096, 158⟩ ∧
    (reducerCase "view" "provider_view" .providerView 3 0).reported = ⟨1, 4096, 158⟩ ∧
    (reducerCase "orphan" "provider_view" .providerView 1 0 true none
      largeOrphanOutput).reported = ⟨0, 0, 0⟩ ∧
    (reducerCase "tiny" "stub_floor" .strip 2 0 true none tinyOutput).reported = ⟨0, 0, 0⟩ := by
  decide

theorem strip_and_provider_fixtures_idempotent :
    (reducerCase "strip" "witness" .strip 2 0).reducerIsIdempotent = true ∧
    (reducerCase "provider" "provider_view" .providerView 3 0).reducerIsIdempotent = true := by
  decide

def incompleteCallPrefix : List Transcript.MessageRow :=
  [ ⟨0, 0, 0, .assistant,
      .assistantToolCalls {fixtureCallSymbol, fixtureSecondCallSymbol}⟩
  , ⟨1, 0, 1, .user, .toolResult fixtureCallSymbol ⟨0, 0, 37⟩⟩
  , ⟨2, 0, 2, .user, .ordinary⟩ ]

theorem incomplete_call_prefix_is_rejected :
    let view : PromptView :=
      ⟨0, incompleteCallPrefix, none, fun id =>
        incompleteCallPrefix.find? (fun row => row.messageId == id) |>.map
          publishedObservation⟩
    ¬ PromptView.safeToReduce view := by
  native_decide

theorem reused_row_symbol_suffix_does_not_shift_closed_prefix :
    let history :=
      [⟨0, 0, 0, .assistant, .assistantToolCalls {fixtureCallSymbol}⟩,
       ⟨1, 0, 1, .user, .toolResult fixtureCallSymbol ⟨0, 0, 0⟩⟩,
       ⟨2, 0, 2, .user, .ordinary⟩]
    let suffix :=
      [⟨3, 0, 3, .assistant, .assistantToolCalls {fixtureCallSymbol}⟩,
       ⟨4, 0, 4, .user, .toolResult fixtureCallSymbol ⟨0, 0, 1⟩⟩]
    (PromptAssembly.sanitizeTurn (history ++ suffix)).take history.length = history := by
  native_decide










def cursorFixture : List Transcript.MessageRow :=
  [ ⟨0, 0, 0, .user, .toolResult 99 ⟨0, 0, 0⟩⟩
  , ⟨1, 0, 1, .user, .ordinary⟩
  , ⟨2, 0, 2, .assistant, .assistantToolCalls {1}⟩
  , ⟨3, 0, 3, .user, .toolResult 1 ⟨0, 0, 37⟩⟩
  , ⟨4, 0, 4, .assistant, .ordinary⟩ ]

def cursorCandidates (msgs : List Transcript.MessageRow) : List Nat :=
  (List.range msgs.length).map fun offset => msgs.length - offset

/-- The cursor fixture's outputs are small (`"discard me"`, `"result"`), so no
stub saves bytes and none is measured. -/
def cursorSizes : ResultSizes := sizesOf []

def findCursor (msgs : List Transcript.MessageRow) (compacted : Nat) : Option Nat :=
  (cursorCandidates msgs).find? fun cursor => decide (
    providerViewGlobal cursorSizes msgs =
        providerViewGlobal cursorSizes (msgs.take cursor) ++
          providerViewGlobal cursorSizes (msgs.drop cursor) ∧
      (providerViewGlobal cursorSizes (msgs.take cursor)).length = compacted)

structure CompactionCursorCase where
  name           : String
  compacted      : Nat
  expectedCursor : Option Nat
  deriving Repr

def compactionCursorCases : List CompactionCursorCase :=
  [ { name := "cursor_skips_orphan_and_compacted_turn"
    , compacted := 1
    , expectedCursor := findCursor cursorFixture 1 }
  , { name := "cursor_rejects_split_inside_tool_pair"
    , compacted := 2
    , expectedCursor := findCursor cursorFixture 2 }
  , { name := "cursor_accepts_complete_tool_pair"
    , compacted := 3
    , expectedCursor := findCursor cursorFixture 3 } ]

theorem compactionCursorCases_pinned :
    compactionCursorCases.map (fun c => c.expectedCursor) = [some 2, none, some 4] := by
  native_decide

end Compaction
