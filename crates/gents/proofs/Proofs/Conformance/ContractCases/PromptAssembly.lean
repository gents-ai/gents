import Proofs.Conformance.ContractCases.Types
import Proofs.Session.PromptAssembly

namespace Conformance.ContractCases

open PromptAssembly.Content (Item)
open PromptAssembly.Provider (ProviderRow)

structure CurrentInputHeaderCase where
  request : String
  kind : String
  deriving Repr

def CurrentInputHeaderCase.model (row : CurrentInputHeaderCase) :
    PromptAssembly.CurrentInput.HistoryRow :=
  { requestId := some row.request
  , canonicalCurrentInput :=
      row.kind == "prompt" || row.kind == "context" || row.kind == "folded" }

structure CurrentInputCase where
  name : String
  currentRequest : String
  headers : List CurrentInputHeaderCase
  deriving Repr

def currentInputCases : List CurrentInputCase :=
  [ ⟨"redrive_preserves_owned_output", "current",
      [⟨"older", "prompt"⟩, ⟨"current", "context"⟩, ⟨"current", "prompt"⟩,
       ⟨"current", "tool_result"⟩, ⟨"current", "notification"⟩,
       ⟨"current", "assistant"⟩]⟩
  , ⟨"other_request_inputs_remain", "current",
      [⟨"older", "context"⟩, ⟨"older", "prompt"⟩]⟩
  , ⟨"only_rebuilt_input_is_removed", "current",
      [⟨"current", "prompt"⟩, ⟨"current", "context"⟩]⟩
  , ⟨"folded_messages_are_rebuilt_input", "current",
      [⟨"older", "folded"⟩, ⟨"current", "prompt"⟩, ⟨"current", "folded"⟩,
       ⟨"current", "assistant"⟩]⟩
  ]

def CurrentInputCase.retainedIndices (witness : CurrentInputCase) : List Nat :=
  (witness.headers.zipIdx.filter fun (row, _) =>
    !(PromptAssembly.CurrentInput.belongsToCurrentInput witness.currentRequest row.model)).map Prod.snd

example : currentInputCases[0]?.map CurrentInputCase.retainedIndices = some [0, 3, 4, 5] := by
  native_decide

structure WakeInputCase where
  name : String
  claimed : List String
  acknowledged : List String
  deriving Repr

def wakeInputCases : List WakeInputCase :=
  [ ⟨"successor_wake_owes_only_new_notification", ["a", "b"], ["a"]⟩
  , ⟨"first_wake_owes_every_notification", ["a", "b"], []⟩
  , ⟨"acknowledged_claim_owes_nothing", ["a"], ["a"]⟩
  , ⟨"empty_claim_owes_nothing", [], []⟩
  , ⟨"several_new_notifications_keep_claim_order", ["a", "b", "c"], ["a"]⟩
  , ⟨"imported_notification_is_not_claimed", ["a"], []⟩
  ]

abbrev Sight := PromptAssembly.NoticePlacement.Sight

/-- A session log with what each request, by index, had read. -/
structure NoticePlacementCase where
  name : String
  sights : List Sight
  current : Nat
  rows : List PromptAssembly.NoticePlacement.Row

namespace NoticePlacementCase

private def own (sequence owner : Nat) : PromptAssembly.NoticePlacement.Row :=
  ⟨sequence, owner, none⟩

private def notice (sequence published : Nat) : PromptAssembly.NoticePlacement.Row :=
  ⟨sequence, 0, some published⟩

def sight (witness : NoticePlacementCase) (request : Nat) : Sight :=
  witness.sights.getD request .unknown

def order (witness : NoticePlacementCase) : List Nat :=
  (PromptAssembly.NoticePlacement.providerRows witness.sight witness.current witness.rows).map
    (·.sequence)

def loaded (witness : NoticePlacementCase) (cursor : Nat) : List Nat :=
  (PromptAssembly.NoticePlacement.loadedRows witness.sight witness.current (some cursor)
    witness.rows).map (·.sequence)

/-- `loaded` over only the rows a history read past `cursor` fetches. -/
def loadedFromFloor (witness : NoticePlacementCase) (cursor : Nat) : List Nat :=
  let floor := PromptAssembly.NoticePlacement.loadFloor witness.rows cursor
  (PromptAssembly.NoticePlacement.loadedRows witness.sight witness.current (some cursor)
    (witness.rows.filter fun row => decide (floor ≤ row.sequence))).map (·.sequence)

def splits (witness : NoticePlacementCase) : List (Option Nat) :=
  (List.range witness.order.length).map fun k =>
    PromptAssembly.NoticePlacement.splitCursor witness.sight witness.current witness.rows (k + 1)

def firstSent (witness : NoticePlacementCase) : List Nat :=
  (PromptAssembly.NoticePlacement.firstSent witness.sight witness.current witness.rows).map
    (·.sequence)

def cases : List NoticePlacementCase :=
  [ ⟨"wake_then_user_turn", [.claimedAt 0, .through 3, .claimedAt 9], 2,
      [own 0 0, notice 1 1, own 2 1, own 3 1]⟩
  , ⟨"notice_during_turn_before_reply", [.claimedAt 0, .claimedAt 5], 1,
      [own 0 0, notice 1 1, own 2 0, own 3 1]⟩
  , ⟨"notice_between_call_and_result", [.claimedAt 0, .claimedAt 5], 1,
      [own 0 0, own 1 0, notice 2 1, own 3 0, own 4 0, own 5 1]⟩
  , ⟨"several_notices_at_once", [.claimedAt 0, .through 5], 1,
      [own 0 0, own 1 0, notice 2 1, notice 3 2, own 4 0, notice 5 3, own 6 1]⟩
  , ⟨"running_turn_does_not_read_its_notice", [.claimedAt 0], 0,
      [own 0 0, own 1 0, notice 2 1, own 3 0]⟩
  , ⟨"notice_in_the_claim_window", [.claimedAt 1, .claimedAt 9], 1,
      [notice 0 2, own 1 0, own 2 0, own 3 1]⟩
  , ⟨"wake_reads_through_its_snapshot", [.claimedAt 0, .through 2], 1,
      [own 0 0, notice 1 1, own 2 0, own 3 1]⟩
  , ⟨"retry_reads_what_the_failed_turn_did_not", [.claimedAt 0, .claimedAt 5], 1,
      [own 0 0, notice 1 1, own 2 0]⟩
  , ⟨"notice_read_by_the_next_turn_only", [.claimedAt 0, .claimedAt 1, .claimedAt 9], 2,
      [own 0 0, own 1 1, notice 2 3, own 3 1, own 4 2, own 5 2]⟩
  , ⟨"unknown_owner_has_read_everything", [.unknown, .claimedAt 9], 1,
      [notice 0 2, own 1 0, own 2 1]⟩
  , ⟨"clock_steps_back_between_call_and_result", [.claimedAt 5, .claimedAt 9], 1,
      [own 0 0, own 1 0, notice 2 1, own 3 0, own 4 1]⟩
  , ⟨"publisher_clock_ahead_of_the_next_claim", [.claimedAt 0, .claimedAt 9, .claimedAt 30], 2,
      [own 0 0, notice 1 20, own 2 1, own 3 1, own 4 2]⟩
  , ⟨"split_right_after_a_moved_notice", [.claimedAt 0, .claimedAt 9], 1,
      [own 0 0, notice 1 1, own 2 0, own 3 1, own 4 1]⟩
  , ⟨"first_turn_to_send_its_notices", [.claimedAt 0, .claimedAt 9], 1,
      [own 0 0, notice 1 1, own 2 0, notice 3 2]⟩
  , ⟨"held_notice_behind_earlier_turns",
      [.claimedAt 0, .claimedAt 2, .claimedAt 4, .claimedAt 9], 3,
      [own 0 0, notice 1 1, own 2 1, own 3 2, notice 4 5, own 5 2, own 6 2, own 7 3]⟩
  ]

/-- A cursor at any row loads the same reading from its floor as from the
start. -/
example : cases.all (fun witness => witness.rows.all fun row =>
    witness.loaded row.sequence == witness.loadedFromFloor row.sequence) = true := by
  native_decide

/-- No cursor expresses a split right after a notice that moved past a turn;
one expresses the split behind the turn that follows it. -/
example :
    let witness : NoticePlacementCase :=
      ⟨"split", [.claimedAt 0, .claimedAt 9], 1,
        [own 0 0, notice 1 1, own 2 0, own 3 1]⟩
    witness.order = [0, 2, 1, 3] ∧
      witness.splits = [some 0, some 2, none, some 3] := by
  native_decide

end NoticePlacementCase

/-- A content item, flattened for emission. `value` is the text/reasoning index
for `text`/`other`, and the tool-call id for `call`. -/
structure PromptAssemblyItemCase where
  item : String
  value : Nat
  deriving Repr

/-- A grouped-wire turn persisted in native emission order: reasoning, then
text, then a call, closed by its result and followed by a later wake. -/
structure PromptAssemblyRowCase where
  role : String
  kind : String
  callIds : List Nat
  content : List PromptAssemblyItemCase
  deriving Repr

structure PromptAssemblySanitizeCase where
  name : String
  input : List PromptAssemblyRowCase
  deriving Repr

structure PromptAssemblyLayerCase where
  name : String
  skillCount : Nat
  summaryCount : Nat
  conversationLen : Nat
  slots : List String
  deriving Repr

structure PromptAssemblyBudgetCase where
  name : String
  contextWindow : Nat
  maxOutputTokens : Nat
  thresholdBasisPoints : Nat
  configuredThresholdBudget : Nat
  promptTokens : Nat
  requestTokens : Nat
  effectiveInputBudget : Nat
  compactionInputBudget : Nat
  effectiveOutputTokens : Nat
  shouldCompact : Bool
  providerSafe : Bool
  canDispatch : Bool
  deriving Repr

structure PromptAssemblyTurnBudgetCase where
  name : String
  contextWindow : Nat
  maxOutputTokens : Nat
  thresholdBasisPoints : Nat
  configuredThresholdBudget : Nat
  effectiveInputBudget : Nat
  compactionInputBudget : Nat
  turnInputTokens : List Nat
  turnOutputTokens : List Nat
  turnShouldCompact : List Bool
  turnCanDispatch : List Bool
  deriving Repr

def itemCase : Item → PromptAssemblyItemCase
  | .text index => { item := "text", value := index }
  | .other index => { item := "other", value := index }
  | .call callId => { item := "call", value := callId }

structure PromptAssemblyAssistantOrderCase where
  name : String
  orderMode : PromptAssembly.Content.OrderMode
  input : List PromptAssemblyItemCase
  deriving Repr

private def assistantOrderCase (name : String)
    (mode : PromptAssembly.Content.OrderMode) (items : List Item) :
    PromptAssemblyAssistantOrderCase :=
  { name, orderMode := mode, input := items.map itemCase }

def promptAssemblyAssistantOrderCases : List PromptAssemblyAssistantOrderCase :=
  [ assistantOrderCase "interleaved-grouped" .grouped
      [.call 11, .text 1, .other 2, .call 12, .text 3]
  , assistantOrderCase "interleaved-native-preserved" .nativePreserved
      [.call 11, .text 1, .other 2, .call 12, .text 3]
  , assistantOrderCase "reasoning-between-text-and-call-native" .nativePreserved
      [.text 4, .other 5, .call 13, .other 6]
  , assistantOrderCase "reasoning-between-text-and-call-grouped" .grouped
      [.text 4, .other 5, .call 13, .other 6]
  ]

def announcedIds (content : List Item) : List Nat :=
  content.filterMap Item.callId?

def roleName : Transcript.MessageRole → String
  | .user => "user"
  | .assistant => "assistant"

def rowCase (pr : ProviderRow) : PromptAssemblyRowCase :=
  match pr.row.kind with
  | .ordinary =>
    { role := roleName pr.row.role
    , kind := "ordinary"
    , callIds := []
    , content := pr.content.map itemCase }
  | .assistantToolCalls _ =>
    { role := roleName pr.row.role
    , kind := "assistantToolCalls"
    , callIds := announcedIds pr.content
    , content := pr.content.map itemCase }
  | .toolResult callId _ =>
    { role := roleName pr.row.role
    , kind := "toolResult"
    , callIds := [callId]
    , content := pr.content.map itemCase }

def rowCases (rows : List ProviderRow) : List PromptAssemblyRowCase :=
  rows.map rowCase

private def mkRow (sequence : Nat) (role : Transcript.MessageRole)
    (kind : Transcript.MessageKind) (content : List Item) : ProviderRow :=
  { row := ⟨sequence, 0, sequence, role, kind⟩, content := content }

private def assistantCalls (sequence : Nat) (ids : List Nat)
    (prose : List Item := []) : ProviderRow :=
  mkRow sequence .assistant (.assistantToolCalls ids.toFinset)
    (prose ++ ids.map Item.call)

private def toolResult (sequence : Nat) (callId : Nat) : ProviderRow :=
  mkRow sequence .user (.toolResult callId ⟨0, callId, 0⟩) []

private def userText (sequence : Nat) (index : Nat) : ProviderRow :=
  mkRow sequence .user .ordinary [Item.text index]

