import Proofs.Session.PromptAssembly.GoogleThinking
import Proofs.Conformance.Family

namespace PromptAssembly.GoogleThinking

open Configuration

attribute [conformance_vocabulary] Model.id

deriving instance Lean.ToJson for Model

/-- One request: the model it names and the canonical effort Gents selected. -/
structure Input where
  model : String
  effort : String
  deriving Lean.ToJson

/-- Every catalog model and one outside it, under every canonical effort. -/
@[conformance_family]
def levels : Conformance.Family Input (Option String) where
  inputs := (Model.all.map Model.id ++ ["gemini-unlisted"]).flatMap fun model =>
    efforts.map fun effort => { model, effort := effort.wireName }
  model := fun input =>
    (efforts.find? (·.wireName == input.effort)).bind fun effort =>
      (thinkingLevel input.model effort).map Level.wireName

end PromptAssembly.GoogleThinking
