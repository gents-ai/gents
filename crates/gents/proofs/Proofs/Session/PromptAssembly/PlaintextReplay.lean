namespace PromptAssembly.PlaintextReplay

inductive Wire where
  | vllmChat | compatibleChat | other
  deriving DecidableEq, Repr

/-- vLLM consumes the modern assistant field, which it also exposes to
templates under the historical name. Compatible endpoints may instead expose
the DeepSeek Chat Completions field directly.
External premises: https://github.com/vllm-project/vllm/blob/v0.29.0/vllm/entrypoints/chat_utils.py
and https://api-docs.deepseek.com/guides/thinking_mode . -/
def wireField : Wire → Option String
  | .vllmChat => some "reasoning"
  | .compatibleChat => some "reasoning_content"
  | .other => none

structure Observation where
  enabled : Bool
  providerTurn : Bool
  currentRequest : Bool
  currentCaptureScope : Bool
  coveredByPruneCursor : Bool
  hasVisibleContent : Bool
  unsignedText : Bool
  deriving DecidableEq, Repr

/-- Decision (maintainer, 2026-12-10): when an opted-in Chat Completions
profile enables `replay_plaintext_reasoning`, unsigned plaintext reasoning from
verified `ProviderTurn` rows with visible content (text or tool calls) is
preserved across both intra-request tool continuations and warm cross-request
follow-ups so the server KV prefix cache stays unbroken (`100%` prefix reuse on
preserved-thinking servers such as Hyperflare Qwen4, vs `<1%` when stripped at
every user turn). Once the sticky pruning cursor covers an earlier request's
assistant row (`coveredByPruneCursor = true`) after the prompt cache goes cold,
its unsigned reasoning is cleared alongside large tool outputs. Within the
active request (`currentRequest = true`), only rows from the active execution's
capture scope replay so stale/aborted attempts cannot leak.

External premises:
- vLLM / Hyperflare Chat Completions preserved-thinking templates accept
  assistant reasoning (`reasoning` / `reasoning_content`) across multi-turn
  histories and keep exact KV prefix hits when prior assistant reasoning is
  preserved verbatim.
- Anthropic / frontier context editing clears old thinking blocks only when
  pruning cold/stale history rather than mutating a warm prefix. -/
def keep (o : Observation) : Bool :=
  o.enabled && o.providerTurn && (!o.currentRequest || o.currentCaptureScope) &&
    !o.coveredByPruneCursor && o.hasVisibleContent && o.unsignedText

theorem disabled (o : Observation) (h : o.enabled = false) : keep o = false := by
  simp [keep, h]

theorem non_provider_turn (o : Observation) (h : o.providerTurn = false) : keep o = false := by
  simp [keep, h]

theorem current_request_stale_scope (o : Observation) (hReq : o.currentRequest = true)
    (hScope : o.currentCaptureScope = false) : keep o = false := by
  simp [keep, hReq, hScope]

theorem covered_by_prune_cursor (o : Observation) (h : o.coveredByPruneCursor = true) :
    keep o = false := by
  simp [keep, h]

theorem warm_prior_request_preserved (o : Observation) (hEn : o.enabled = true)
    (hProv : o.providerTurn = true) (hReq : o.currentRequest = false)
    (hPruned : o.coveredByPruneCursor = false) (hVis : o.hasVisibleContent = true)
    (hText : o.unsignedText = true) : keep o = true := by
  simp [keep, hEn, hProv, hReq, hPruned, hVis, hText]

theorem reasoning_only_excluded (o : Observation) (h : o.hasVisibleContent = false) :
    keep o = false := by
  simp [keep, h]

theorem opaque_is_excluded (o : Observation) (h : o.unsignedText = false) : keep o = false := by
  simp [keep, h]

end PromptAssembly.PlaintextReplay