private def assistantText (sequence : Nat) (index : Nat) : ProviderRow :=
  mkRow sequence .assistant .ordinary [Item.text index]

structure PromptAssemblyModeSanitizeCase where
  name : String
  orderMode : PromptAssembly.Content.OrderMode
  input : List PromptAssemblyRowCase
  deriving Repr

def retainedBlockIndices (input : List ProviderRow) (out : ProviderRow) :
    List Nat :=
  match out.row.role, input.find? (fun pr => pr.row.sequence == out.row.sequence) with
  | .assistant, some source => out.content.map fun item => source.content.idxOf item
  | _, _ => []

private def modeSanitizeCase (name : String)
    (mode : PromptAssembly.Content.OrderMode) (rows : List ProviderRow) :
    PromptAssemblyModeSanitizeCase :=
  { name, orderMode := mode, input := rowCases rows }

private def interleavedCoherentRows : List ProviderRow :=
  [ mkRow 0 .assistant (.assistantToolCalls [1].toFinset)
      [Item.call 1, Item.text 4, Item.other 5]
  , toolResult 1 1
  , userText 2 6 ]

private def reasoningTextCallRows : List ProviderRow :=
  [ userText 0 3
  , mkRow 1 .assistant (.assistantToolCalls [1].toFinset)
      [Item.other 5, Item.text 4, Item.call 1]
  , toolResult 2 1
  , userText 3 6 ]

private def reasoningUnpairedCallTextRows : List ProviderRow :=
  [ userText 0 3
  , mkRow 1 .assistant (.assistantToolCalls [1, 2].toFinset)
      [Item.other 5, Item.call 2, Item.text 4, Item.call 1]
  , toolResult 2 1
  , userText 3 6 ]

def promptAssemblyModeSanitizeCases : List PromptAssemblyModeSanitizeCase :=
  [ modeSanitizeCase "paired-interleaved-grouped" .grouped interleavedCoherentRows
  , modeSanitizeCase "paired-interleaved-native-preserved" .nativePreserved
      interleavedCoherentRows
  , modeSanitizeCase "reasoning-text-call-grouped" .grouped reasoningTextCallRows
  , modeSanitizeCase "reasoning-text-call-native-preserved" .nativePreserved
      reasoningTextCallRows
  , modeSanitizeCase "reasoning-unpaired-call-text-grouped" .grouped
      reasoningUnpairedCallTextRows
  , modeSanitizeCase "reasoning-unpaired-call-text-native-preserved" .nativePreserved
      reasoningUnpairedCallTextRows ]

private def witnessTranscripts : List (String × List ProviderRow) :=
  [ ("empty", [])
  , ("clean-paired-turn",
      [ userText 0 0
      , assistantCalls 1 [1, 2]
      , toolResult 2 1
      , toolResult 3 2
      , userText 4 1 ])
  , ("orphaned-result-before-its-call",
      [ toolResult 0 1
      , assistantCalls 1 [1] ])
  , ("unpaired-call-is-dropped",
      [ userText 0 0
      , assistantCalls 1 [1, 2]
      , toolResult 2 1
      , assistantCalls 3 [3] ])
  , ("result-after-conversation-resumes",
      [ assistantCalls 0 [1]
      , userText 1 0
      , toolResult 2 1 ])
  , ("loop-threaded-turn-is-a-fixpoint",
      [ assistantCalls 0 [1, 2]
      , toolResult 1 1
      , toolResult 2 2 ])
  , ("assistant-prose-survives-its-unpaired-call",
      [ userText 0 0
      , assistantCalls 1 [1] [Item.text 7]
      , userText 2 1 ])
  , ("assistant-prose-with-mixed-paired-and-unpaired-calls",
      [ assistantCalls 0 [1, 2] [Item.text 7, Item.other 8]
      , toolResult 1 1 ])
  , ("content-order-is-normalized",
      [ mkRow 0 .assistant (.assistantToolCalls [1].toFinset)
          [Item.call 1, Item.other 5, Item.text 6]
      , toolResult 1 1 ])
  , ("empty-messages-are-dropped",
      [ mkRow 0 .assistant .ordinary []
      , mkRow 1 .user .ordinary []
      , userText 2 0 ])
  , ("empty-message-does-not-break-an-open-turn",
      [ assistantCalls 0 [1]
      , mkRow 1 .user .ordinary []
      , toolResult 2 1 ])
  , ("empty-assistant-message-between-paired-turns",
      [ assistantCalls 0 [1]
      , toolResult 1 1
      , mkRow 2 .assistant .ordinary []
      , userText 3 0 ])
  , ("interleaved-blocks",
      [ assistantCalls 0 [1]
      , toolResult 1 1
      , assistantText 2 3
      , assistantCalls 3 [2, 4]
      , toolResult 4 2
      , toolResult 5 4
      , userText 6 9 ])
  ]

theorem witnessesAreCoherent :
    ∀ witness ∈ witnessTranscripts, PromptAssembly.Provider.AllCoherent witness.2 := by
  decide

theorem witnessesHaveUniqueCallIds :
    ∀ witness ∈ witnessTranscripts,
      PromptAssembly.UniqueCallIds
        (PromptAssembly.Provider.project witness.2) := by
  decide

theorem witnessOutputsAreProviderValid :
    ∀ witness ∈ witnessTranscripts,
      PromptAssembly.ProviderValid
        (PromptAssembly.Provider.project
          (PromptAssembly.Provider.sanitizeForProviderGlobal witness.2)) := by
  intro witness hwitness
  exact PromptAssembly.Provider.sanitizeForProviderGlobal_sound
    (witnessesHaveUniqueCallIds witness hwitness)
    (witnessesAreCoherent witness hwitness)

private def sanitizeCase (witness : String × List ProviderRow) :
    PromptAssemblySanitizeCase :=
  { name := witness.1, input := rowCases witness.2 }

def promptAssemblySanitizeCases : List PromptAssemblySanitizeCase :=
  witnessTranscripts.map sanitizeCase

def slotName : PromptAssembly.Slot → String
  | .preamble _ => "preamble"
  | .summaryReminder => "summaryReminder"
  | .skillReminder index => s!"skillReminder:{index}"
  | .conversation index => s!"conversation:{index}"
  | .prompt => "prompt"

private def layerShapes : List (String × Nat × Nat × Nat) :=
  [ ("bare", 0, 0, 0)
  , ("conversation-only", 0, 0, 3)
  , ("summary-and-conversation", 0, 1, 2)
  , ("skills-summary-and-conversation", 2, 1, 2)
  , ("skills-only", 3, 0, 0)
  ]

def promptAssemblyLayerCases : List PromptAssemblyLayerCase :=
  layerShapes.map fun shape =>
    { name := shape.1
    , skillCount := shape.2.1
    , summaryCount := shape.2.2.1
    , conversationLen := shape.2.2.2
    , slots :=
        (PromptAssembly.assemble
          shape.2.1 shape.2.2.1 shape.2.2.2).map slotName }

structure BudgetWitness where
  name : String
  contextWindow : Nat
  maxOutputTokens : Nat
  thresholdBasisPoints : Nat
  promptTokens : Nat
  requestTokens : Nat

private def budgetWitnesses : List BudgetWitness :=
  [ { name := "zero-context-zero-output"
    , contextWindow := 0, maxOutputTokens := 0, thresholdBasisPoints := 10000
    , promptTokens := 0, requestTokens := 0 }
  , { name := "zero-context-positive-output"
    , contextWindow := 0, maxOutputTokens := 1, thresholdBasisPoints := 10000
    , promptTokens := 0, requestTokens := 0 }
  , { name := "one-context-zero-output"
    , contextWindow := 1, maxOutputTokens := 0, thresholdBasisPoints := 10000
    , promptTokens := 0, requestTokens := 0 }
  , { name := "one-context-one-output-empty-input"
    , contextWindow := 1, maxOutputTokens := 1, thresholdBasisPoints := 10000
    , promptTokens := 0, requestTokens := 0 }
  , { name := "one-context-input-equals-context"
    , contextWindow := 1, maxOutputTokens := 1, thresholdBasisPoints := 10000
    , promptTokens := 1, requestTokens := 0 }
  , { name := "one-context-input-one-over-context"
    , contextWindow := 1, maxOutputTokens := 1, thresholdBasisPoints := 10000
    , promptTokens := 2, requestTokens := 0 }
  , { name := "output-one-below-context"
    , contextWindow := 1000, maxOutputTokens := 999, thresholdBasisPoints := 10000
    , promptTokens := 0, requestTokens := 0 }
  , { name := "output-equals-context"
    , contextWindow := 1000, maxOutputTokens := 1000, thresholdBasisPoints := 10000
    , promptTokens := 0, requestTokens := 0 }
  , { name := "output-one-above-context"
    , contextWindow := 1000, maxOutputTokens := 1001, thresholdBasisPoints := 10000
    , promptTokens := 0, requestTokens := 0 }
  , { name := "configured-threshold-budget-minus-one"
    , contextWindow := 10000, maxOutputTokens := 1000, thresholdBasisPoints := 7500
    , promptTokens := 7499, requestTokens := 0 }
  , { name := "configured-threshold-boundary"
    , contextWindow := 10000, maxOutputTokens := 1000, thresholdBasisPoints := 7500
    , promptTokens := 7500, requestTokens := 0 }
  , { name := "configured-threshold-one-over"
    , contextWindow := 10000, maxOutputTokens := 1000, thresholdBasisPoints := 7500
    , promptTokens := 7501, requestTokens := 0 }
  , { name := "deepseek-v4-flash-profile-safe-boundary"
    , contextWindow := 510976, maxOutputTokens := 393216, thresholdBasisPoints := 7500
    , promptTokens := 383232, requestTokens := 0 }
  , { name := "deepseek-v4-flash-profile-one-over"
    , contextWindow := 510976, maxOutputTokens := 393216, thresholdBasisPoints := 7500
    , promptTokens := 383233, requestTokens := 0 }
  , { name := "deepseek-v4-flash-observed-provider-rejection"
    , contextWindow := 512000, maxOutputTokens := 393216, thresholdBasisPoints := 7500
    , promptTokens := 118785, requestTokens := 0 }
  , { name := "incoming-request-crosses-boundary"
    , contextWindow := 10000, maxOutputTokens := 4000, thresholdBasisPoints := 7500
    , promptTokens := 7493, requestTokens := 8 }
  , { name := "output-reserves-entire-context-empty-input"
    , contextWindow := 1000, maxOutputTokens := 1000, thresholdBasisPoints := 7500
    , promptTokens := 0, requestTokens := 0 }
  , { name := "output-reserves-entire-context-one-token"
    , contextWindow := 1000, maxOutputTokens := 1000, thresholdBasisPoints := 7500
    , promptTokens := 1, requestTokens := 0 }
  , { name := "validated-summary-output-maximum"
    , contextWindow := 65536, maxOutputTokens := 32768, thresholdBasisPoints := 7500
    , promptTokens := 32768, requestTokens := 0 }
  , { name := "non-dyadic-threshold-57pct-boundary"
    , contextWindow := 10000, maxOutputTokens := 1000, thresholdBasisPoints := 5700
    , promptTokens := 5700, requestTokens := 0 }
  , { name := "non-dyadic-threshold-57pct-one-over"
    , contextWindow := 10000, maxOutputTokens := 1000, thresholdBasisPoints := 5700
    , promptTokens := 5701, requestTokens := 0 }
  , { name := "non-dyadic-threshold-69pct-boundary"
    , contextWindow := 10000, maxOutputTokens := 1000, thresholdBasisPoints := 6900
    , promptTokens := 6900, requestTokens := 0 }
  , { name := "non-dyadic-threshold-69pct-one-over"
    , contextWindow := 10000, maxOutputTokens := 1000, thresholdBasisPoints := 6900
    , promptTokens := 6901, requestTokens := 0 }
  , { name := "non-dyadic-threshold-29pct-large-window-boundary"
    , contextWindow := 200000, maxOutputTokens := 1000, thresholdBasisPoints := 2900
    , promptTokens := 58000, requestTokens := 0 }
  , { name := "non-dyadic-threshold-29pct-large-window-one-over"
    , contextWindow := 200000, maxOutputTokens := 1000, thresholdBasisPoints := 2900
    , promptTokens := 58001, requestTokens := 0 }
  ]

/-- A provider profile with no prior and no observations: one provider token
per estimated token, unanchored. -/
private def unitCalibration : PromptAssembly.ContextCalibration.State :=
  PromptAssembly.ContextCalibration.seed PromptAssembly.ContextCalibration.unitRatio []

