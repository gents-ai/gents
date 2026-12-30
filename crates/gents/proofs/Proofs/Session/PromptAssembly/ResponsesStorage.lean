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
and a strict tool. In addition, large custom top-level `instructions` strings
(> `codexInlineInstructionLimit` UTF-8 bytes) do not prefix-cache across turns
on the Codex backend, whereas placing them in a leading `role: "developer"`
item in `input` with a short constant `instructions`
(`codexDeveloperBaseInstructions`) preserves prefix caching. So every system
item's text is collected in input order after any instructions the body already
carries, joined by a blank line; instructions up to
`codexInlineInstructionLimit` UTF-8 bytes stay in `instructions` (empty when no
system item is present), and larger instructions are promoted to a leading
`developer` item while sending `codexDeveloperBaseInstructions` in
`instructions`. The transport fields do not depend on the instructions, and the
patch is idempotent.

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
  | other
  deriving DecidableEq, Repr

def isSystem : Item → Bool
  | .system _ => true
  | .developer _ | .other => false

def instructionSeparator : String := "\n\n"

def codexInlineInstructionLimit : Nat := 128

def codexDeveloperBaseInstructions : String :=
  "Follow the developer instructions."

def systemTexts (input : List Item) : List String :=
  input.filterMap fun
    | .system text => some text
    | .developer _ | .other => none

def codexUnsupportedParams : List String :=
  ["max_output_tokens", "temperature", "top_p"]

structure CodexRequest where
  instructions : String
  input : List Item
  params : List String
  storage : Storage
  stream : Bool
  strictTools : Bool
  deriving DecidableEq, Repr

def codexRequest (instructions : Option String) (input : List Item)
    (params : List String) : CodexRequest :=
  let hoisted :=
    instructionSeparator.intercalate (instructions.toList ++ systemTexts input)
  let nonSystem := input.filter (fun item => !isSystem item)
  let promote := hoisted.utf8ByteSize > codexInlineInstructionLimit
  { instructions := if promote then codexDeveloperBaseInstructions else hoisted
    input := if promote then .developer hoisted :: nonSystem else nonSystem
    params := params.filter (· ∉ codexUnsupportedParams)
    storage := storage .chatGptCodex .responses ""
    stream := true
    strictTools := false }

private theorem systemTexts_cons_developer (text : String) (tail : List Item) :
    systemTexts (.developer text :: tail) = systemTexts tail := rfl

private theorem systemTexts_cons_other (tail : List Item) :
    systemTexts (.other :: tail) = systemTexts tail := rfl

private theorem systemTexts_filter_nonSystem (input : List Item) :
    systemTexts (input.filter (fun item => !isSystem item)) = [] := by
  induction input with
  | nil => rfl
  | cons head tail ih =>
    cases head with
    | system _ =>
      rw [List.filter_cons]
      simpa [isSystem] using ih
    | developer text =>
      rw [List.filter_cons]
      simp only [isSystem, Bool.not_false, ↓reduceIte, systemTexts_cons_developer]
      exact ih
    | other =>
      rw [List.filter_cons]
      simp only [isSystem, Bool.not_false, ↓reduceIte, systemTexts_cons_other]
      exact ih

private theorem filter_nonSystem_idempotent (input : List Item) :
    (input.filter (fun item => !isSystem item)).filter (fun item => !isSystem item) =
      input.filter (fun item => !isSystem item) := by
  induction input with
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
    (input : List Item) (params : List String) :
    let request := codexRequest instructions input params
    request.storage = { store := some false, includes := [encryptedReasoningInclude] } ∧
      request.stream = true ∧ request.strictTools = false := by
  simp [codexRequest, storage, stateless, requestsEncryptedWithoutReasoning]

