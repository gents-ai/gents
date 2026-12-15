import Proofs.Session.Question.Question
import Proofs.Conformance.Family

attribute [conformance_vocabulary] Question.Status.toDefraDB

namespace Question

deriving instance Lean.ToJson for AskDecision

attribute [conformance_function] askDecision

end Question

namespace Conformance.QuestionContracts
open Lean Question

deriving instance ToJson for Shape

structure QuestionOutput where
  valid : Bool
  deriving ToJson

private def promptsFor (count : Nat) : List (List (Option String)) :=
  if count = 0 then [[]]
  else [none, some " ", some "Review this focused change and report the result."].map
    fun first => first :: List.replicate (count - 1) none

private def ordersFor (count : Nat) : List (Option (List Nat)) :=
  let ranks := List.range count
  [none, some ranks, some ranks.reverse, some (0 :: ranks), some [count], some (ranks.drop 1)]

@[conformance_family]
def questions : Family Shape QuestionOutput where
  inputs := [0, 1, 2, 4, 5].flatMap fun count =>
    (promptsFor count).flatMap fun prompts =>
      (ordersFor count).flatMap fun recommendedOrder =>
        [false, true].flatMap fun optional =>
          [false, true].flatMap fun multiSelect =>
            [false, true].map fun freeText =>
              { optional, multiSelect, freeText, prompts, recommendedOrder }
  model := fun shape => { valid := shape.valid }

deriving instance ToJson for Response

structure AnswerInput where
  shape : Shape
  response : Response
  deriving ToJson

structure AnswerOutput where
  accepted : Bool
  deriving ToJson

@[conformance_family]
def answers : Family AnswerInput AnswerOutput where
  inputs := [0, 1, 2, 4, 5].flatMap fun count =>
    [false, true].flatMap fun optional =>
      [false, true].flatMap fun multiSelect =>
        [false, true].flatMap fun freeText =>
          [false, true].flatMap fun skip =>
            [0, 1, 2, 5].flatMap fun selected =>
              [false, true].map fun text =>
                { shape := { optional, multiSelect, freeText
                             prompts := List.replicate count none, recommendedOrder := none }
                  response := { skip, selected, text } }
  model := fun i => { accepted := accepts i.shape i.response }

end Conformance.QuestionContracts