def budgetCase (witness : BudgetWitness) : PromptAssemblyBudgetCase :=
  let configured := PromptAssembly.Budget.configuredThresholdBudget
    witness.contextWindow witness.thresholdBasisPoints
  let effective := PromptAssembly.Budget.effectiveInputBudget configured
    witness.contextWindow
  let inputTokens := witness.promptTokens + witness.requestTokens
  let outputTokens := PromptAssembly.Budget.effectiveOutputBudget inputTokens
    witness.contextWindow witness.maxOutputTokens
  { name := witness.name
  , contextWindow := witness.contextWindow
  , maxOutputTokens := witness.maxOutputTokens
  , thresholdBasisPoints := witness.thresholdBasisPoints
  , configuredThresholdBudget := configured
  , promptTokens := witness.promptTokens
  , requestTokens := witness.requestTokens
  , effectiveInputBudget := effective
  , effectiveOutputTokens := outputTokens
  , compactionInputBudget := PromptAssembly.Budget.compactionInputBudget
      witness.contextWindow witness.thresholdBasisPoints witness.maxOutputTokens
  , shouldCompact := (unitCalibration.admission inputTokens witness.contextWindow
      witness.thresholdBasisPoints witness.maxOutputTokens).isSome
  , providerSafe := decide
      (inputTokens + outputTokens ≤ witness.contextWindow)
  , canDispatch := decide (PromptAssembly.Budget.CanDispatch inputTokens
      witness.contextWindow witness.maxOutputTokens) }

def promptAssemblyBudgetCases : List PromptAssemblyBudgetCase :=
  budgetWitnesses.map budgetCase

structure TurnBudgetWitness where
  name : String
  contextWindow : Nat
  maxOutputTokens : Nat
  thresholdBasisPoints : Nat
  turnInputTokens : List Nat

private def turnBudgetWitnesses : List TurnBudgetWitness :=
  [ { name := "owned-loop-later-turn-crosses-budget"
    , contextWindow := 458752
    , maxOutputTokens := 393216
    , thresholdBasisPoints := 7500
    , turnInputTokens := [48000, 65536, 65537, 344064, 344065] }
  , { name := "owned-loop-every-turn-safe"
    , contextWindow := 10000
    , maxOutputTokens := 2000
    , thresholdBasisPoints := 7500
    , turnInputTokens := [1000, 4000, 7500] }
  , { name := "owned-loop-dispatch-capacity-boundaries"
    , contextWindow := 10000
    , maxOutputTokens := 1
    , thresholdBasisPoints := 10000
    , turnInputTokens := [9999, 10000, 10001] }
  , { name := "owned-loop-zero-configured-output"
    , contextWindow := 10000
    , maxOutputTokens := 0
    , thresholdBasisPoints := 7500
    , turnInputTokens := [0, 7499, 7500, 7501] }
  ]

def turnBudgetCase
    (witness : TurnBudgetWitness) : PromptAssemblyTurnBudgetCase :=
  let configured := PromptAssembly.Budget.configuredThresholdBudget
    witness.contextWindow witness.thresholdBasisPoints
  let effective := PromptAssembly.Budget.effectiveInputBudget configured
    witness.contextWindow
  { name := witness.name
  , contextWindow := witness.contextWindow
  , maxOutputTokens := witness.maxOutputTokens
  , thresholdBasisPoints := witness.thresholdBasisPoints
  , configuredThresholdBudget := configured
  , effectiveInputBudget := effective
  , compactionInputBudget := PromptAssembly.Budget.compactionInputBudget
      witness.contextWindow witness.thresholdBasisPoints witness.maxOutputTokens
  , turnInputTokens := witness.turnInputTokens
  , turnOutputTokens := witness.turnInputTokens.map fun inputTokens =>
      PromptAssembly.Budget.effectiveOutputBudget inputTokens witness.contextWindow
        witness.maxOutputTokens
  , turnShouldCompact := witness.turnInputTokens.map fun inputTokens =>
      (unitCalibration.admission inputTokens witness.contextWindow
        witness.thresholdBasisPoints witness.maxOutputTokens).isSome
  , turnCanDispatch := witness.turnInputTokens.map fun inputTokens =>
      decide (PromptAssembly.Budget.CanDispatch inputTokens witness.contextWindow
        witness.maxOutputTokens) }

def promptAssemblyTurnBudgetCases : List PromptAssemblyTurnBudgetCase :=
  turnBudgetWitnesses.map turnBudgetCase

/-- One compaction-trigger witness: the calibration state, a raw estimate
and the budget inputs. -/
structure PromptAssemblyCompactionTriggerCase where
  name : String
  contextWindow : Nat := 1000000
  maxOutputTokens : Nat := 32000
  thresholdBasisPoints : Nat := 7500
  priorBasisPoints : Nat := 10000
  seededObservations : List Nat := []
  /-- Provider counts observed after seeding, as (provider, estimate). -/
  observed : List (Nat × Nat) := []
  anchor : Option PromptAssembly.ContextCalibration.Anchor := none
  invalidate : Bool := false
  rawInputTokens : Nat

private def triggerWitnesses : List PromptAssemblyCompactionTriggerCase :=
  [ { name := "unit-prior-below-budget", rawInputTokens := 700000 }
  , { name := "unit-prior-at-budget", rawInputTokens := 750000 }
  , { name := "unit-prior-one-over-budget", rawInputTokens := 750001 }
  , { name := "claude-prior-live-overflow", priorBasisPoints := 18000
    , rawInputTokens := 561000 }
  , { name := "claude-prior-below-budget", priorBasisPoints := 18000
    , rawInputTokens := 416666 }
  , { name := "prior-clamped-high", priorBasisPoints := 90000
    , rawInputTokens := 200000 }
  , { name := "prior-clamped-low", priorBasisPoints := 1, rawInputTokens := 750001 }
  , { name := "observation-raises-at-once", observed := [(160000, 100000)]
    , rawInputTokens := 500000 }
  , { name := "lower-observation-keeps-the-window-max"
    , seededObservations := [17000], observed := [(110000, 100000)]
    , rawInputTokens := 450000 }
  , { name := "high-observation-ages-out-after-the-window"
    , seededObservations := [30000, 11000, 11000, 11000, 11000, 11000, 11000, 11000]
    , observed := [(110000, 100000)], rawInputTokens := 650000 }
  , { name := "unusable-observation-ignored", observed := [(0, 100000), (100000, 0)]
    , rawInputTokens := 700000 }
  , { name := "malformed-usage-clamped", observed := [(1000000, 1)]
    , rawInputTokens := 100000 }
  , { name := "anchor-puts-the-request-over"
    , priorBasisPoints := 12000
    , anchor := some { input := 740000, output := 4000, estimated := 600000 }
    , rawInputTokens := 610000 }
  , { name := "anchor-counts-the-response-once"
    , anchor := some { input := 700000, output := 20000, estimated := 600000 }
    , rawInputTokens := 620000 }
  , { name := "anchor-below-calibrated-floor"
    , priorBasisPoints := 30000
    , anchor := some { input := 100000, output := 0, estimated := 60000 }
    , rawInputTokens := 260000 }
  , { name := "reduced-request-drops-the-anchor"
    , anchor := some { input := 900000, output := 0, estimated := 600000 }
    , rawInputTokens := 400000 }
  , { name := "invalidated-anchor-is-calibrated-only"
    , anchor := some { input := 900000, output := 0, estimated := 600000 }
    , invalidate := true, rawInputTokens := 610000 }
  , { name := "output-reserve-binds-below-threshold"
    , contextWindow := 200000, maxOutputTokens := 32000, thresholdBasisPoints := 9500
    , rawInputTokens := 168001 }
  , { name := "unbounded-output-reserves-a-quarter"
    , contextWindow := 128000, maxOutputTokens := 1000000000, thresholdBasisPoints := 10000
    , rawInputTokens := 96001 }
  , { name := "provider-limit-window", contextWindow := 1000, maxOutputTokens := 100
    , thresholdBasisPoints := 7500, priorBasisPoints := 20000, rawInputTokens := 376 }
  ]

def promptAssemblyCompactionTriggerCases : List PromptAssemblyCompactionTriggerCase :=
  triggerWitnesses

def promptAssemblyClaudeMapWitnesses : List (List String × List PromptAssembly.ClaudeMap.Block) :=
  [ ([], [.text])
  , (["echo"], [.toolUse 1 "echo"])
  , (["bash"], [.toolUse 1 "Bash"])
  , ([], [.toolUse 1 "echo"])
  , (["echo"], [.toolUse 1 "echo", .toolUse 1 "echo"])
  ]

structure PromptAssemblyClaudeBodyCase where
  name : String
  /-- The model name the case sends; its facts are `facts`. -/
  model : String
  /-- The text of the history's first user message, which the version fingerprint hashes. -/
  firstUserText : String
  origin : PromptAssembly.ClaudeOrigin.Origin
  promptId : String
  /-- `system[0]`; `claudeFingerprintPlaceholder` stands for the SHA-256 fingerprint of
  `firstUserText`, which the Rust attribution owner computes. -/
  attribution : String
  preamble : Option String
  rows : List String
  tools : List String
  system : List String
  systemMarked : List Bool
  toolsPresent : Bool
  supportedEfforts : Option (List String) := none
  effort : Option String := none
  selectedEffort : Option String := none
  facts : PromptAssembly.ClaudeBody.ModelFacts
  request : PromptAssembly.ClaudeBody.Request
  decision : PromptAssembly.ClaudeBody.Decision
  deriving Repr

private def msgTag : PromptAssembly.ClaudeMap.Msg → String
  | .system t => "system:" ++ t
  | .other tag => "other:" ++ tag

def claudeFingerprintPlaceholder : String := "{fingerprint}"

def claudeBodyPromptId : String := "0f8e9a3c-1b2d-4c5e-8f90-a1b2c3d4e5f6"

def claudeBodyOrigin : PromptAssembly.ClaudeOrigin.Origin :=
  { cause := .client, rootClient := true, scheduled := false, kind := .turn,
    appendsSystemPrompt := false }

private def isUserRow : PromptAssembly.ClaudeMap.Msg → Bool
  | .other "user" => true
  | _ => false

private def claudeBodyCase (name : String) (preamble : Option String)
    (rows : List PromptAssembly.ClaudeMap.Msg) (tools : List String)
    (supported : Option (List String) := none) (effort : Option String := none) :
    PromptAssemblyClaudeBodyCase :=
  let (sys, _) := PromptAssembly.ClaudeMap.splitSystem rows
  let origin := claudeBodyOrigin
  let mode := PromptAssembly.ClaudeOrigin.wireMode origin
  let position := PromptAssembly.ClaudeOrigin.turnPosition origin (rows.filter isUserRow).length false
  let attribution := PromptAssembly.ClaudeAttribution.header
    { version := "2.1.311", fingerprint := claudeFingerprintPlaceholder, entrypoint := mode.entrypoint,
      provider := .firstParty, firstPartyBaseUrl := true, workload := mode.workload,
      subagent := mode.subagent, promptId := some claudeBodyPromptId,
      turnOrigin := PromptAssembly.ClaudeOrigin.turnOrigin origin,
      promptIndex := position.map (·.1), turnIndex := position.map (·.2) }
  let blocks := PromptAssembly.ClaudeMap.systemBlocks
    (attribution :: PromptAssembly.ClaudeOrigin.identity origin :: (preamble.toList ++ sys))
  let selected := PromptAssembly.ClaudeMap.selectedEffort supported effort
  let request := PromptAssembly.ClaudeBody.interactiveTurn selected
  { name := name
  , model := "claude-sonnet-5"
  , firstUserText := "hi"
  , origin := origin
  , promptId := claudeBodyPromptId
  , attribution := attribution
  , preamble := preamble
  , rows := rows.map msgTag
  , tools := tools
  , system := blocks.map (·.text)
  , systemMarked := blocks.map (·.marked)
  , toolsPresent := (PromptAssembly.ClaudeMap.toolsField tools).isSome
  , supportedEfforts := supported
  , effort := effort
  , selectedEffort := selected
  , facts := PromptAssembly.ClaudeBody.sonnet5
  , request := request
  , decision := PromptAssembly.ClaudeBody.evaluate PromptAssembly.ClaudeBody.sonnet5 request }

def promptAssemblyClaudeBodyCases : List PromptAssemblyClaudeBodyCase :=
  [ claudeBodyCase "identity-only" none [.other "user"] []
  , claudeBodyCase "preamble-after-identity" (some "You are helpful.") [.other "user"] ["echo"]
  , claudeBodyCase "system-rows-follow-preamble" (some "P")
      [.system "S1", .other "user", .system "S2", .other "assistant"] ["echo"]
  , claudeBodyCase "system-rows-without-preamble" none
      [.system "workspace context", .other "user"] []
  , claudeBodyCase "empty-tools-sent-as-empty-list" (some "P") [.other "user"] []
  , claudeBodyCase "two-tools-present" none [.other "user"] ["echo", "list_files"]
  , claudeBodyCase "empty-preamble-and-rows-dropped" (some "")
      [.system "", .other "user", .system "S1"] []
  , claudeBodyCase "second-prompt-advances-the-indices" none
      [.other "user", .other "assistant", .other "user"] []
  ]
  ++ ([none, some "low", some "medium", some "high", some "xhigh", some "max", some "ultra"].map fun effort =>
    claudeBodyCase ("effort-" ++ effort.getD "absent") none [.other "user"] []
      (some ["low", "medium", "high", "xhigh", "max"]) effort)
  ++ [claudeBodyCase "effort-unknown-metadata" none [.other "user"] [] none (some "high")]

structure PromptAssemblyClaudeAttributionCase where
  name : String
  fields : PromptAssembly.ClaudeAttribution.Fields
  header : String
  deriving Repr

