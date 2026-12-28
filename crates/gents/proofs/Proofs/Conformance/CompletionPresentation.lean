import Proofs.Tools.CompletionPresentation
import Proofs.Conformance.Family

namespace Tools.CompletionPresentation

open Lean

structure Input where
  raw : String
  bytes : Nat
  deriving ToJson

@[conformance_family]
def renderedResult : Conformance.Family Input String where
  inputs :=
    (["", "   ", "  café\n<&>  done", "雪abc", "a &", "a\u00a0b", "abc...",
       "a\t \n雪", "\"'&<>", "plain"].flatMap fun raw =>
      [0, 1, 2, 3, 4, 5, 6, 7, 10, 24].map (Input.mk raw)) ++
    [⟨String.mk (List.replicate 4001 '&'), 4000⟩,
      ⟨String.mk (List.replicate 4000 'a'), 4000⟩]
  model := fun input => result input.raw input.bytes

deriving instance ToJson for ProviderAnswer

@[conformance_family]
def renderedProviderAnswer : Conformance.Family Input ProviderAnswer where
  inputs :=
    (["", "plain", "雪abc", "a &", "\u0000\u0008\u000c\t\n\r", "\"\\&<>"].flatMap fun raw =>
      [0, 1, 2, 3, 4, 5, 6, 7, 10, 24].map (Input.mk raw)) ++
    [⟨String.mk (List.replicate 4000 '"'), 4000⟩,
     ⟨String.mk (List.replicate 4000 '&'), 4000⟩,
     ⟨String.mk (List.replicate 2000 '\\'), 4000⟩]
  model := fun input => providerAnswer input.raw input.bytes

end Tools.CompletionPresentation
