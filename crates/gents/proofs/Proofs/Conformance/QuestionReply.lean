import Proofs.Clients.ClientShell.QuestionReply
import Proofs.Conformance.Family
import Lean

namespace Conformance.QuestionReply
open Lean

structure QuestionInput where
  name : String
  operation : String
  person : Bool
  requestSource : Option String
  evidenceSource : Option String
  deriving ToJson

structure QuestionOutput where
  source : Option String
  deriving ToJson

@[conformance_family]
def source : Family QuestionInput QuestionOutput where
  inputs :=
    [ ("evidence", true, some "question", some "question"),
      ("mismatched_evidence", true, some "question", some "other"),
      ("no_evidence", true, some "question", none),
      ("empty", true, some "", some ""),
      ("no_request_source", true, none, some "question"),
      ("automated", false, some "question", some "question") ].map
      fun (name, person, requestSource, evidenceSource) =>
        { name, operation := "question_reply_source", person, requestSource, evidenceSource }
  model := fun i =>
    { source := ClientShell.QuestionReply.source i.person i.requestSource i.evidenceSource }

end Conformance.QuestionReply