private def attributionCase (name : String) (fields : PromptAssembly.ClaudeAttribution.Fields) :
    PromptAssemblyClaudeAttributionCase :=
  { name, fields, header := PromptAssembly.ClaudeAttribution.header fields }

private def firstPartyFields : PromptAssembly.ClaudeAttribution.Fields :=
  { version := "2.1.311", fingerprint := "7f3", entrypoint := "cli",
    provider := .firstParty, firstPartyBaseUrl := true }

def promptAssemblyClaudeAttributionCases : List PromptAssemblyClaudeAttributionCase :=
  [ attributionCase "first_party_minimal" firstPartyFields
  , attributionCase "first_party_every_field"
      { firstPartyFields with
        workload := some "cron", subagent := true,
        previousRequestId := some "req_011CVz9-Ab_c",
        promptId := some "0f8e9a3c-1b2d-4c5e-8f90-a1b2c3d4e5f6",
        turnOrigin := some "user", promptIndex := some 3, turnIndex := some 2,
        project := some ("claude_proj_01ABCDEFGHJKLMNPQRSTUVWX", "user") }
  , attributionCase "first_party_invalid_fields_dropped"
      { firstPartyFields with
        previousRequestId := some "request_1", promptId := some "not-a-uuid",
        turnOrigin := some "User", promptIndex := some 0, turnIndex := some 0,
        project := some ("claude_proj_01ABCDEFGHJKLMNPQRSTUVWX", "team") }
  , attributionCase "uppercase_prompt_id_accepted"
      { firstPartyFields with promptId := some "0F8E9A3C-1B2D-4C5E-8F90-A1B2C3D4E5F6" }
  , attributionCase "request_id_over_36_chars_dropped"
      { firstPartyFields with previousRequestId := some "req_0123456789012345678901234567890123456" }
  , attributionCase "index_bounds"
      { firstPartyFields with promptIndex := some 10000000, turnIndex := some 10000001 }
  , attributionCase "empty_workload_omitted" { firstPartyFields with workload := some "" }
  , attributionCase "custom_base_url_keeps_build_fields_only"
      { firstPartyFields with
        firstPartyBaseUrl := false, previousRequestId := some "req_abc",
        gateway := some "env" }
  , attributionCase "vertex_keeps_cch"
      { firstPartyFields with provider := .vertex, previousRequestId := some "req_abc" }
  , attributionCase "bedrock_subagent"
      { firstPartyFields with provider := .bedrock, entrypoint := "sdk-cli", subagent := true }
  , attributionCase "gateway_vouched" { firstPartyFields with provider := .gateway, gateway := some "1" }
  ]

structure PromptAssemblyClaudeOriginCase where
  name : String
  origin : PromptAssembly.ClaudeOrigin.Origin
  mode : PromptAssembly.ClaudeOrigin.WireMode
  identity : String
  turnOrigin : Option String
  /-- `turnPosition` for three prompt rows and a position that was not lost. -/
  position : Option (Nat × Nat)
  deriving Repr

open PromptAssembly.ClaudeOrigin in
def claudeOriginCauseName : Cause → String
  | .client => "client"
  | .agentNew => "agent_new"
  | .taskTrigger => "task_trigger"
  | .pluginJob => "plugin_job"

open PromptAssembly.ClaudeOrigin in
def claudeOriginKindName : Kind → String
  | .turn => "turn"
  | .compaction => "compaction"
  | .title => "title"
  | .oneShot => "one_shot"

open PromptAssembly.ClaudeOrigin in
/-- Every origin: the mapping is total over a finite input, so the cases are
exhaustive rather than sampled. -/
def promptAssemblyClaudeOriginCases : List PromptAssemblyClaudeOriginCase := Id.run do
  let mut cases : List PromptAssemblyClaudeOriginCase := []
  for cause in [Cause.client, .agentNew, .taskTrigger, .pluginJob] do
    for rootClient in [true, false] do
      for scheduled in [false, true] do
        for kind in [Kind.turn, .compaction, .title, .oneShot] do
          for appends in [false, true] do
            let origin : Origin := { cause, rootClient, scheduled, kind, appendsSystemPrompt := appends }
            let name := s!"{claudeOriginCauseName cause}-{if rootClient then "root_client" else "root_other"}-"
              ++ s!"{if scheduled then "scheduled" else "unscheduled"}-{claudeOriginKindName kind}-"
              ++ s!"{if appends then "appends" else "bare"}"
            let entry : PromptAssemblyClaudeOriginCase :=
              { name := name, origin := origin, mode := wireMode origin
              , identity := identity origin, turnOrigin := turnOrigin origin
              , position := turnPosition origin 3 false }
            cases := cases ++ [entry]
  return cases

structure PromptAssemblyClaudeFieldCase where
  name : String
  facts : PromptAssembly.ClaudeBody.ModelFacts
  request : PromptAssembly.ClaudeBody.Request
  decision : PromptAssembly.ClaudeBody.Decision
  deriving Repr

open PromptAssembly.ClaudeBody in
/-- Representative model fact sets: an always-thinking adaptive model, a
temperature-free adaptive model that caps effort when thinking is off, an
adaptive model with a default and a `max` effort, a budget model with effort,
a budget model without effort, and a model without thinking. -/
def claudeFieldFactSets : List (String × ModelFacts) :=
  [ ("opus55", { adaptive := true, alwaysThinks := true, thinkingSupported := true
                 rejectsDisabled := true, acceptsTemperature := false, effortCapable := true
                 maxEffort := true, xhighEffort := true, capsEffortWhenDisabled := false
                 perTurnEffort := true, outputDefault := 128000, outputUpper := 128000
                 defaultEffort := some "medium" })
  , ("opus5", { adaptive := true, alwaysThinks := false, thinkingSupported := true
                rejectsDisabled := false, acceptsTemperature := false, effortCapable := true
                maxEffort := true, xhighEffort := true, capsEffortWhenDisabled := true
                perTurnEffort := false, outputDefault := 64000, outputUpper := 128000
                defaultEffort := some "high" })
  , ("sonnet46", { adaptive := true, alwaysThinks := false, thinkingSupported := true
                   rejectsDisabled := false, acceptsTemperature := true, effortCapable := true
                   maxEffort := true, xhighEffort := false, capsEffortWhenDisabled := false
                   perTurnEffort := false, outputDefault := 32000, outputUpper := 128000
                   defaultEffort := none })
  , ("opus45", { adaptive := false, alwaysThinks := false, thinkingSupported := true
                 rejectsDisabled := false, acceptsTemperature := true, effortCapable := true
                 maxEffort := false, xhighEffort := false, capsEffortWhenDisabled := false
                 perTurnEffort := false, outputDefault := 32000, outputUpper := 64000
                 defaultEffort := none })
  , ("haiku45", { adaptive := false, alwaysThinks := false, thinkingSupported := true
                  rejectsDisabled := false, acceptsTemperature := true, effortCapable := false
                  maxEffort := false, xhighEffort := false, capsEffortWhenDisabled := false
                  perTurnEffort := false, outputDefault := 32000, outputUpper := 64000
                  defaultEffort := none })
  , ("claude3", { adaptive := false, alwaysThinks := false, thinkingSupported := false
                  rejectsDisabled := false, acceptsTemperature := true, effortCapable := false
                  maxEffort := false, xhighEffort := false, capsEffortWhenDisabled := false
                  perTurnEffort := false, outputDefault := 8192, outputUpper := 8192
                  defaultEffort := none }) ]

open PromptAssembly.ClaudeBody in
def claudeFieldBaseRequest : Request :=
  { thinking := .adaptive, maxTokensOverride := none, requestedEffort := none
    firstParty := true, firstPartyDefaultUrl := true, experimentalBetasDisabled := false
    agentic := true, fork := false, displayUpdates := true, contextManagementBeta := true
    perTurnControlBeta := true, previousMessageId := none }

open PromptAssembly.ClaudeBody in
def claudeFieldThinkingConfigs : List (String × ThinkingConfig) :=
  [ ("adaptive", .adaptive), ("disabled", .disabled false), ("mechanical", .disabled true)
  , ("enabled_default", .enabled none), ("enabled_4000", .enabled (some 4000))
  , ("enabled_100", .enabled (some 100)), ("enabled_huge", .enabled (some 1000000)) ]

open PromptAssembly.ClaudeBody in
private def claudeFieldCase (name : String) (facts : ModelFacts) (request : Request) :
    PromptAssemblyClaudeFieldCase :=
  { name, facts, request, decision := evaluate facts request }

open PromptAssembly.ClaudeBody in
/-- Every thinking config against every fact set with each override and each
requested effort, then the request flags against the decisions they gate. -/
def promptAssemblyClaudeFieldCases : List PromptAssemblyClaudeFieldCase := Id.run do
  let mut cases := []
  for (fname, facts) in claudeFieldFactSets do
    for (tname, thinking) in claudeFieldThinkingConfigs do
      for (oname, override) in [("none", none), ("500", some 500), ("2000", some 2000), ("zero", some 0)] do
        let request := { claudeFieldBaseRequest with thinking, maxTokensOverride := override }
        cases := cases ++ [claudeFieldCase s!"{fname}-{tname}-override_{oname}" facts request]
      for effort in ["low", "xhigh", "max", "ultra"] do
        let request := { claudeFieldBaseRequest with thinking, requestedEffort := some effort }
        cases := cases ++ [claudeFieldCase s!"{fname}-{tname}-effort_{effort}" facts request]
  let some (_, opus) := claudeFieldFactSets.head? | return cases
  for firstParty in [true, false] do
    for url in [true, false] do
      for disabled in [false, true] do
        for (aname, agentic, fork) in [("neither", false, false), ("agentic", true, false), ("fork", false, true)] do
          for previous in [none, some "msg_01"] do
            let request := { claudeFieldBaseRequest with
              firstParty, firstPartyDefaultUrl := url, experimentalBetasDisabled := disabled
              agentic, fork, previousMessageId := previous }
            cases := cases ++ [claudeFieldCase
              s!"diagnostics-fp{firstParty}-url{url}-nobetas{disabled}-{aname}-prev{previous.isSome}" opus request]
  for (fname, facts) in claudeFieldFactSets do
    for (tname, thinking) in claudeFieldThinkingConfigs.take 4 do
      for firstParty in [true, false] do
        for display in [true, false] do
          for context in [true, false] do
            for perTurn in [true, false] do
              let request := { claudeFieldBaseRequest with
                thinking, firstParty, displayUpdates := display, contextManagementBeta := context
                perTurnControlBeta := perTurn }
              cases := cases ++ [claudeFieldCase
                s!"gates-{fname}-{tname}-fp{firstParty}-display{display}-context{context}-perturn{perTurn}" facts request]
  return cases

structure PromptAssemblyClaudeFieldRowCase where
  name : String
  isUser : List Bool
  index : Option Nat
  deriving Repr

/-- Every sequence of up to four messages, user or not. -/
def promptAssemblyClaudeFieldRowCases : List PromptAssemblyClaudeFieldRowCase :=
  let sequences : Nat → List (List Bool) := fun n =>
    (List.range (2 ^ n)).map fun bits => (List.range n).map fun i => bits / 2 ^ i % 2 == 1
  (List.range 5).flatMap fun n => (sequences n).map fun isUser =>
    { name := s!"roles-{String.intercalate "" (isUser.map fun u => if u then "u" else "a")}"
      isUser, index := PromptAssembly.ClaudeBody.rowIndex isUser }

structure PromptAssemblyClaudeCacheCase where
  name : String
  caching : Bool
  skipWrite : Bool
  subscriber : Bool
  mainThread : Bool
  usingOverage : Bool
  messages : List PromptAssembly.ClaudeCache.Message
  placed : List PromptAssembly.ClaudeCache.Placed
  ttl : PromptAssembly.ClaudeCache.Ttl
  deriving Repr

private def cacheCase (name : String) (messages : List PromptAssembly.ClaudeCache.Message)
    (caching : Bool := true) (skipWrite : Bool := false) (subscriber : Bool := true)
    (mainThread : Bool := true) (usingOverage : Bool := false) : PromptAssemblyClaudeCacheCase :=
  { name, caching, skipWrite, subscriber, mainThread, usingOverage, messages,
    placed := PromptAssembly.ClaudeCache.place caching skipWrite messages,
    ttl := PromptAssembly.ClaudeCache.ttl subscriber mainThread usingOverage }

structure PromptAssemblyClaudeImageCase where
  name : String
  images : List PromptAssembly.ClaudeImages.RequestImage
  deriving Repr

