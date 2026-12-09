import Proofs.Runtime.CompletionParameters
import Proofs.Conformance.Family

namespace Runtime.CompletionParameters
open Lean Conformance

@[conformance_family]
def reasoningProfileParams : Family ReasoningInput (Option String) :=
  ⟨["OpenAiCompatible", "Vllm", "OpenRouter", "ChatGptCodex", "XaiGrokOAuth", "GoogleAiUltra",
    "ClaudeCliSubscription", "AnthropicApiKey", "AnthropicCompatible", "ClaudeBedrock", "ClaudeVertex",
    "ClaudeFoundry", "ClaudeAnthropicAws", "ClaudeMantle", "ClaudeGoogleCloud", "ClaudeGateway"].flatMap
    (fun provider => [false, true].flatMap fun responses =>
      [none, some "none", some "minimal", some "low", some "medium", some "high", some "xhigh", some "max", some "ultra"].map
        fun effort => ⟨provider, responses, effort⟩), reasoning⟩

deriving instance ToJson for InferenceRoutingHeader

structure HeaderInput where
  provider : String
  deriving ToJson

@[conformance_family]
def inferenceRoutingHeaderCases : Family HeaderInput InferenceRoutingHeader :=
  ⟨["OpenAiCompatible", "Vllm", "OpenRouter", "ChatGptCodex", "XaiGrokOAuth", "GoogleAiUltra",
    "ClaudeCliSubscription", "AnthropicApiKey", "AnthropicCompatible", "ClaudeBedrock", "ClaudeVertex",
    "ClaudeFoundry", "ClaudeAnthropicAws", "ClaudeMantle", "ClaudeGoogleCloud", "ClaudeGateway"].map
    fun provider => ⟨provider⟩, fun i => inferenceRoutingHeader i.provider⟩

private def cacheInputs : List CacheInput :=
  ["OpenAiCompatible", "Vllm", "ChatGptCodex", "ClaudeCliSubscription", "OpenRouter", "AnthropicApiKey", "AnthropicCompatible", "XaiGrokOAuth", "GoogleAiUltra"].flatMap
    fun provider => [false, true].flatMap fun responses =>
      ["", "  ", " session-456 "].flatMap fun session =>
        ["", "request-123", "next-request"].map fun request => ⟨provider, responses, session, request⟩

@[conformance_family]
def requestAdditionalParams : Family CacheInput (Option String) := ⟨cacheInputs, cache⟩

@[conformance_family]
def openaiCacheScopeParams : Family CacheInput (Option String) :=
  ⟨cacheInputs.filter (·.provider == "OpenAiCompatible"), cache⟩

end Runtime.CompletionParameters