theorem codex_input_keeps_no_system_item (instructions : Option String)
    (input : List Item) (params : List String) (item : Item)
    (h : item ∈ (codexRequest instructions input params).input) :
    isSystem item = false := by
  unfold codexRequest at h
  dsimp only at h
  split at h
  · simp only [List.mem_cons] at h
    rcases h with rfl | hmem
    · rfl
    · simp only [List.mem_filter, Bool.not_eq_true'] at hmem
      exact hmem.2
  · simp only [List.mem_filter, Bool.not_eq_true'] at h
    exact h.2

theorem codex_sends_no_unsupported_param (instructions : Option String)
    (input : List Item) (params : List String) (param : String)
    (h : param ∈ (codexRequest instructions input params).params) :
    param ∉ codexUnsupportedParams := by
  simp [codexRequest] at h
  simpa using h.2

theorem codex_large_instructions_promoted_to_leading_developer
    (instructions : Option String) (input : List Item) (params : List String)
    (h : (instructionSeparator.intercalate (instructions.toList ++ systemTexts input)).utf8ByteSize >
      codexInlineInstructionLimit) :
    let hoisted := instructionSeparator.intercalate (instructions.toList ++ systemTexts input)
    let request := codexRequest instructions input params
    request.instructions = codexDeveloperBaseInstructions ∧
      request.input.head? = some (.developer hoisted) := by
  simp [codexRequest, h]

theorem codex_request_is_idempotent (instructions : Option String)
    (input : List Item) (params : List String) :
    let request := codexRequest instructions input params
    codexRequest (some request.instructions) request.input request.params = request := by
  unfold codexRequest
  dsimp only
  split
  · next h =>
    have hsys : systemTexts (.developer
        (instructionSeparator.intercalate (instructions.toList ++ systemTexts input)) ::
        input.filter (fun item => !isSystem item)) = [] := by
      rw [systemTexts_cons_developer, systemTexts_filter_nonSystem]
    have hfil : ((.developer
        (instructionSeparator.intercalate (instructions.toList ++ systemTexts input)) ::
        input.filter (fun item => !isSystem item)).filter (fun item => !isSystem item)) =
        .developer (instructionSeparator.intercalate (instructions.toList ++ systemTexts input)) ::
        input.filter (fun item => !isSystem item) := by
      rw [List.filter_cons, filter_nonSystem_idempotent]
      rfl
    simp only [Option.toList_some, hsys, List.append_nil, intercalate_singleton,
      codex_base_instructions_within_limit, ↓reduceIte, hfil, filter_supported_params_idempotent]
  · next h =>
    have hsys : systemTexts (input.filter (fun item => !isSystem item)) = [] :=
      systemTexts_filter_nonSystem input
    simp only [Option.toList_some, hsys, List.append_nil, intercalate_singleton, h,
      ↓reduceIte, filter_nonSystem_idempotent, filter_supported_params_idempotent]

theorem codex_every_system_item_reaches_instructions :
    (codexRequest none [.system "a", .other, .system "b"] []).instructions = "a\n\nb" ∧
      (codexRequest none [.other] []).instructions = "" ∧
      (codexRequest (some "a") [.other] []).instructions = "a" := by
  native_decide

structure CodexCase where
  name : String
  instructions : Option String
  input : List Item
  params : List String
  expected : CodexRequest

def codexCase (name : String) (instructions : Option String) (input : List Item)
    (params : List String) : CodexCase :=
  { name, instructions, input, params,
    expected := codexRequest instructions input params }

private def repeatChar (c : Char) (n : Nat) : String :=
  String.mk (List.replicate n c)

def codexCases : List CodexCase :=
  let exactlyLimit := repeatChar 'a' codexInlineInstructionLimit
  let overLimit := repeatChar 'a' (codexInlineInstructionLimit + 1)
  let halfA := repeatChar 'a' 70
  let halfB := repeatChar 'b' 70
  [ codexCase "no_system_item" none [.other] ["model", "temperature"]
  , codexCase "one_system_item" none [.system "Be brief.", .other] ["model"]
  , codexCase "two_system_items" none
      [.system "First.", .system "Second.", .other] ["model"]
  , codexCase "system_item_after_input" none
      [.system "First.", .other, .system "Later.", .other] ["model"]
  , codexCase "empty_system_item" none [.system "", .other] ["model"]
  , codexCase "instructions_already_hoisted" (some "First.") [.other] ["model"]
  , codexCase "hoisted_instructions_lead" (some "First.")
      [.other, .system "Later."] ["model"]
  , codexCase "unsupported_params" none [.system "Be brief.", .other]
      ["model", "max_output_tokens", "temperature", "top_p", "tool_choice"]
  , codexCase "boundary_128_bytes_stays_inline" none
      [.system exactlyLimit, .other] ["model"]
  , codexCase "large_system_item_promoted" none
      [.system overLimit, .other] ["model"]
  , codexCase "large_combined_system_items_promoted" none
      [.system halfA, .other, .system halfB, .other] ["model"]
  , codexCase "large_hoisted_instructions_promoted" (some overLimit)
      [.other] ["model"]
  , codexCase "existing_developer_item_preserved_inline" none
      [.system "Be brief.", .developer "Prior.", .other] ["model"]
  , codexCase "existing_developer_item_preserved_after_promotion" none
      [.system overLimit, .developer "Prior.", .other] ["model"]
  , codexCase "already_promoted_is_idempotent"
      (some codexDeveloperBaseInstructions)
      [.developer overLimit, .other] ["model"] ]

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