open PromptAssembly.ClaudeImages in
def promptAssemblyClaudeImageCases : List PromptAssemblyClaudeImageCase :=
  let user (w h : Nat) : RequestImage := ⟨.user, w, h⟩
  let tool (w h : Nat) : RequestImage := ⟨.tool, w, h⟩
  [ ⟨"user_image_sent", [user 640 480]⟩
  , ⟨"user_image_over_max_side", [tool 10 10, user 9000 4000]⟩
  , ⟨"tool_image_over_max_side", [user 10 10, tool 4000 9000]⟩
  , ⟨"unread_size_counts", [user 0 0, tool 0 0]⟩
  , ⟨"oldest_user_image_over_count", user 10 10 :: List.replicate 100 (tool 10 10)⟩
  , ⟨"oldest_tool_image_over_count", tool 10 10 :: List.replicate 100 (user 10 10)⟩
  , ⟨"older_large_user_image_with_many", user 3000 1000 :: List.replicate 20 (tool 10 10)⟩
  , ⟨"older_images_after_a_kept_large_one",
      [user 10 10, tool 10 10, user 3000 3000] ++ List.replicate 19 (tool 10 10)⟩
  , ⟨"interleaved_origins", [user 10 10, tool 9000 1, user 1 9001, tool 1 1]⟩ ]

open PromptAssembly.ClaudeCache in
def promptAssemblyClaudeCacheCases : List PromptAssemblyClaudeCacheCase :=
  [ cacheCase "user_text_tail_marked" [⟨.user, .str "hi"⟩]
  , cacheCase "user_blocks_last_marked"
      [⟨.user, .blocks [.text "a", .other "tool_result"]⟩]
  , cacheCase "blank_user_text_dropped_everywhere"
      [⟨.user, .blocks [.text " ", .text "a"]⟩, ⟨.assistant, .str "ok"⟩,
       ⟨.user, .blocks [.text "\n\t"]⟩]
  , cacheCase "assistant_thinking_tail_skipped"
      [⟨.user, .str "q"⟩, ⟨.assistant, .blocks [.text "a", .thinking]⟩]
  , cacheCase "assistant_tool_use_tail_marked"
      [⟨.user, .str "q"⟩, ⟨.assistant, .blocks [.thinking, .other "tool_use"]⟩]
  , cacheCase "assistant_empty_text_tail_skipped"
      [⟨.user, .str "q"⟩, ⟨.assistant, .blocks [.text ""]⟩]
  , cacheCase "assistant_whitespace_text_tail_marked"
      [⟨.user, .str "q"⟩, ⟨.assistant, .blocks [.text " "]⟩]
  , cacheCase "assistant_fallback_tail_skipped"
      [⟨.user, .str "q"⟩, ⟨.assistant, .blocks [.text "a", .fallback]⟩]
  , cacheCase "skip_write_marks_previous"
      [⟨.user, .str "q"⟩, ⟨.assistant, .blocks [.other "tool_use"]⟩,
       ⟨.user, .blocks [.other "tool_result"]⟩] (skipWrite := true)
  , cacheCase "caching_off_marks_nothing" [⟨.user, .str "q"⟩] (caching := false)
  , cacheCase "empty_user_blocks_unmarked" [⟨.user, .blocks []⟩]
  , cacheCase "unicode_space_is_blank"
      [⟨.user, .blocks [.text "\u00A0\u2028", .other "image"]⟩]
  , cacheCase "subagent_keeps_five_minutes" [⟨.user, .str "q"⟩] (mainThread := false)
  , cacheCase "overage_keeps_five_minutes" [⟨.user, .str "q"⟩] (usingOverage := true)
  , cacheCase "api_key_keeps_five_minutes" [⟨.user, .str "q"⟩] (subscriber := false)
  , cacheCase "per_turn_effort_row_is_skipped"
      [⟨.user, .str "q"⟩, ⟨.system, .blocks []⟩]
  , cacheCase "per_turn_effort_row_is_skipped_on_skip_write"
      [⟨.user, .str "q"⟩, ⟨.assistant, .str "a"⟩, ⟨.user, .str "r"⟩, ⟨.system, .blocks []⟩]
      (skipWrite := true)
  ]

def promptAssemblyClaudeStreamWitnesses :
    List (List String × List PromptAssembly.ClaudeMap.StreamEvent) :=
  [ ([], [.text "hi"])
  , (["echo"], [.start 1 "echo" (some "{}"), .delta "{\"text\":", .delta " \"hi\"}", .stop])
  , (["echo"], [.start 1 "echo" (some "{\"a\":1}"), .stop])
  , (["echo"], [.start 1 "echo" none, .stop])
  , (["echo"], [.start 1 "echo" none, .start 2 "echo" none, .stop])
  , (["echo"], [.start 1 "echo" none, .stop, .start 1 "echo" none, .stop])
  , (["bash"], [.start 1 "Bash" none, .stop])
  , ([], [.start 1 "echo" none, .stop])
  , (["echo"], [.start 1 "echo" none, .delta "{}"])
  , (["echo", "list_files"],
      [.start 1 "echo" none, .delta "{}", .stop, .text "then", .start 2 "list_files" none,
       .delta "{\"path\":\".\"}", .stop])
  ]

def promptAssemblyClaudeThinkingStreamWitnesses :
    List (List String × List PromptAssembly.ClaudeMap.StreamEvent) :=
  [ ([], [.thinkingStart 0 "", .thinkingDelta 0 "考", .thinkingDelta 0 "慮",
       .signatureDelta 0 "署", .signatureDelta 0 "名", .contentStop 0])
  , ([], [.thinkingStart 0 "初", .thinkingDelta 0 "続", .signatureDelta 0 "sig", .contentStop 0])
  , ([], [.thinkingStart 0 "", .signatureDelta 0 "signature", .contentStop 0])
  , (["echo"], [.redactedStart 0 "opaque", .contentStop 0, .start 1 "echo" none, .delta "{}", .stop])
  , ([], [.thinkingStart 0 "", .thinkingDelta 0 "thinking", .contentStop 0])
  , ([], [.thinkingStart 0 "", .signatureDelta 1 "sig"])
  , ([], [.thinkingStart 0 "", .signatureDelta 0 "sig", .contentStop 0, .redactedStart 0 "opaque"])
  , ([], [.thinkingStart 0 "", .text "not-this-block"])
  , (["echo"], [.start 1 "echo" none, .text "not-this-block"])
  , ([], [.thinkingStart 0 "", .signatureDelta 0 "sig", .thinkingDelta 0 "late"])
  , ([], [.thinkingStart 0 "", .signatureDelta 0 "sig"])
  , ([], [.redactedStart 0 "opaque"])
  ]

structure PromptAssemblyClaudeReplayCase where
  name : String
  blocks : List (CanonicalOutput.MessageBlock (List UInt8))
  outcome : String
  replay : List PromptAssembly.ClaudeMap.ReplayBlock
  deriving Repr

private def claudeReplayCase (name : String)
    (blocks : List (CanonicalOutput.MessageBlock (List UInt8))) :
    PromptAssemblyClaudeReplayCase :=
  match PromptAssembly.ClaudeMap.replayBlocks blocks with
  | .ok replay => { name, blocks, outcome := "ok", replay }
  | .error error =>
      { name, blocks, outcome := PromptAssembly.ClaudeMap.errorName error, replay := [] }

private def utf8Bytes (value : String) : List UInt8 := value.toUTF8.data.toList

def promptAssemblyClaudeReplayCases : List PromptAssemblyClaudeReplayCase :=
  [ claudeReplayCase "ordered-signed-redacted-tool"
      [.reasoning none [.text (utf8Bytes "考慮") (some "署名"),
                        .redacted (utf8Bytes "opaque")],
       .toolCall 1 "call-1" none "echo" (utf8Bytes "{}") none none]
  , claudeReplayCase "streamed-signed-redacted-tool"
      [.reasoning none [.text (utf8Bytes "考慮") (some "署名")],
       .reasoning none [.redacted (utf8Bytes "opaque")],
       .toolCall 1 "call-1" none "echo" (utf8Bytes "{}") none none]
  , claudeReplayCase "empty-text-with-signature"
      [.reasoning none [.text [] (some "signature")]]
  , claudeReplayCase "empty-ordinary-text-omitted"
      [.text []]
  , claudeReplayCase "assistant-image-rejected"
      [.media { kind := .image, data := .unknown }]
  , claudeReplayCase "provider-tool-id-over-call-id"
      [.toolCall 1 "provider-tool-id" (some "internal-call-id") "echo"
        (utf8Bytes "{}") none none]
  , claudeReplayCase "two-signed-parts-in-order"
      [.reasoning none [.text (utf8Bytes "first") (some "sig-1"),
                        .text (utf8Bytes "second") (some "sig-2")]]
  , claudeReplayCase "unsigned-rejected"
      [.reasoning none [.text (utf8Bytes "thinking") none]]
  , claudeReplayCase "empty-signature-rejected"
      [.reasoning none [.text [] (some "")]]
  , claudeReplayCase "empty-redacted-rejected"
      [.reasoning none [.redacted []]]
  , claudeReplayCase "encrypted-is-not-redacted"
      [.reasoning none [.encrypted (utf8Bytes "opaque")]]
  , claudeReplayCase "summary-is-not-signed"
      [.reasoning none [.summary (utf8Bytes "summary")]]
  ]


private def labeled (label : String) (payload : List UInt8) : List UInt8 :=
  utf8Bytes (label ++ ":") ++ payload

private def partItem : CanonicalOutput.ReasoningPart (List UInt8) → List UInt8
  | .text payload signature => labeled "thinking" (payload ++ utf8Bytes ("|" ++ signature.getD ""))
  | .encrypted payload => labeled "encrypted" payload
  | .redacted payload => labeled "redacted" payload
  | .summary payload => labeled "summary" payload

private def ordinaryBlock : CanonicalOutput.MessageBlock (List UInt8) → List UInt8
  | .text payload => labeled "text" payload
  | .reasoning _ _ => labeled "reasoning" []
  | .toolCall _ id _ name arguments _ _ => labeled ("tool_use:" ++ id ++ ":" ++ name) arguments
  | .toolResult _ id _ _ => labeled "tool_result" (utf8Bytes id)
  | .media _ => labeled "media" []

def replayCaseAssemble (wire : PromptAssembly.ClaudeMap.ReplayWire) (context : List UInt8)
    (rows : List PromptAssembly.ClaudeMap.TaggedReplayRow) :
    List PromptAssembly.ClaudeMap.ReplayFlatItem :=
  .ordinary (labeled "context" context) :: rows.flatMap fun row =>
    let blocks : List PromptAssembly.ClaudeMap.ReplayFlatItem := row.blocks.flatMap fun block =>
      match block with
      | .reasoning _ parts =>
          match wire with
          | .claudeMessages => parts.map fun part => .reasoning (partItem part)
          | .responses => [.reasoning (parts.flatMap partItem)]
      | .text payload => if payload.isEmpty then [] else [.ordinary (ordinaryBlock (.text payload))]
      | other => [.ordinary (ordinaryBlock other)]
    match wire, blocks with
    | _, [] => []
    | .claudeMessages, _ =>
        .ordinary (labeled "message" (utf8Bytes (row.physicalHeader.getD "user"))) :: blocks
    | .responses, _ => blocks

structure PromptAssemblyClaudeCheckpointResolution where
  tag : PromptAssembly.ClaudeMap.ReplayTag
  evidence : PromptAssembly.ClaudeMap.ResolvedReplayEvidence
  deriving Repr

structure PromptAssemblyClaudeCheckpointCase where
  name : String
  required : List PromptAssembly.ClaudeMap.ReplayTag
  rows : List PromptAssembly.ClaudeMap.TaggedReplayRow
  split : Nat
  carrierIds : List String
  resolutions : List PromptAssemblyClaudeCheckpointResolution
  outcome : String
  prefixRows : List PromptAssembly.ClaudeMap.TaggedReplayRow
  retained : List PromptAssembly.ClaudeMap.TaggedReplayRow
  replay : List (List PromptAssembly.ClaudeMap.ReplayBlock)
  deriving Repr

private def checkpointCase (name : String)
    (required : List PromptAssembly.ClaudeMap.ReplayTag)
    (rows : List PromptAssembly.ClaudeMap.TaggedReplayRow) (split : Nat)
    (carrierIds : List String)
    (resolutions : List PromptAssemblyClaudeCheckpointResolution) :
    PromptAssemblyClaudeCheckpointCase :=
  match PromptAssembly.ClaudeMap.prepareReplayCheckpoint required rows split with
  | .error error =>
      { name, required, rows, split, carrierIds, resolutions,
        outcome := PromptAssembly.ClaudeMap.errorName error,
        prefixRows := [], retained := [], replay := [] }
  | .ok checkpoint =>
      match PromptAssembly.ClaudeMap.restoreContiguousReplay checkpoint with
      | .error error =>
          { name, required, rows, split, carrierIds, resolutions,
            outcome := PromptAssembly.ClaudeMap.errorName error,
            prefixRows := checkpoint.prefixRows, retained := checkpoint.retained,
            replay := [] }
      | .ok replay =>
          { name, required, rows, split, carrierIds, resolutions,
            outcome := "ok", prefixRows := checkpoint.prefixRows,
            retained := checkpoint.retained, replay }

private def checkpointTag (turn : Nat) : PromptAssembly.ClaudeMap.ReplayTag :=
  { request := 7, source := .provider 2 turn 1 }

private def checkpointRow (tag : Option PromptAssembly.ClaudeMap.ReplayTag)
    (value : String) : PromptAssembly.ClaudeMap.TaggedReplayRow :=
  { source := tag, physicalHeader := tag.map fun _ => "header",
    blockIndices := [0, 1],
    blocks := [.reasoning none [.text (utf8Bytes value) (some ("sig-" ++ value))],
      .toolCall 9 ("tool-" ++ value) none "echo" (utf8Bytes "{}") none none] }

