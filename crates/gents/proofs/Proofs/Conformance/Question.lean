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

structure WaitInput where
  shape : Shape
  status : String
  sameRequest : Bool
  completed : Bool
  deriving ToJson

structure WaitOutput where
  waiting : Bool
  deriving ToJson

private def waitShapes : List Shape :=
  [false, true].flatMap fun optional =>
    [ { optional, multiSelect := false, freeText := false
        prompts := [none, none], recommendedOrder := none }
    , { optional, multiSelect := false, freeText := true
        prompts := [], recommendedOrder := none }
    , { optional, multiSelect := false, freeText := false
        prompts := [none], recommendedOrder := none } ]

@[conformance_family]
def awaiting : Family WaitInput WaitOutput where
  inputs := waitShapes.flatMap fun shape =>
    ["open", "answered", "withdrawn"].flatMap fun status =>
      [false, true].flatMap fun sameRequest =>
        [false, true].map fun completed => { shape, status, sameRequest, completed }
  model := fun i =>
    { waiting := match Status.fromDefraDB? i.status with
        | some status => awaitingAnswer i.shape status i.sameRequest i.completed
        | none => false }

structure WithdrawInput where
  status : String
  deriving ToJson

/-- The status a withdrawal leaves; none when the question is already closed
and the withdrawal changes nothing. -/
structure WithdrawOutput where
  after : Option String
  deriving ToJson

private def recordAt (status : Status) : Record :=
  { question := { docId := "question", questionKey := "key", nodeDid := "node"
                  askerDid := "agent", addresseeDid := "person", origin := none, status }
    answers := match status with
      | .answered => [{ questionDocId := "question", answererDid := "person"
                        replyRequestDocId := none }]
      | .open | .withdrawn => [] }

@[conformance_family]
def withdraw : Family WithdrawInput WithdrawOutput where
  inputs := ["open", "answered", "withdrawn", "acted"].map fun status => { status }
  model := fun i =>
    { after := (Status.fromDefraDB? i.status).bind fun status =>
        (step? (recordAt status) .withdraw).map (·.question.status.toDefraDB) }

end Conformance.QuestionContracts
