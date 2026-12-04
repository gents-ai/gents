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
  currentProviderTurn : Bool
  currentCaptureScope : Bool
  pastLatestUserInput : Bool
  announcesTools : Bool
  unsignedText : Bool
  deriving DecidableEq, Repr

/-- Only an opted-in Chat Completions profile may replay unsigned plaintext
from a provider turn in the active execution of this request after the latest
user input. Only tool
announcements replay reasoning, so earlier answers and their reasoning cannot
become part of a new tool continuation.
External premise: compatible templates consume assistant reasoning alongside
the tool calls on the Chat Completions wire.
https://docs.vllm.ai/projects/recipes/en/stable/DeepSeek/DeepSeek-V3_2.html -/
def keep (o : Observation) : Bool :=
  o.enabled && o.currentProviderTurn && o.currentCaptureScope && o.pastLatestUserInput &&
    o.announcesTools && o.unsignedText

theorem disabled (o : Observation) (h : o.enabled = false) : keep o = false := by
  simp [keep, h]

theorem earlier_request (o : Observation) (h : o.currentProviderTurn = false) :
    keep o = false := by simp [keep, h]

theorem earlier_capture_scope (o : Observation) (h : o.currentCaptureScope = false) :
    keep o = false := by simp [keep, h]

theorem earlier_user_input (o : Observation) (h : o.pastLatestUserInput = false) :
    keep o = false := by simp [keep, h]

theorem opaque_is_excluded (o : Observation) (h : o.unsignedText = false) : keep o = false := by
  simp [keep, h]

end PromptAssembly.PlaintextReplay