private def checkpointEvidence (turn : Nat) (value : String) :
    PromptAssemblyClaudeCheckpointResolution :=
  let reasoning := PromptAssembly.ClaudeMap.reasoningProjection
    (checkpointRow (some (checkpointTag turn)) value).blocks
  { tag := checkpointTag turn,
    evidence := PromptAssembly.ClaudeMap.ResolvedReplayEvidence.mk .acceptedProvider
      reasoning { family := "claude", endpoint := "messages" } .claudeMessages
      "header" true
        (some (replayCaseAssemble .claudeMessages (utf8Bytes "system+tools") [])) }

def promptAssemblyClaudeCheckpointCases : List PromptAssemblyClaudeCheckpointCase :=
  let first := checkpointRow (some (checkpointTag 1)) "first"
  let second := checkpointRow (some (checkpointTag 2)) "second"
  let middle : PromptAssembly.ClaudeMap.TaggedReplayRow :=
    { source := some (checkpointTag 2), physicalHeader := some "header",
      blockIndices := [0],
      blocks := [.reasoning none [.text (utf8Bytes "middle") (some "sig-middle")]] }
  let middleEvidence : PromptAssemblyClaudeCheckpointResolution :=
    { tag := checkpointTag 2,
      evidence := PromptAssembly.ClaudeMap.ResolvedReplayEvidence.mk .acceptedProvider
        (PromptAssembly.ClaudeMap.reasoningProjection middle.blocks)
        { family := "claude", endpoint := "messages" } .claudeMessages
        "header" true
        (some (replayCaseAssemble .claudeMessages (utf8Bytes "system+tools") [])) }
  let thirdEvidence : PromptAssemblyClaudeCheckpointResolution :=
    { tag := checkpointTag 3,
      evidence := PromptAssembly.ClaudeMap.ResolvedReplayEvidence.mk .acceptedProvider
        (PromptAssembly.ClaudeMap.reasoningProjection second.blocks)
        { family := "claude", endpoint := "messages" } .claudeMessages
        "header" true
        (some (replayCaseAssemble .claudeMessages (utf8Bytes "system+tools") [])) }
  let old := checkpointRow none "old"
  let unsignedFirst : PromptAssembly.ClaudeMap.TaggedReplayRow :=
    { first with blocks :=
      [.reasoning none [.text (utf8Bytes "first") none],
       .toolCall 9 "tool-first" none "echo" (utf8Bytes "{}") none none] }
  let unsignedEvidence : PromptAssemblyClaudeCheckpointResolution :=
    { tag := checkpointTag 1,
      evidence := PromptAssembly.ClaudeMap.ResolvedReplayEvidence.mk .acceptedProvider
        (PromptAssembly.ClaudeMap.reasoningProjection unsignedFirst.blocks)
        { family := "claude", endpoint := "messages" } .claudeMessages
        "header" true
        (some (replayCaseAssemble .claudeMessages (utf8Bytes "system+tools") [])) }
  let resolutions := [checkpointEvidence 1 "first", checkpointEvidence 2 "second"]
  [ checkpointCase "two-required-same-provider-id" [checkpointTag 1, checkpointTag 2]
      [first, second] 0 ["same-provider-id", "same-provider-id"] resolutions
  , checkpointCase "missing-required-association" [checkpointTag 1, checkpointTag 2]
      [first, { second with source := none }] 0 ["same", "same"] resolutions
  , checkpointCase "duplicate-association" [checkpointTag 1, checkpointTag 2]
      [first, { second with source := some (checkpointTag 1) }] 0 ["same", "same"]
      resolutions
  , checkpointCase "moved-association-alters-reasoning" [checkpointTag 1, checkpointTag 2]
      [{ first with source := some (checkpointTag 2) },
       { second with source := some (checkpointTag 1) }] 0 ["same", "same"] resolutions
  , checkpointCase "compaction-cannot-remove-required" [checkpointTag 1, checkpointTag 2]
      [first, second] 1 ["same", "same"] resolutions
  , checkpointCase "historical-prefix-reduction-allowed" [checkpointTag 1, checkpointTag 2]
      [old, first, second] 1 ["old", "same", "same"] resolutions
  , checkpointCase "required-capture-missing" [checkpointTag 1]
      [first] 0 ["same"] []
  , checkpointCase "required-capture-ambiguous" [checkpointTag 1]
      [first] 0 ["same"] [checkpointEvidence 1 "first", checkpointEvidence 1 "first"]
  , checkpointCase "first-row-codec-error-precedes-later-missing-capture"
      [checkpointTag 1, checkpointTag 2] [unsignedFirst, second] 0 ["same", "same"]
      [unsignedEvidence]
  , checkpointCase "reasoning-only-middle-promoted"
      [checkpointTag 1, checkpointTag 3]
      [first, middle, { second with source := some (checkpointTag 3) }]
      0 ["first", "middle", "second"]
      [checkpointEvidence 1 "first", middleEvidence, thirdEvidence]
  , checkpointCase "reasoning-only-middle-kept-contiguously"
      [checkpointTag 1, checkpointTag 2, checkpointTag 3]
      [first, middle, { second with source := some (checkpointTag 3) }]
      0 ["first", "middle", "second"]
      [checkpointEvidence 1 "first", middleEvidence, thirdEvidence]
  ]


structure PromptAssemblyReasoningSuffixCase where
  name : String
  context : List UInt8
  issuer : PromptAssembly.ClaudeMap.ReplayIssuer
  wire : PromptAssembly.ClaudeMap.ReplayWire
  rows : List PromptAssembly.ClaudeMap.TaggedReplayRow
  resolutions : List PromptAssemblyClaudeCheckpointResolution
  stage : List PromptAssembly.ClaudeMap.TaggedReplayRow
  assembled : List PromptAssembly.ClaudeMap.ReplayFlatItem
  replay : List PromptAssembly.ClaudeMap.TaggedReplayRow
  deriving Repr

def resolveFrom (resolutions : List PromptAssemblyClaudeCheckpointResolution)
    (tag : PromptAssembly.ClaudeMap.ReplayTag) :
    List PromptAssembly.ClaudeMap.ResolvedReplayEvidence :=
  (resolutions.filter fun entry => entry.tag == tag).map (·.evidence)

private def reasoningSuffixCase (name : String) (context : List UInt8)
    (issuer : PromptAssembly.ClaudeMap.ReplayIssuer)
    (wire : PromptAssembly.ClaudeMap.ReplayWire)
    (rows : List PromptAssembly.ClaudeMap.TaggedReplayRow)
    (resolutions : List PromptAssemblyClaudeCheckpointResolution) :
    PromptAssemblyReasoningSuffixCase :=
  let resolve := resolveFrom resolutions
  let projected := rows.map (PromptAssembly.ClaudeMap.projectRecoveredPrefix resolve)
  let stage := PromptAssembly.ClaudeMap.replayStage projected issuer wire resolve
  { name, context, issuer, wire, rows, resolutions, stage,
    assembled := replayCaseAssemble wire context stage,
    replay := PromptAssembly.ClaudeMap.restoreHistoricalReasoningSuffix projected issuer wire
      resolve (replayCaseAssemble wire context) }

private def turnStartsFrom (offset : Nat) (positions : List Nat) :
    Nat → List Nat → Option (List Nat)
  | _, [] => some []
  | seen, count :: rest => do
      let position ← positions[seen]?
      if position < offset then none else
      let tail ← turnStartsFrom offset positions (seen + count) rest
      some ((position - offset) :: tail)

def replaySentAccepted (issuer : PromptAssembly.ClaudeMap.ReplayIssuer)
    (wire : PromptAssembly.ClaudeMap.ReplayWire)
    (resolve : PromptAssembly.ClaudeMap.ReplayTag →
      List PromptAssembly.ClaudeMap.ResolvedReplayEvidence)
    (sent : List PromptAssembly.ClaudeMap.ReplayFlatItem)
    (rows : List PromptAssembly.ClaudeMap.TaggedReplayRow) : Bool :=
  let groups := PromptAssembly.ClaudeMap.turnGroups rows
  if !PromptAssembly.ClaudeMap.prefixBound wire then
    groups.all (PromptAssembly.ClaudeMap.turnBase issuer wire resolve
      (PromptAssembly.ClaudeMap.reasoningCandidates rows))
  else
  let counts := groups.map fun group =>
    (group.candidates.map (PromptAssembly.ClaudeMap.wireReasoningCount wire)).sum
  match turnStartsFrom (PromptAssembly.ClaudeMap.turnHeaderOffset wire)
      (PromptAssembly.ClaudeMap.reasoningPositions sent) 0 counts with
  | none => false
  | some starts =>
      (groups.zip starts).all fun entry =>
        match PromptAssembly.ClaudeMap.turnCaptured resolve entry.1 with
        | none => false
        | some captured =>
            let current := sent.take entry.2
            current == PromptAssembly.ReplayFrontier.dropLeadingReasoning
              ((PromptAssembly.ReplayFrontier.anchored captured).length -
                (PromptAssembly.ReplayFrontier.anchored current).length) captured

inductive ReplayEvent where
  | user (text : String)
  | respond (turn : Nat) (reasoning : List String)
  | reasoningOnly (turn : Nat) (reasoning : List String)
  | interrupted (turn : Nat) (reasoning : List String)
  | recovered (turn : Nat) (reasoning : List String)
  | compact (keep : Nat)
  | repair
  | stripRetry
  | context (value : String)
  | issuer (family : String)
  | restart
  deriving Repr

structure ReplaySim where
  name : String
  wire : PromptAssembly.ClaudeMap.ReplayWire
  context : List UInt8
  issuer : PromptAssembly.ClaudeMap.ReplayIssuer
  durable : List PromptAssembly.ClaudeMap.TaggedReplayRow
  effective : List PromptAssembly.ClaudeMap.TaggedReplayRow
  resolutions : List PromptAssemblyClaudeCheckpointResolution
  stripNext : Bool
  cases : List PromptAssemblyReasoningSuffixCase
  accepted : Bool
  lastReplayed : List Nat

private def simTag (turn : Nat) : PromptAssembly.ClaudeMap.ReplayTag :=
  { request := 7, source := .provider 2 turn 1 }

private def simPart (wire : PromptAssembly.ClaudeMap.ReplayWire) (value : String) :
    List (CanonicalOutput.ReasoningPart (List UInt8)) :=
  match wire with
  | .claudeMessages =>
      if value.startsWith "redacted-" then [.redacted (utf8Bytes value)]
      else if value.startsWith "unsigned-" then [.text (utf8Bytes value) none]
      else [.text (utf8Bytes value) (some ("sig-" ++ value))]
  | .responses => [.encrypted (utf8Bytes value), .summary (utf8Bytes ("summary-" ++ value))]

private def stripAllReasoning (rows : List PromptAssembly.ClaudeMap.TaggedReplayRow) :
    List PromptAssembly.ClaudeMap.TaggedReplayRow :=
  PromptAssembly.ClaudeMap.stripFirstReasoningRows
    (PromptAssembly.ClaudeMap.reasoningCandidates rows).length rows

private def replayedTurns (rows : List PromptAssembly.ClaudeMap.TaggedReplayRow) : List Nat :=
  (PromptAssembly.ClaudeMap.turnGroups rows).filterMap fun group =>
    match group.candidates.head?.bind (·.source) with
    | some { source := .provider _ turn _, .. } => some turn
    | _ => none

private def simRespond (sim : ReplaySim) (turn : Nat) (reasoning : List String)
    (complete : Bool) (answer : Bool := true)
    (origin : PromptAssembly.ClaudeMap.ReplayOrigin := .acceptedProvider) : ReplaySim :=
  let resolve := resolveFrom sim.resolutions
  let rows := sim.effective
  let restored :=
    if sim.stripNext then stripAllReasoning rows
    else PromptAssembly.ClaudeMap.restoreHistoricalReasoningSuffix rows sim.issuer sim.wire
      resolve (replayCaseAssemble sim.wire sim.context)
  let sent := replayCaseAssemble sim.wire sim.context restored
  let cases := if sim.stripNext then sim.cases else
    sim.cases ++ [reasoningSuffixCase (sim.name ++ "/before-turn-" ++ toString turn)
      sim.context sim.issuer sim.wire rows sim.resolutions]
  let blocks : List (CanonicalOutput.MessageBlock (List UInt8)) :=
    reasoning.map (fun value => .reasoning none (simPart sim.wire value)) ++
      (if answer then [.text (utf8Bytes ("answer-" ++ toString turn))] else [])
  let row : PromptAssembly.ClaudeMap.TaggedReplayRow :=
    { source := some (simTag turn), physicalHeader := some ("h" ++ toString turn),
      blockIndices := List.range blocks.length, blocks }
  let evidence : PromptAssembly.ClaudeMap.ResolvedReplayEvidence :=
    { origin := origin,
      reasoning := PromptAssembly.ClaudeMap.originalReasoningWitness row,
      issuer := sim.issuer, wire := sim.wire, physicalHeader := "h" ++ toString turn,
      complete, captured := some sent }
  { sim with
    durable := sim.durable ++ [row], effective := sim.effective ++ [row],
    resolutions := sim.resolutions ++ [{ tag := simTag turn, evidence }],
    stripNext := false, cases,
    accepted := sim.accepted && replaySentAccepted sim.issuer sim.wire resolve sent restored,
    lastReplayed := replayedTurns restored }

