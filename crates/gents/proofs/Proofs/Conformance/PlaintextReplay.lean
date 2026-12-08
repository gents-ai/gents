import Proofs.Session.PromptAssembly.PlaintextReplay
import Proofs.Conformance.Family

namespace PromptAssembly.PlaintextReplay

open Lean

deriving instance ToJson for Observation

@[conformance_family]
def retention : Conformance.Family Observation Bool where
  inputs := [false, true].flatMap fun enabled =>
    [false, true].flatMap fun current =>
      [false, true].flatMap fun currentScope =>
        [false, true].flatMap fun afterInput =>
          [false, true].flatMap fun tools =>
            [false, true].map fun text => ⟨enabled, current, currentScope, afterInput, tools, text⟩
  model := keep

structure WireInput where
  provider : String
  api : String
  deriving ToJson

private def wires : List (WireInput × Wire) :=
  [ (⟨"Vllm", "chat_completions"⟩, .vllmChat)
  , (⟨"OpenAiCompatible", "chat_completions"⟩, .compatibleChat)
  , (⟨"Vllm", "responses"⟩, .other)
  , (⟨"OpenAiCompatible", "responses"⟩, .other)
  , (⟨"XaiGrokOAuth", "chat_completions"⟩, .other)
  , (⟨"OpenRouter", "chat_completions"⟩, .other)
  ]

@[conformance_family]
def fieldName : Conformance.Family WireInput (Option String) where
  inputs := wires.map Prod.fst
  model := fun input =>
    wires.find? (fun (sample, _) => sample.provider == input.provider && sample.api == input.api)
      |>.bind (fun (_, wire) => wireField wire)

end PromptAssembly.PlaintextReplay
