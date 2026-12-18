namespace PromptAssembly.ToolCallIdentity

structure Identity where
  nativeId : String
  callId : Option String
  deriving DecidableEq, Repr

/-- Responses requires a call ID on both a tool announcement and its result.
Other providers may retain only their native tool-use ID. Filling the absent
wire field reuses that identity; it does not rename the stored call or replace
an explicit provider call ID. Apply only to the transient provider view. -/
def project (responses : Bool) (identity : Identity) : Identity :=
  if responses then
    { identity with callId := some (identity.callId.getD identity.nativeId) }
  else identity

/-- An OpenAI function-call item ID is an optional provider-issued handle,
distinct from the call/result correlation ID. Foreign native tool-use IDs
must not be presented as those handles, and a provider-issued `fc_` handle
must be omitted unless a reasoning item accompanies it in the same assistant
message. External premise: OpenAI's Responses API rejects a provider-issued
`fc_` function_call item without its required `rs_` reasoning item with HTTP
400 while accepting the item without `id` (correlated by `call_id`). -/
def openAiItemId (hasReasoning : Bool) (id : String) : Option String :=
  if hasReasoning && id.startsWith "fc_" then some id else none

/-- An OpenAI assistant message item ID must be omitted unless a reasoning
item accompanies it in the same assistant message (and empty IDs are omitted).
External premise: OpenAI's Responses API rejects a provider-issued `msg_` item
without its required `rs_` reasoning item with HTTP 400; omitting the stored ID
lets the OpenAI dialect assign a synthetic `msg_gents_*` handle (and Codex omit
`id`). -/
def openAiAssistantMessageId (hasReasoning : Bool) (id : Option String) : Option String :=
  if hasReasoning then id.filter (fun value => !value.isEmpty) else none

theorem foreign_item_id_omitted (hasReasoning : Bool) (id : String)
    (foreign : id.startsWith "fc_" = false) :
    openAiItemId hasReasoning id = none := by simp [openAiItemId, foreign]

theorem item_id_without_reasoning_omitted (id : String) :
    openAiItemId false id = none := by simp [openAiItemId]

theorem provider_item_id_preserved_with_reasoning (id : String)
    (native : id.startsWith "fc_" = true) :
    openAiItemId true id = some id := by simp [openAiItemId, native]

theorem assistant_message_id_without_reasoning_omitted (id : Option String) :
    openAiAssistantMessageId false id = none := rfl

theorem assistant_message_id_empty_omitted (hasReasoning : Bool) :
    openAiAssistantMessageId hasReasoning (some "") = none := by
  cases hasReasoning <;> rfl

theorem assistant_message_id_preserved_with_reasoning (id : String)
    (nonEmpty : id.isEmpty = false) :
    openAiAssistantMessageId true (some id) = some id := by
  simp [openAiAssistantMessageId, Option.filter, nonEmpty]

theorem responses_call_id_present (identity : Identity) :
    (project true identity).callId.isSome = true := rfl

theorem native_id_preserved (responses : Bool) (identity : Identity) :
    (project responses identity).nativeId = identity.nativeId := by
  cases responses <;> rfl

theorem explicit_call_id_preserved (responses : Bool) (id call : String) :
    project responses ⟨id, some call⟩ = ⟨id, some call⟩ := by
  cases responses <;> rfl

theorem absent_responses_id_reuses_native (id : String) :
    project true ⟨id, none⟩ = ⟨id, some id⟩ := rfl

theorem other_wire_unchanged (identity : Identity) :
    project false identity = identity := rfl

theorem idempotent (responses : Bool) (identity : Identity) :
    project responses (project responses identity) = project responses identity := by
  cases responses <;> rfl

theorem matching_pair_preserved (responses : Bool) (call result : Identity)
    (same : call = result) :
    project responses call = project responses result := congrArg (project responses) same

end PromptAssembly.ToolCallIdentity
