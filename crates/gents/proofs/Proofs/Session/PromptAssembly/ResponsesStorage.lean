namespace PromptAssembly.ResponsesStorage

/-!
Stateless Responses storage: which provider requests ask the server not to
store them (`store: false`) and which also ask for encrypted reasoning even
when reasoning is unset (`ClaudeMap.replayableReasoning .responses`).

Premise for `storage`/`cases`: the request is built with reasoning unset.
Outside it the runtime may differ without contradicting this model: the
Responses codec adds `reasoning.encrypted_content` on its own whenever
`reasoning` is set. OpenAI's `/v1/responses` endpoint accepts `store: false`
for every model (avoiding server-side state and server-side item/reasoning
lookups) but rejects `include: ["reasoning.encrypted_content"]` for
non-reasoning models (such as `gpt-4o` and `gpt-4.1`), so OpenAI requests
`store: false` with empty `includes` when reasoning is unset, while xAI and
ChatGPT Codex request both. Note: a reasoning model on OpenAI whose profile
leaves reasoning effort unset runs stateless without `reasoning.encrypted_content`
and therefore strips non-encrypted reasoning on subsequent turns rather than
replaying it.

The ChatGPT Codex request (`codexRequest`/`codexCases`). External premise: the
Codex backend (`chatgpt.com/backend-api/codex/responses`) refuses a system item
in `input`, a request without `instructions`, `store` other than `false`,
`stream` other than `true`, the sampling parameters in `codexUnsupportedParams`
and a strict tool. Empirical caching premise (live A/B verification tracked
under #1604): large custom top-level `instructions` strings fail to
prefix-cache across turns on the Codex backend, whereas moving them into a
leading `role: "developer"` message in `input` with a short constant
`instructions` (`codexDeveloperBaseInstructions`) preserves prefix caching.
Every system item's text is collected in input order after any instructions the
body already carries, joined by a blank line. Decision: hoisted instructions up
to `codexInlineInstructionLimit` UTF-8 bytes stay inline in `instructions` (so
empty/short prompts and the base constant remain fixed points), and larger
instructions are promoted to a leading `developer` item while preserving any
string-form `input` as a `user` item after it. The transport fields do not
depend on the instructions, and the patch is idempotent.

Reasoning effort at the xAI endpoint (`sentEffort`/`effortCases`): xAI's
`/v1/models` advertises `capabilities.reasoning_effort` exactly for the models
that accept an effort and returns 400 on any effort for the others (live,
2026-10-01). So the request sends the profile's effort only when the model's
discovered catalog lists it; otherwise it is omitted and the model default
applies. Premise for `sentEffort`/`effortCases`: `OpenAiCompatible` on the
Responses wire. Kind and wire are not modelled; the Rust guard on them is
pinned by `inference_setup::tests::sent_reasoning_effort_leaves_other_kinds_and_wires_alone`.
-/

inductive Family where
  | openAiCompatible
  | xaiGrokOAuth
  | chatGptCodex
  | openRouter
  deriving DecidableEq, Repr

inductive Wire where
  | responses
  | chatCompletions
  deriving DecidableEq, Repr

def xaiApiEndpoint : String := "https://api.x.ai/v1"

def openAiApiEndpoint : String := "https://api.openai.com/v1"

def openAiApiHost : String := "api.openai.com"

def encryptedReasoningInclude : String := "reasoning.encrypted_content"

def atXaiApi (endpoint : String) : Bool :=
  (endpoint.dropRightWhile (· == '/')).toLower == xaiApiEndpoint

/-- Host-based check matching `ChatDestination::for_base_url`: extracts the
authority host after `://` (ignoring surrounding whitespace, port and path). -/
def atOpenAiApi (endpoint : String) : Bool :=
  let trimmed := endpoint.trim.toLower
  match trimmed.splitOn "://" with
  | [scheme, rest] =>
      !scheme.isEmpty &&
      let authority := (rest.splitOn "/").headD ""
      let host := (authority.splitOn ":").headD ""
      host == openAiApiHost
  | _ => false

def requestsEncryptedWithoutReasoning : Family → Wire → String → Bool
  | .xaiGrokOAuth, .responses, _ => true
  | .chatGptCodex, _, _ => true
  | .openAiCompatible, .responses, endpoint => atXaiApi endpoint
  | _, _, _ => false

def stateless (family : Family) (wire : Wire) (endpoint : String) : Bool :=
  requestsEncryptedWithoutReasoning family wire endpoint ||
    (family == .openAiCompatible && wire == .responses && atOpenAiApi endpoint)

structure Storage where
  store : Option Bool
  includes : List String
  deriving DecidableEq, Repr

def storage (family : Family) (wire : Wire) (endpoint : String) : Storage :=
  { store := if stateless family wire endpoint then some false else none
    includes :=
      if requestsEncryptedWithoutReasoning family wire endpoint then
        [encryptedReasoningInclude]
      else [] }

theorem encrypted_include_requires_stateless (family : Family) (wire : Wire)
    (endpoint : String)
    (h : encryptedReasoningInclude ∈ (storage family wire endpoint).includes) :
    (storage family wire endpoint).store = some false := by
  unfold storage at h ⊢
  by_cases hr : requestsEncryptedWithoutReasoning family wire endpoint = true
  · simp [stateless, hr]
  · simp [hr] at h

theorem xai_api_key_responses_is_stateless :
    storage .openAiCompatible .responses "https://api.x.ai/v1/" =
        { store := some false, includes := [encryptedReasoningInclude] } ∧
      storage .openAiCompatible .responses "https://api.x.ai/v1//" =
        { store := some false, includes := [encryptedReasoningInclude] } := by
  native_decide

theorem openai_api_key_responses_is_stateless_without_include :
    storage .openAiCompatible .responses "https://api.openai.com/v1" =
        { store := some false, includes := [] } ∧
      storage .openAiCompatible .responses "https://api.openai.com/v1/" =
        { store := some false, includes := [] } ∧
      storage .openAiCompatible .responses "https://api.openai.com:443/v1" =
        { store := some false, includes := [] } := by
  native_decide

theorem openai_proxy_host_stays_stored :
    storage .openAiCompatible .responses "https://api.openai.com.proxy.test/v1" =
      { store := none, includes := [] } := by native_decide

theorem openai_chat_completions_is_unchanged :
    storage .openAiCompatible .chatCompletions openAiApiEndpoint =
      { store := none, includes := [] } := by native_decide

theorem xai_chat_completions_is_unchanged :
    storage .openAiCompatible .chatCompletions xaiApiEndpoint =
      { store := none, includes := [] } := by native_decide

theorem local_endpoint_stays_stored :
    storage .openAiCompatible .responses "http://127.0.0.1:11434/v1" =
      { store := none, includes := [] } := by native_decide

structure Case where
  name : String
  family : Family
  wire : Wire
  endpoint : String
  expected : Storage

def case (name : String) (family : Family) (wire : Wire)
    (endpoint : String) : Case :=
  { name, family, wire, endpoint, expected := storage family wire endpoint }

def cases : List Case :=
  [ case "grok_oauth_responses" .xaiGrokOAuth .responses
      "https://cli-chat-proxy.grok.com/v1"
  , case "codex_responses" .chatGptCodex .responses
      "https://chatgpt.com/backend-api/codex"
  , case "xai_api_key_responses" .openAiCompatible .responses
      "https://api.x.ai/v1"
  , case "xai_api_key_responses_trailing_slash" .openAiCompatible .responses
      "https://api.x.ai/v1/"
  , case "xai_api_key_responses_two_trailing_slashes" .openAiCompatible
      .responses "https://api.x.ai/v1//"
  , case "xai_api_key_responses_upper_case" .openAiCompatible .responses
      "HTTPS://API.X.AI/v1"
  , case "openai_api_key_responses" .openAiCompatible .responses
      "https://api.openai.com/v1"
  , case "openai_api_key_responses_trailing_slash" .openAiCompatible .responses
      "https://api.openai.com/v1/"
  , case "openai_api_key_responses_upper_case" .openAiCompatible .responses
      "HTTPS://API.OPENAI.COM/v1"
  , case "openai_api_key_responses_explicit_port" .openAiCompatible .responses
      "https://api.openai.com:443/v1"
  , case "openai_proxy_responses" .openAiCompatible .responses
      "https://api.openai.com.proxy.test/v1"
  , case "openai_api_key_chat_completions" .openAiCompatible .chatCompletions
      "https://api.openai.com/v1"
  , case "local_responses" .openAiCompatible .responses
      "http://127.0.0.1:11434/v1"
  , case "xai_api_key_chat_completions" .openAiCompatible .chatCompletions
      "https://api.x.ai/v1" ]

inductive Item where
  | system (text : String)
  | developer (text : String)
  | user (text : String)
  | other
  deriving DecidableEq, Repr

inductive CodexInput where
  | items (entries : List Item)
  | text (content : String)
  deriving DecidableEq, Repr

def isSystem : Item → Bool
  | .system _ => true
  | .developer _ | .user _ | .other => false

def instructionSeparator : String := "\n\n"

/-- Decision: UTF-8 byte cutoff below which hoisted Codex instructions stay
inline in top-level `instructions`. This is a Gents inline/idempotence cutoff
(not a Codex backend cache granularity), keeping empty/short prompts inline and
making `codexDeveloperBaseInstructions` a fixed point of re-patching. -/
def codexInlineInstructionLimit : Nat := 128

/-- Decision: neutral constant top-level `instructions` sent when larger
instructions are promoted to a leading `role: "developer"` input item, so
Codex receives non-empty `instructions` without overriding the agent prompt. -/
def codexDeveloperBaseInstructions : String :=
  "Follow the developer instructions."

def systemTextsOfItems (entries : List Item) : List String :=
  entries.filterMap fun
    | .system text => some text
    | .developer _ | .user _ | .other => none

def systemTexts : CodexInput → List String
  | .items entries => systemTextsOfItems entries
  | .text _ => []

def codexUnsupportedParams : List String :=
  ["max_output_tokens", "temperature", "top_p"]

structure CodexRequest where
  instructions : String
  input : CodexInput
  params : List String
  storage : Storage
  stream : Bool
  strictTools : Bool
  deriving DecidableEq, Repr

def codexRequest (instructions : Option String) (input : CodexInput)
    (params : List String) : CodexRequest :=
  let hoisted :=
    instructionSeparator.intercalate (instructions.toList ++ systemTexts input)
  let promote := hoisted.utf8ByteSize > codexInlineInstructionLimit
  let rewrittenInput :=
    match input with
    | .items entries =>
      let nonSystem := entries.filter (fun item => !isSystem item)
      if promote then .items (.developer hoisted :: nonSystem) else .items nonSystem
    | .text content =>
      if promote then .items [.developer hoisted, .user content] else .text content
  { instructions := if promote then codexDeveloperBaseInstructions else hoisted
    input := rewrittenInput
    params := params.filter (· ∉ codexUnsupportedParams)
    storage := storage .chatGptCodex .responses ""
    stream := true
    strictTools := false }

private theorem systemTextsOfItems_cons_developer (text : String) (tail : List Item) :
    systemTextsOfItems (.developer text :: tail) = systemTextsOfItems tail := rfl

private theorem systemTextsOfItems_cons_user (text : String) (tail : List Item) :
    systemTextsOfItems (.user text :: tail) = systemTextsOfItems tail := rfl

private theorem systemTextsOfItems_cons_other (tail : List Item) :
    systemTextsOfItems (.other :: tail) = systemTextsOfItems tail := rfl

private theorem systemTextsOfItems_filter_nonSystem (entries : List Item) :
    systemTextsOfItems (entries.filter (fun item => !isSystem item)) = [] := by
  induction entries with
  | nil => rfl
  | cons head tail ih =>
    cases head with
    | system _ =>
      rw [List.filter_cons]
      simpa [isSystem] using ih
    | developer text =>
      rw [List.filter_cons]
      simp only [isSystem, Bool.not_false, ↓reduceIte, systemTextsOfItems_cons_developer]
      exact ih
    | user text =>
      rw [List.filter_cons]
      simp only [isSystem, Bool.not_false, ↓reduceIte, systemTextsOfItems_cons_user]
      exact ih
    | other =>
      rw [List.filter_cons]
      simp only [isSystem, Bool.not_false, ↓reduceIte, systemTextsOfItems_cons_other]
      exact ih

private theorem filter_nonSystem_idempotent (entries : List Item) :
    (entries.filter (fun item => !isSystem item)).filter (fun item => !isSystem item) =
      entries.filter (fun item => !isSystem item) := by
  induction entries with
  | nil => rfl
  | cons head tail ih =>
    cases head <;> simp [isSystem, ih]

private theorem filter_supported_params_idempotent (params : List String) :
    (params.filter (· ∉ codexUnsupportedParams)).filter (· ∉ codexUnsupportedParams) =
      params.filter (· ∉ codexUnsupportedParams) := by
  induction params with
  | nil => rfl
  | cons head tail ih =>
    by_cases h : head ∉ codexUnsupportedParams <;> simp [h, ih]

private theorem intercalate_singleton (sep s : String) :
    sep.intercalate [s] = s := rfl

private theorem codex_base_instructions_within_limit :
    ¬(codexDeveloperBaseInstructions.utf8ByteSize > codexInlineInstructionLimit) := by
  native_decide

theorem codex_transport_fields_ignore_instructions (instructions : Option String)
    (input : CodexInput) (params : List String) :
    let request := codexRequest instructions input params
    request.storage = { store := some false, includes := [encryptedReasoningInclude] } ∧
      request.stream = true ∧ request.strictTools = false := by
  simp [codexRequest, storage, stateless, requestsEncryptedWithoutReasoning]

theorem codex_input_keeps_no_system_item (instructions : Option String)
    (input : CodexInput) (params : List String) (entries : List Item) (item : Item)
    (hin : (codexRequest instructions input params).input = .items entries)
    (h : item ∈ entries) :
    isSystem item = false := by
  unfold codexRequest at hin
  dsimp only at hin
  cases input with
  | items orig =>
    dsimp only at hin
    split at hin
    · injection hin with heq
      subst heq
      simp only [List.mem_cons] at h
      rcases h with rfl | hmem
      · rfl
      · simp only [List.mem_filter, Bool.not_eq_true'] at hmem
        exact hmem.2
    · injection hin with heq
      subst heq
      simp only [List.mem_filter, Bool.not_eq_true'] at h
      exact h.2
  | text content =>
    dsimp only at hin
    split at hin
    · injection hin with heq
      subst heq
      simp only [List.mem_cons, List.not_mem_nil, or_false] at h
      rcases h with rfl | rfl <;> rfl
    · cases hin

theorem codex_sends_no_unsupported_param (instructions : Option String)
    (input : CodexInput) (params : List String) (param : String)
    (h : param ∈ (codexRequest instructions input params).params) :
    param ∉ codexUnsupportedParams := by
  simp [codexRequest] at h
  simpa using h.2

theorem codex_large_instructions_promoted_to_leading_developer
    (instructions : Option String) (entries : List Item) (params : List String)
    (h : (instructionSeparator.intercalate
        (instructions.toList ++ systemTextsOfItems entries)).utf8ByteSize >
      codexInlineInstructionLimit) :
    let hoisted :=
      instructionSeparator.intercalate (instructions.toList ++ systemTextsOfItems entries)
    let request := codexRequest instructions (.items entries) params
    request.instructions = codexDeveloperBaseInstructions ∧
      request.input = .items (.developer hoisted :: entries.filter (fun item => !isSystem item)) := by
  simp [codexRequest, systemTexts, h]

theorem codex_large_instructions_preserve_string_input
    (instructions : Option String) (content : String) (params : List String)
    (h : (instructionSeparator.intercalate instructions.toList).utf8ByteSize >
      codexInlineInstructionLimit) :
    let hoisted := instructionSeparator.intercalate instructions.toList
    let request := codexRequest instructions (.text content) params
    request.instructions = codexDeveloperBaseInstructions ∧
      request.input = .items [.developer hoisted, .user content] := by
  simp [codexRequest, systemTexts, h]

theorem codex_short_instructions_stay_inline
    (instructions : Option String) (entries : List Item) (params : List String)
    (h : ¬((instructionSeparator.intercalate
        (instructions.toList ++ systemTextsOfItems entries)).utf8ByteSize >
      codexInlineInstructionLimit)) :
    let hoisted :=
      instructionSeparator.intercalate (instructions.toList ++ systemTextsOfItems entries)
    let request := codexRequest instructions (.items entries) params
    request.instructions = hoisted ∧
      request.input = .items (entries.filter (fun item => !isSystem item)) := by
  simp [codexRequest, systemTexts, h]

theorem codex_request_is_idempotent (instructions : Option String)
    (input : CodexInput) (params : List String) :
    let request := codexRequest instructions input params
    codexRequest (some request.instructions) request.input request.params = request := by
  unfold codexRequest
  dsimp only
  cases input with
  | items entries =>
    dsimp only [systemTexts]
    by_cases hp :
        (instructionSeparator.intercalate
          (instructions.toList ++ systemTextsOfItems entries)).utf8ByteSize >
          codexInlineInstructionLimit
    · have hsys : systemTextsOfItems (.developer
          (instructionSeparator.intercalate
            (instructions.toList ++ systemTextsOfItems entries)) ::
          entries.filter (fun item => !isSystem item)) = [] := by
        rw [systemTextsOfItems_cons_developer, systemTextsOfItems_filter_nonSystem]
      have hfil : ((.developer
          (instructionSeparator.intercalate
            (instructions.toList ++ systemTextsOfItems entries)) ::
          entries.filter (fun item => !isSystem item)).filter (fun item => !isSystem item)) =
          .developer (instructionSeparator.intercalate
            (instructions.toList ++ systemTextsOfItems entries)) ::
          entries.filter (fun item => !isSystem item) := by
        rw [List.filter_cons, filter_nonSystem_idempotent]
        rfl
      simp only [hp, ↓reduceIte, systemTexts, Option.toList_some, hsys, List.append_nil,
        intercalate_singleton, codex_base_instructions_within_limit, hfil,
        filter_supported_params_idempotent]
    · have hsys : systemTextsOfItems (entries.filter (fun item => !isSystem item)) = [] :=
        systemTextsOfItems_filter_nonSystem entries
      simp only [hp, ↓reduceIte, systemTexts, Option.toList_some, hsys, List.append_nil,
        intercalate_singleton, filter_nonSystem_idempotent, filter_supported_params_idempotent]
  | text content =>
    dsimp only [systemTexts]
    simp only [List.append_nil]
    by_cases hp :
        (instructionSeparator.intercalate instructions.toList).utf8ByteSize >
          codexInlineInstructionLimit
    · have hsys : systemTextsOfItems
          [.developer (instructionSeparator.intercalate instructions.toList),
           .user content] = [] := rfl
      have hfil : ([.developer (instructionSeparator.intercalate instructions.toList),
          .user content].filter (fun item => !isSystem item)) =
          [.developer (instructionSeparator.intercalate instructions.toList),
           .user content] := rfl
      simp only [hp, ↓reduceIte, systemTexts, Option.toList_some, hsys, List.append_nil,
        intercalate_singleton, codex_base_instructions_within_limit, hfil,
        filter_supported_params_idempotent]
    · simp only [hp, ↓reduceIte, systemTexts, Option.toList_some, List.append_nil,
        intercalate_singleton, filter_supported_params_idempotent]

theorem codex_every_system_item_reaches_instructions :
    (codexRequest none (.items [.system "a", .other, .system "b"]) []).instructions = "a\n\nb" ∧
      (codexRequest none (.items [.other]) []).instructions = "" ∧
      (codexRequest (some "a") (.items [.other]) []).instructions = "a" := by
  native_decide

structure CodexCase where
  name : String
  instructions : Option String
  input : CodexInput
  params : List String
  expected : CodexRequest

def codexCase (name : String) (instructions : Option String) (input : CodexInput)
    (params : List String) : CodexCase :=
  { name, instructions, input, params,
    expected := codexRequest instructions input params }

private def repeatChar (c : Char) (n : Nat) : String :=
  String.mk (List.replicate n c)

def codexCases : List CodexCase :=
  let exactlyLimit := repeatChar 'a' codexInlineInstructionLimit
  let overLimit := repeatChar 'a' (codexInlineInstructionLimit + 1)
  let multibyte128 := repeatChar 'é' 64
  let multibyte129 := repeatChar '€' 43
  let halfA := repeatChar 'a' 70
  let halfB := repeatChar 'b' 70
  [ codexCase "no_system_item" none (.items [.other]) ["model", "temperature"]
  , codexCase "one_system_item" none (.items [.system "Be brief.", .other]) ["model"]
  , codexCase "two_system_items" none
      (.items [.system "First.", .system "Second.", .other]) ["model"]
  , codexCase "system_item_after_input" none
      (.items [.system "First.", .other, .system "Later.", .other]) ["model"]
  , codexCase "empty_system_item" none (.items [.system "", .other]) ["model"]
  , codexCase "instructions_already_hoisted" (some "First.") (.items [.other]) ["model"]
  , codexCase "hoisted_instructions_lead" (some "First.")
      (.items [.other, .system "Later."]) ["model"]
  , codexCase "unsupported_params" none (.items [.system "Be brief.", .other])
      ["model", "max_output_tokens", "temperature", "top_p", "tool_choice"]
  , codexCase "boundary_128_bytes_stays_inline" none
      (.items [.system exactlyLimit, .other]) ["model"]
  , codexCase "large_system_item_promoted" none
      (.items [.system overLimit, .other]) ["model"]
  , codexCase "multibyte_128_bytes_stays_inline" none
      (.items [.system multibyte128, .other]) ["model"]
  , codexCase "multibyte_129_bytes_promoted" none
      (.items [.system multibyte129, .other]) ["model"]
  , codexCase "large_combined_system_items_promoted" none
      (.items [.system halfA, .other, .system halfB, .other]) ["model"]
  , codexCase "large_hoisted_instructions_promoted" (some overLimit)
      (.items [.other]) ["model"]
  , codexCase "existing_developer_item_preserved_inline" none
      (.items [.system "Be brief.", .developer "Prior.", .other]) ["model"]
  , codexCase "existing_developer_item_preserved_after_promotion" none
      (.items [.system overLimit, .developer "Prior.", .other]) ["model"]
  , codexCase "already_promoted_is_idempotent"
      (some codexDeveloperBaseInstructions)
      (.items [.developer overLimit, .other]) ["model"]
  , codexCase "string_input_untouched_when_inline" (some "Be brief.")
      (.text "Summarize this") ["model"]
  , codexCase "string_input_preserved_on_promotion" (some overLimit)
      (.text "Summarize this") ["model"] ]

def sentEffort (endpoint : String) (advertised : Option (List String))
    (requested : Option String) : Option String :=
  if atXaiApi endpoint then
    advertised.bind (fun choices => requested.filter (· ∈ choices))
  else requested

theorem xai_sent_effort_is_advertised (advertised : Option (List String))
    (requested : Option String) (e : String)
    (h : sentEffort xaiApiEndpoint advertised requested = some e) :
    ∃ choices, advertised = some choices ∧ e ∈ choices := by
  have hx : atXaiApi xaiApiEndpoint = true := by native_decide
  cases advertised with
  | none => simp [sentEffort, hx] at h
  | some choices =>
    cases requested with
    | none => simp [sentEffort, hx] at h
    | some r =>
      simp [sentEffort, hx, Option.filter] at h
      obtain ⟨hm, rfl⟩ := h
      exact ⟨choices, rfl, hm⟩

theorem xai_unknown_support_omitted (requested : Option String) :
    sentEffort xaiApiEndpoint none requested = none := by
  have hx : atXaiApi xaiApiEndpoint = true := by native_decide
  simp [sentEffort, hx]

theorem xai_unadvertised_effort_omitted (requested : Option String) :
    sentEffort xaiApiEndpoint (some []) requested = none := by
  have hx : atXaiApi xaiApiEndpoint = true := by native_decide
  cases requested <;> simp [sentEffort, hx, Option.filter]

theorem other_endpoints_send_requested (endpoint : String)
    (advertised : Option (List String)) (requested : Option String)
    (h : atXaiApi endpoint = false) :
    sentEffort endpoint advertised requested = requested := by
  simp [sentEffort, h]

def grok43Efforts : List String := ["none", "low", "medium", "high", "xhigh"]
def grok45Efforts : List String := ["low", "medium", "high", "xhigh"]

theorem grok_4_3_keeps_none :
    sentEffort xaiApiEndpoint (some grok43Efforts) (some "none") = some "none" ∧
      sentEffort xaiApiEndpoint (some grok45Efforts) (some "none") = none := by
  native_decide

structure EffortCase where
  name : String
  endpoint : String
  advertised : Option (List String)
  requested : Option String
  expected : Option String

def effortCase (name endpoint : String) (advertised : Option (List String))
    (requested : Option String) : EffortCase :=
  { name, endpoint, advertised, requested,
    expected := sentEffort endpoint advertised requested }

def effortCases : List EffortCase :=
  [ effortCase "xai_grok_4_3_none_sent" xaiApiEndpoint (some grok43Efforts)
      (some "none")
  , effortCase "xai_grok_4_5_high_sent" xaiApiEndpoint (some grok45Efforts)
      (some "high")
  , effortCase "xai_grok_4_5_none_omitted" xaiApiEndpoint (some grok45Efforts)
      (some "none")
  , effortCase "xai_grok_4_3_minimal_omitted" xaiApiEndpoint (some grok43Efforts)
      (some "minimal")
  , effortCase "xai_grok_4_20_low_omitted" xaiApiEndpoint (some []) (some "low")
  , effortCase "xai_uncatalogued_high_omitted" xaiApiEndpoint none (some "high")
  , effortCase "xai_unset_effort" xaiApiEndpoint (some grok45Efforts) none
  , effortCase "xai_trailing_slash_low_sent" "https://api.x.ai/v1/"
      (some grok43Efforts) (some "low")
  , effortCase "openai_unknown_high_sent" "https://api.openai.com/v1" none
      (some "high")
  , effortCase "local_empty_low_sent" "http://127.0.0.1:11434/v1" (some [])
      (some "low") ]

end PromptAssembly.ResponsesStorage