private def userRow (text : String) : PromptAssembly.ClaudeMap.TaggedReplayRow :=
  { source := none, physicalHeader := none, blockIndices := [0],
    blocks := [.text (utf8Bytes text)] }

private def simStep (sim : ReplaySim) : ReplayEvent → ReplaySim
  | .user value =>
      let row := userRow value
      { sim with durable := sim.durable ++ [row], effective := sim.effective ++ [row] }
  | .respond turn reasoning => simRespond sim turn reasoning true
  | .interrupted turn reasoning => simRespond sim turn reasoning false
  | .recovered turn reasoning => simRespond sim turn reasoning false true .recoveredProvider
  | .reasoningOnly turn reasoning => simRespond sim turn reasoning true false
  | .compact keep =>
      let rows := userRow "summary" :: sim.effective.drop (sim.effective.length - keep)
      { sim with durable := rows, effective := rows }
  | .repair =>
      let repaired := match sim.effective with
        | [] => []
        | first :: rest =>
            { first with blocks := first.blocks.map fun block =>
                match block with
                | .text payload => .text (payload ++ utf8Bytes "~repaired")
                | other => other } :: rest
      { sim with effective := repaired, stripNext := true }
  | .stripRetry => { sim with stripNext := true }
  | .context value => { sim with context := utf8Bytes value }
  | .issuer family => { sim with issuer := { sim.issuer with family } }
  | .restart => { sim with effective := sim.durable, stripNext := false }

def runReplayScenario (name : String) (wire : PromptAssembly.ClaudeMap.ReplayWire)
    (events : List ReplayEvent) : ReplaySim :=
  events.foldl simStep
    { name, wire, context := utf8Bytes "system+tools",
      issuer := { family := "claude", endpoint := "route" }, durable := [], effective := [],
      resolutions := [], stripNext := false, cases := [], accepted := true, lastReplayed := [] }

private def claudeScenario (name : String) (events : List ReplayEvent) : ReplaySim :=
  runReplayScenario name .claudeMessages events

def replayScenarios : List ReplaySim :=
  let u := ReplayEvent.user
  let r := ReplayEvent.respond
  [ claudeScenario "append-only"
      [u "a", r 1 ["t1"], u "b", r 2 ["t2"], u "c", r 3 ["t3"], u "d", r 4 []]
  , claudeScenario "interleaved-blocks"
      [u "a", r 1 ["t1a", "t1b"], u "b", r 2 ["t2"], u "c", r 3 []]
  , claudeScenario "keep-tail-compaction"
      [u "a", r 1 ["t1"], u "b", r 2 ["t2"], .compact 2, u "c", r 3 ["t3"], u "d", r 4 ["t4"],
       u "e", r 5 []]
  , claudeScenario "repair-only-rewrite-then-restart"
      [u "a", r 1 ["t1"], u "b", r 2 ["t2"], .repair, r 3 ["t3"], u "c", r 4 ["t4"],
       u "d", r 5 [], .restart, u "e", r 6 []]
  , claudeScenario "strip-and-retry-then-restart"
      [u "a", r 1 ["t1"], u "b", .stripRetry, r 2 ["t2"], u "c", r 3 ["t3"], .restart,
       u "d", r 4 []]
  , claudeScenario "tool-change-then-revert"
      [u "a", r 1 ["t1"], .context "system+tools-changed", u "b", r 2 ["t2"],
       .context "system+tools", u "c", r 3 ["t3"], u "d", r 4 []]
  , claudeScenario "tool-change-without-reasoning-then-revert"
      [u "a", r 1 ["t1"], .context "system+tools-changed", u "b", r 2 [],
       .context "system+tools", u "c", r 3 ["t3"], u "d", r 4 []]
  , claudeScenario "issuer-switch-then-back"
      [u "a", r 1 ["t1"], .issuer "other-route", u "b", r 2 ["t2"], .issuer "claude",
       u "c", r 3 ["t3"], u "d", r 4 []]
  , claudeScenario "interrupted-turn"
      [u "a", r 1 ["t1"], u "b", .interrupted 2 ["t2"], u "c", r 3 ["t3"], u "d", r 4 [],
       .restart, u "e", r 5 []]
  , claudeScenario "recovered-stopped-chain-survives-append-only"
      [u "a", .recovered 1 ["t1"], u "b", r 2 ["t2"], u "c", r 3 []]
  , claudeScenario "recovered-stopped-then-compacted-no-resurrection"
      [u "a", .recovered 1 ["t1"], u "b", r 2 ["t2"], .compact 2, u "c", r 3 ["t3"],
       .restart, u "d", r 4 []]
  , claudeScenario "reasoning-only-claude-turn"
      [u "a", r 1 ["t1"], u "b", .reasoningOnly 2 ["t2"], u "c", r 3 ["t3"], u "d", r 4 []]
  , claudeScenario "redacted-thinking"
      [u "a", r 1 ["redacted-t1"], u "b", r 2 ["t2"], u "c", r 3 []]
  , claudeScenario "unsigned-thinking-cuts-run"
      [u "a", r 1 ["t1"], u "b", r 2 ["unsigned-t2"], u "c", r 3 ["t3"], u "d", r 4 []]
  , runReplayScenario "responses-encrypted" .responses
      [u "a", r 1 ["e1"], u "b", r 2 ["e2"], u "c", r 3 []]
  , runReplayScenario "responses-compaction-and-restart" .responses
      [u "a", r 1 ["e1"], u "b", r 2 ["e2"], .compact 2, u "c", r 3 ["e3"], .restart,
       u "d", r 4 []]
  , runReplayScenario "responses-context-change" .responses
      [u "a", r 1 ["e1"], .context "system+tools-changed", u "b", r 2 ["e2"], u "c", r 3 []]
  , runReplayScenario "responses-issuer-switch-then-back" .responses
      [u "a", r 1 ["e1"], .issuer "other-route", u "b", r 2 ["e2"], .issuer "claude",
       u "c", r 3 ["e3"], u "d", r 4 []]
  ]

example : replayScenarios.all (·.accepted) = true := by native_decide

example : replayScenarios.map (fun sim => (sim.name, sim.lastReplayed)) =
    [ ("append-only", [1, 2, 3])
    , ("interleaved-blocks", [1, 2])
    , ("keep-tail-compaction", [3, 4])
    , ("repair-only-rewrite-then-restart", [])
    , ("strip-and-retry-then-restart", [2, 3])
    , ("tool-change-then-revert", [3])
    , ("tool-change-without-reasoning-then-revert", [1, 3])
    , ("issuer-switch-then-back", [3])
    , ("interrupted-turn", [3])
    , ("recovered-stopped-chain-survives-append-only", [1, 2])
    , ("recovered-stopped-then-compacted-no-resurrection", [3])
    , ("reasoning-only-claude-turn", [3])
    , ("redacted-thinking", [1, 2])
    , ("unsigned-thinking-cuts-run", [3])
    , ("responses-encrypted", [1, 2])
    , ("responses-compaction-and-restart", [2, 3])
    , ("responses-context-change", [1, 2])
    , ("responses-issuer-switch-then-back", [3]) ] := by native_decide

private def shapeTwoBlockRow : PromptAssembly.ClaudeMap.TaggedReplayRow :=
  { source := some (checkpointTag 4), physicalHeader := some "header",
    blockIndices := [0, 1],
    blocks := [.reasoning none [.text (utf8Bytes "early") (some "sig-early")],
      .reasoning none [.text (utf8Bytes "late") (some "sig-late")]] }

def promptAssemblyReasoningSuffixCases : List PromptAssemblyReasoningSuffixCase :=
  let claude : PromptAssembly.ClaudeMap.ReplayIssuer :=
    { family := "claude", endpoint := "messages" }
  let context := utf8Bytes "system+tools"
  let first := checkpointRow (some (checkpointTag 1)) "first"
  let second := checkpointRow (some (checkpointTag 2)) "second"
  let third := checkpointRow (some (checkpointTag 3)) "third"
  let unknown := checkpointRow none "unknown"
  let recovered : PromptAssembly.ClaudeMap.TaggedReplayRow :=
    { source := some (checkpointTag 5), physicalHeader := some "header",
      blockIndices := [0, 1],
      blocks := [.reasoning none [.text (utf8Bytes "finished") (some "sig-finished")],
        .text (utf8Bytes "partial answer")] }
  let recoveredWitness : PromptAssembly.ClaudeMap.ResolvedReplayEvidence :=
    { origin := .recoveredProvider,
      reasoning := PromptAssembly.ClaudeMap.originalReasoningWitness recovered,
      issuer := claude, wire := .claudeMessages, physicalHeader := "header",
      complete := false, captured := some (replayCaseAssemble .claudeMessages context []) }
  let recoveredEvidence : PromptAssemblyClaudeCheckpointResolution :=
    { tag := checkpointTag 5, evidence := recoveredWitness }
  let recoveredOnly : PromptAssembly.ClaudeMap.TaggedReplayRow :=
    { recovered with blockIndices := [0], blocks := recovered.blocks.take 1 }
  let recoveredGap : PromptAssembly.ClaudeMap.TaggedReplayRow :=
    { recoveredOnly with blockIndices := [2] }
  let gapEvidence : PromptAssemblyClaudeCheckpointResolution :=
    { recoveredEvidence with evidence := { recoveredWitness with
      reasoning := PromptAssembly.ClaudeMap.originalReasoningWitness recoveredGap } }
  let gapAfterPrefix : PromptAssembly.ClaudeMap.TaggedReplayRow :=
    { recovered with blockIndices := [0, 1, 3]
                     blocks := recovered.blocks ++ [.reasoning none [.text (utf8Bytes "later") (some "sig-later")]] }
  let gapAfterPrefixEvidence : PromptAssemblyClaudeCheckpointResolution :=
    { recoveredEvidence with evidence := { recoveredWitness with
      reasoning := PromptAssembly.ClaudeMap.originalReasoningWitness gapAfterPrefix } }
  let gapWithTail : PromptAssembly.ClaudeMap.TaggedReplayRow :=
    { gapAfterPrefix with blockIndices := [0, 1, 3, 4]
                          blocks := gapAfterPrefix.blocks ++ [.text (utf8Bytes "retained text")] }
  let gapWithTailEvidence : PromptAssemblyClaudeCheckpointResolution :=
    { recoveredEvidence with evidence := { recoveredWitness with
      reasoning := PromptAssembly.ClaudeMap.originalReasoningWitness gapWithTail } }
  let laterBlock : PromptAssembly.ClaudeMap.TaggedReplayRow :=
    { source := shapeTwoBlockRow.source, physicalHeader := shapeTwoBlockRow.physicalHeader,
      blockIndices := [1],
      blocks := [.reasoning none [.text (utf8Bytes "late") (some "sig-late")]] }
  let twoBlocksEvidence : PromptAssemblyClaudeCheckpointResolution :=
    { tag := checkpointTag 4,
      evidence := PromptAssembly.ClaudeMap.ResolvedReplayEvidence.mk .acceptedProvider
        (PromptAssembly.ClaudeMap.reasoningProjection shapeTwoBlockRow.blocks)
        claude .claudeMessages "header" true
        (some (replayCaseAssemble .claudeMessages context [])) }
  let accepted (turn : Nat) (value : String) (prior : List PromptAssembly.ClaudeMap.TaggedReplayRow)
      (change : PromptAssembly.ClaudeMap.ResolvedReplayEvidence →
        PromptAssembly.ClaudeMap.ResolvedReplayEvidence := id) :
      PromptAssemblyClaudeCheckpointResolution :=
    { tag := checkpointTag turn,
      evidence := change { (checkpointEvidence turn value).evidence with
        captured := some (replayCaseAssemble .claudeMessages context prior) } }
  let recoveredNonReplayable : PromptAssembly.ClaudeMap.TaggedReplayRow :=
    { source := some (checkpointTag 6), physicalHeader := some "header",
      blockIndices := [0, 2],
      blocks := [.text (utf8Bytes "partial"),
        .reasoning none [.encrypted (utf8Bytes "opaque")]] }
  let recoveredNonReplayableEvidence : PromptAssemblyClaudeCheckpointResolution :=
    { tag := checkpointTag 6,
      evidence := PromptAssembly.ClaudeMap.ResolvedReplayEvidence.mk .recoveredProvider
        (PromptAssembly.ClaudeMap.originalReasoningWitness recoveredNonReplayable)
        claude .claudeMessages "header" false
        (some (replayCaseAssemble .claudeMessages context [first])) }
  [ reasoningSuffixCase "recovered-stopped-block-with-original-index" context claude .claudeMessages
      [recovered] [recoveredEvidence]
  , reasoningSuffixCase "recovered-stopped-reasoning-only" context claude .claudeMessages
      [recoveredOnly] [recoveredEvidence]
  , reasoningSuffixCase "recovered-reasoning-after-omitted-block" context claude .claudeMessages
      [recoveredGap] [gapEvidence]
  , reasoningSuffixCase "recovered-reasoning-prefix-before-omitted-block" context claude .claudeMessages
      [gapAfterPrefix] [gapAfterPrefixEvidence]
  , reasoningSuffixCase "recovered-gap-keeps-subsequent-ordinary-text" context claude .claudeMessages
      [gapWithTail] [gapWithTailEvidence]
  , reasoningSuffixCase "recovered-reasoning-only-without-stop-witness" context claude .claudeMessages
      [recoveredOnly] [{ recoveredEvidence with evidence := { recoveredEvidence.evidence with reasoning := [] } }]
  , reasoningSuffixCase "recovered-reasoning-only-with-foreign-issuer" context claude .claudeMessages
      [recoveredOnly] [{ recoveredEvidence with evidence := { recoveredEvidence.evidence with
        issuer := { family := "other", endpoint := "messages" } } }]
  , reasoningSuffixCase "recovered-reasoning-only-without-capture" context claude .claudeMessages
      [recoveredOnly] [{ recoveredEvidence with evidence := { recoveredEvidence.evidence with captured := none } }]
  , reasoningSuffixCase "recovered-reasoning-only-with-ambiguous-evidence" context claude .claudeMessages
      [recoveredOnly] [recoveredEvidence, recoveredEvidence]
  , reasoningSuffixCase "recovered-block-without-stop-witness" context claude .claudeMessages
      [recovered] [{ recoveredEvidence with evidence := { recoveredEvidence.evidence with reasoning := [] } }]
  , reasoningSuffixCase "recovered-origin-cannot-claim-complete" context claude .claudeMessages
      [recovered] [{ recoveredEvidence with evidence := { recoveredEvidence.evidence with complete := true } }]
  , reasoningSuffixCase "middle-unknown-cuts-leading-run" context claude .claudeMessages
      [first, unknown, third]
      [accepted 1 "first" [], accepted 3 "third" [first, unknown]]
  , reasoningSuffixCase "missing-capture-cuts-run" context claude .claudeMessages
      [first, second, third]
      [accepted 1 "first" [], accepted 2 "second" [first] ({ · with captured := none }),
       accepted 3 "third" [first, second]]
  , reasoningSuffixCase "incomplete-physical-close-cuts-run" context claude .claudeMessages
      [first, second, third]
      [accepted 1 "first" [], accepted 2 "second" [first] ({ · with complete := false }),
       accepted 3 "third" [first, second]]
  , reasoningSuffixCase "same-wire-different-issuer" context claude .claudeMessages
      [first] [accepted 1 "first" [] ({ · with issuer := { family := "claude", endpoint := "proxy" } })]
  , reasoningSuffixCase "original-block-index-survives-deletion" context claude .claudeMessages
      [laterBlock] [twoBlocksEvidence]
  , reasoningSuffixCase "duplicate-original-block-index-rejected" context claude .claudeMessages
      [{ shapeTwoBlockRow with blockIndices := [0, 0] }] [twoBlocksEvidence]
  , reasoningSuffixCase "duplicate-physical-candidate-rejected" context claude .claudeMessages
      [laterBlock, laterBlock] [twoBlocksEvidence]
  , reasoningSuffixCase "foreign-accepted-source-cuts-run" context claude .claudeMessages
      [first, second, third]
      [accepted 1 "first" [], accepted 2 "second" [first] ({ · with origin := .foreign }),
       accepted 3 "third" [first, second]]
  , reasoningSuffixCase "physical-header-mismatch-cuts-run" context claude .claudeMessages
      [first, second, third]
      [accepted 1 "first" [], accepted 2 "second" [first] ({ · with physicalHeader := "other" }),
       accepted 3 "third" [first, second]]
  , reasoningSuffixCase "openai-wire-skips-claude-only-reasoning-evidence" context
      { family := "openai", endpoint := "responses" } .responses
      [first] [accepted 1 "first" []]
  , reasoningSuffixCase "recovered-post-gap-non-replayable-reasoning-keeps-preceding-valid-turn"
      context claude .claudeMessages
      [first, recoveredNonReplayable]
      [accepted 1 "first" [], recoveredNonReplayableEvidence]
  ] ++ replayScenarios.flatMap (·.cases)

