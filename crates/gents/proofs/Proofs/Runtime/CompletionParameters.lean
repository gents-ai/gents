import Lean
import Proofs.Shared.TextNormalization

namespace Runtime.CompletionParameters
open Lean

structure ReasoningInput where
  provider : String
  responses : Bool
  effort : Option String
  deriving ToJson

/-- vLLM's chat server reads chat_template_kwargs, an extension other
OpenAI-compatible chat servers reject; they take the standard top-level
reasoning_effort. Responses, OpenRouter and Codex accept reasoning.effort;
Messages accepts output_config.effort. Codex supplies medium when its profile
has no effort. Grok rejects effort.
External premise: OpenAI and Venice answer 400 to chat_template_kwargs
(2026-11-22). -/
def reasoning (input : ReasoningInput) : Option String :=
  let effort := input.effort.orElse (fun _ =>
    if input.provider == "ChatGptCodex" then some "medium" else none)
  effort.bind fun effort =>
    if input.provider == "XaiGrokOAuth" then none
    else if input.provider == "Vllm" && !input.responses then
      some (Json.mkObj [("chat_template_kwargs", Json.mkObj
        ([("enable_thinking", toJson (effort != "none"))] ++
          if effort == "none" then [] else [("reasoning_effort", toJson effort)]))]).compress
    else if input.provider == "OpenAiCompatible" && !input.responses then
      some (Json.mkObj [("reasoning_effort", toJson effort)]).compress
    else if ["OpenAiCompatible", "Vllm", "OpenRouter", "ChatGptCodex"].contains input.provider then
      some (Json.mkObj [("reasoning", Json.mkObj [("effort", toJson effort)])]).compress
    else if input.provider == "GoogleAiUltra" then
      some (Json.mkObj [("generation_config", Json.mkObj [("thinking_level", toJson effort)])]).compress
    else some (Json.mkObj [("output_config", Json.mkObj [("effort", toJson effort)])]).compress

structure CacheInput where
  provider : String
  responses : Bool
  session : String
  request : String
  deriving ToJson

def normalized (value : String) : Option String :=
  let value := TextNormalization.canonicalObjective value
  if value.isEmpty then none else some value

/-- A session owns cache affinity across requests. Only providers with an
explicit session parameter receive one; a Claude subscription never invents
session affinity from a request ID.

External premises (2026-12):
- OpenAI Responses API and xAI Responses API accept `prompt_cache_key` for
  sticky prefix-cache routing (`openai_responses_wire/params.rs` allowlists it).
  OpenAI's `/v1/responses` (including ChatGPT Codex) rejects `prompt_cache_key`
  strings longer than 64 characters with HTTP 400; `boundPromptCacheKey`
  preserves keys within 64 UTF-8 bytes and collapses longer keys via a 64-byte
  digest (`openai_responses_wire/params.rs` applies SHA-256 hex for the OpenAI
  and Codex dialects while leaving xAI aligned with `x-grok-conv-id`).
- OpenAI Chat Completions and vLLM Chat Completions accept `user` as a stable
  session identifier; on Responses API, `OpenAiCompatible` and `Vllm` use
  `prompt_cache_key` (vLLM ignores unknown fields or forwards to router;
  compatible servers on `/v1/responses` follow the OpenAI Responses schema).
- xAI Chat Completions has no body cache key; stickiness comes from HTTP header
  `x-grok-conv-id` (`inferenceRoutingHeader`).
- OpenRouter Chat documents HTTP `session_id`/`x-session-id`, not body `user`. -/
def promptCacheKeyMaxBytes : Nat := 64

def boundPromptCacheKey (digest : String → String) (key : String) : String :=
  if key.utf8ByteSize > promptCacheKeyMaxBytes then digest key else key

theorem boundPromptCacheKey_preserves_short (digest : String → String) (key : String)
    (h : key.utf8ByteSize ≤ promptCacheKeyMaxBytes) :
    boundPromptCacheKey digest key = key := by
  have hnot : ¬ (key.utf8ByteSize > promptCacheKeyMaxBytes) := Nat.not_lt.mpr h
  simp [boundPromptCacheKey, hnot]

theorem boundPromptCacheKey_le_max (digest : String → String) (key : String)
    (hdigest : ∀ s, (digest s).utf8ByteSize ≤ promptCacheKeyMaxBytes) :
    (boundPromptCacheKey digest key).utf8ByteSize ≤ promptCacheKeyMaxBytes := by
  unfold boundPromptCacheKey
  split
  · exact hdigest key
  · rename_i h
    exact Nat.le_of_not_lt h

theorem boundPromptCacheKey_idempotent (digest : String → String) (key : String)
    (hdigest : ∀ s, (digest s).utf8ByteSize ≤ promptCacheKeyMaxBytes) :
    boundPromptCacheKey digest (boundPromptCacheKey digest key) =
      boundPromptCacheKey digest key :=
  boundPromptCacheKey_preserves_short digest _ (boundPromptCacheKey_le_max digest key hdigest)

def cache (input : CacheInput) : Option String := do
  let scope ← if input.provider == "ClaudeCliSubscription" then normalized input.session
    else (normalized input.session).orElse (fun _ => normalized input.request)
  let key ← match input.provider with
    | "OpenAiCompatible" | "Vllm" =>
      some (if input.responses then "prompt_cache_key" else "user")
    | "ChatGptCodex" => some "prompt_cache_key"
    | "XaiGrokOAuth" => if input.responses then some "prompt_cache_key" else none
    | "ClaudeCliSubscription" => some "_gents_session_key"
    | _ => none
  some (Json.mkObj [(key, toJson scope)]).compress

/-- HTTP header injected by `gents-inference` for replica/prefix-cache stickiness.
Claude's `X-Claude-Code-Session-Id` stays owned by `gents-claude` (`plan.rs`) and
Codex's `session_id`/`x-codex-turn-state` stays owned by `RoutingAffinity`.

External premises:
- Local vLLM/SGLang/Envoy gateways read `x-session-id` when configured for
  session-sticky replica routing (no-op on single-replica servers).
- xAI documents `x-grok-conv-id` as the HTTP header equivalent of `prompt_cache_key`
  across both Chat and Responses endpoints.
- OpenRouter documents `x-session-id` for sticky routing. -/
inductive InferenceRoutingHeader where
  | xSessionId
  | xGrokConvId
  | none
  deriving DecidableEq, Repr

def inferenceRoutingHeader (provider : String) : InferenceRoutingHeader :=
  match provider with
  | "Vllm" | "OpenAiCompatible" | "OpenRouter" => .xSessionId
  | "XaiGrokOAuth" => .xGrokConvId
  | _ => .none

theorem xai_grok_uses_grok_conv_id :
    inferenceRoutingHeader "XaiGrokOAuth" = .xGrokConvId := rfl

theorem local_vllm_uses_x_session_id :
    inferenceRoutingHeader "Vllm" = .xSessionId := rfl

end Runtime.CompletionParameters