structure PromptAssemblyReplayShapeCase where
  name : String
  source : PromptAssembly.ClaudeMap.TaggedReplayRow
  retainedIndices : List Nat
  outcome : String
  shaped : Option PromptAssembly.ClaudeMap.TaggedReplayRow
  deriving Repr

private def replayShapeCase (name : String)
    (source : PromptAssembly.ClaudeMap.TaggedReplayRow)
    (retainedIndices : List Nat) : PromptAssemblyReplayShapeCase :=
  match PromptAssembly.ClaudeMap.selectReplayBlocks
      (fun index _ => decide (index ∈ retainedIndices)) source with
  | .error error =>
      { name, source, retainedIndices,
        outcome := PromptAssembly.ClaudeMap.errorName error, shaped := none }
  | .ok shaped => { name, source, retainedIndices, outcome := "ok", shaped := some shaped }

def promptAssemblyReplayShapeCases : List PromptAssemblyReplayShapeCase :=
  [ replayShapeCase "drop-first-original-index-keeps-second" shapeTwoBlockRow [1]
  , replayShapeCase "sparse-original-indices-keep-seven"
      { shapeTwoBlockRow with blockIndices := [3, 7] } [7]
  , replayShapeCase "requested-reverse-order-keeps-source-order"
      { shapeTwoBlockRow with blockIndices := [3, 7] } [7, 3]
  , replayShapeCase "duplicate-requested-index-keeps-one-source-block"
      { shapeTwoBlockRow with blockIndices := [3, 7] } [7, 7]
  , replayShapeCase "unknown-requested-index-keeps-no-block"
      { shapeTwoBlockRow with blockIndices := [3, 7] } [999]
  , replayShapeCase "keep-both-original-order" shapeTwoBlockRow [0, 1]
  , replayShapeCase "reject-misaligned-index-sidecar"
      { shapeTwoBlockRow with blockIndices := [0] } [0]
  , replayShapeCase "reject-reordered-index-sidecar"
      { shapeTwoBlockRow with blockIndices := [1, 0] } [1]
  ]

structure PromptAssemblyReplayPrefixCase where
  name : String
  captured : List PromptAssembly.ClaudeMap.ReplayFlatItem
  current : List PromptAssembly.ClaudeMap.ReplayFlatItem
  ordinaryEqual : Bool
  reasoningSuffix : Bool
  leadingRemoval : Bool
  deriving Repr

def replayPrefixCase (name : String)
    (captured current : List PromptAssembly.ClaudeMap.ReplayFlatItem) :
    PromptAssemblyReplayPrefixCase :=
  let anchoredCaptured := PromptAssembly.ReplayFrontier.anchored captured
  let anchoredCurrent := PromptAssembly.ReplayFrontier.anchored current
  { name, captured, current,
    ordinaryEqual := PromptAssembly.ReplayFrontier.ords current ==
      PromptAssembly.ReplayFrontier.ords captured,
    reasoningSuffix := anchoredCurrent.isSuffixOf anchoredCaptured,
    leadingRemoval := current == PromptAssembly.ReplayFrontier.dropLeadingReasoning
      (anchoredCaptured.length - anchoredCurrent.length) captured }

def promptAssemblyReplayPrefixCases : List PromptAssemblyReplayPrefixCase :=
  let o (value : String) : PromptAssembly.ClaudeMap.ReplayFlatItem := .ordinary (utf8Bytes value)
  let t (value : String) : PromptAssembly.ClaudeMap.ReplayFlatItem := .reasoning (utf8Bytes value)
  let captured := [o "context", o "user-1", o "assistant", t "r1", o "text-1", o "user-2",
    o "assistant", t "r2", t "r3", o "text-2", o "user-3"]
  [ replayPrefixCase "identical" captured captured
  , replayPrefixCase "leading-run-removed" captured
      [o "context", o "user-1", o "assistant", o "text-1", o "user-2", o "assistant", t "r2",
       t "r3", o "text-2", o "user-3"]
  , replayPrefixCase "all-reasoning-removed" captured (captured.filter fun
      | .ordinary _ => true | .reasoning _ => false)
  , replayPrefixCase "middle-block-removed" captured
      [o "context", o "user-1", o "assistant", t "r1", o "text-1", o "user-2", o "assistant",
       t "r3", o "text-2", o "user-3"]
  , replayPrefixCase "reasoning-moved" captured
      [o "context", o "user-1", o "assistant", o "text-1", t "r1", o "user-2", o "assistant",
       t "r2", t "r3", o "text-2", o "user-3"]
  , replayPrefixCase "ordinary-edited" captured
      [o "context", o "user-1-edited", o "assistant", t "r1", o "text-1", o "user-2",
       o "assistant", t "r2", t "r3", o "text-2", o "user-3"]
  , replayPrefixCase "context-changed" captured
      ((o "context-changed") :: captured.drop 1)
  ]

theorem replayPrefixCases_checks_decide_rule :
    promptAssemblyReplayPrefixCases.all (fun row =>
      row.leadingRemoval == (row.ordinaryEqual && row.reasoningSuffix)) = true := by
  native_decide

structure RoutingAffinityCase where
  name : String
  codex : Bool
  main : Bool
  session : Option String
  responses : List (Option String)

def RoutingAffinityCase.expected (row : RoutingAffinityCase) : PromptAssembly.Provider.RoutingAffinity :=
  row.responses.foldl PromptAssembly.Provider.RoutingAffinity.observe
    (PromptAssembly.Provider.RoutingAffinity.start row.codex row.main row.session)

def routingAffinityCases : List RoutingAffinityCase :=
  [ ⟨"initial", true, true, some "session", []⟩
  , ⟨"first_token_retained", true, true, some "session", [none, some "first", some "later"]⟩
  , ⟨"new_execution_same_session", true, true, some "session", [none]⟩
  , ⟨"auxiliary_isolated", true, false, some "session", [some "auxiliary"]⟩
  , ⟨"other_provider", false, true, some "session", [some "other"]⟩
  , ⟨"session_absent", true, true, none, [some "unscoped"]⟩ ]

structure ProviderToolIdentityCase where
  name : String
  responses : Bool
  hasReasoning : Bool := false
  messageId : Option String := none
  input : List PromptAssembly.ToolCallIdentity.Identity

def providerToolIdentityCases : List ProviderToolIdentityCase :=
  [ ⟨"foreign_tool_use_ids", true, false, none, [⟨"toolu_first", none⟩, ⟨"toolu_second", none⟩]⟩
  , ⟨"chat_completion_call_id", true, false, none, [⟨"call_chat", none⟩]⟩
  , ⟨"explicit_responses_ids_without_reasoning", true, false, some "msg_native",
      [⟨"fc_native", some "call_native"⟩]⟩
  , ⟨"explicit_responses_ids_with_reasoning", true, true, some "msg_native",
      [⟨"fc_native", some "call_native"⟩]⟩
  , ⟨"empty_message_id_with_reasoning", true, true, some "",
      [⟨"fc_native", some "call_native"⟩]⟩
  , ⟨"foreign_item_explicit_call_id", true, false, none, [⟨"toolu_explicit", some "call_stable"⟩]⟩
  , ⟨"mixed_provider_history_without_reasoning", true, false, some "msg_mixed",
      [⟨"toolu_first", none⟩, ⟨"fc_native", some "call_native"⟩, ⟨"call_chat", none⟩]⟩
  , ⟨"mixed_provider_history_with_reasoning", true, true, some "msg_mixed",
      [⟨"toolu_first", none⟩, ⟨"fc_native", some "call_native"⟩, ⟨"call_chat", none⟩]⟩
  , ⟨"other_wires_preserve_absence", false, false, none,
      [⟨"toolu_first", none⟩, ⟨"fc_native", some "call_native"⟩]⟩
  , ⟨"no_tools", true, false, none, []⟩ ]

structure DiscoveryGuidanceCase where
  name : String
  enabled : Bool
  presented : List String

def DiscoveryGuidanceCase.expected (row : DiscoveryGuidanceCase) : Bool :=
  PromptAssembly.Template.discoveryGuidance row.enabled row.presented.toFinset

def discoveryGuidanceCases : List DiscoveryGuidanceCase :=
  [ ⟨"empty_selection", true, []⟩
  , ⟨"flat_tools_only", true, ["mcp_selected"]⟩
  , ⟨"incomplete_discovery", true, ["discover_tools", "call_tool"]⟩
  , ⟨"complete_discovery", true, ["discover_tools", "describe_tool", "call_tool"]⟩
  , ⟨"disabled_discovery", false, ["discover_tools", "describe_tool", "call_tool"]⟩
  , ⟨"mixed_flat_and_discovery", true,
      ["mcp_selected", "describe_tool", "call_tool", "discover_tools"]⟩
  , ⟨"duplicates_do_not_fill_missing_operation", true,
      ["discover_tools", "discover_tools", "call_tool"]⟩ ]

end Conformance.ContractCases
