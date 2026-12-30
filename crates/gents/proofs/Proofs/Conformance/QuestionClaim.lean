import Proofs.Session.Question.Reply
import Proofs.Store.Identity.QuestionAccess
import Proofs.Conformance.Family

namespace Conformance.QuestionReplyContracts
open Lean Question Question.Reply

/-- One claim of a reply. `source` is `"none"` when the request names no
source document, `"other"` when it names a document that is not a question,
and `"question"` otherwise. `held` is the stored question's state:
`"open"`, `"withdrawn"`, `"answered_here"` when this request's answer is
already stored, or `"answered_elsewhere"`. The signer's permission is always
observed here: an unavailable observation is not reproducible against a
store. `accepted` is whether the reply's response fits the question and its
signed content is that response's rendering. Besides the signer, the question
has a second recipient. `signerIsAsker` is whether the signer is the
question's asker. -/
structure ClaimInput where
  interactive : Bool
  source : String
  authenticated : Bool
  sameSession : Bool
  sameAgent : Bool
  signerMayAnswer : Bool
  accepted : Bool
  held : String
  signerIsAsker : Bool := false
  deriving ToJson

/-- `admitted` is whether the claim commits; `creates` is whether it stores a
new answer and marks the question answered. `recipientsRead` is whether every
recipient of the question, the second one included, can read a created
answer; `outsiderReads` whether someone the question was not put to can. -/
structure ClaimOutput where
  admitted : Bool
  creates : Bool
  recipientsRead : Bool
  outsiderReads : Bool
  deriving ToJson

private def filed (held : String) (sameSession sameAgent : Bool) : Filed :=
  { docId := "question", questionKey := "key", nodeDid := "node", askerDid := "agent"
    addresseeDid := "person"
    origin := some ⟨if sameSession then "session" else "elsewhere", "asking",
      if sameAgent then "agent" else "someone"⟩
    status := match held with
      | "open" => .open
      | "withdrawn" => .withdrawn
      | _ => .answered }

private def claimedOf (i : ClaimInput) : Claimed :=
  { requestDocId := "reply", sourceDocId := if i.source == "none" then none else some "source"
    nodeDid := "node", agentDid := "agent", sessionId := "session"
    signer := if i.signerIsAsker then "agent" else "person"
    interactive := i.interactive, authenticated := i.authenticated }

private def recordOf (i : ClaimInput) : Option Record :=
  if i.source != "question" then none
  else
    let question := filed i.held i.sameSession i.sameAgent
    some { question
           answers := match i.held with
             | "answered_here" => [answerOf (claimedOf i) question]
             | "answered_elsewhere" =>
                 [{ questionDocId := question.docId, answererDid := "person"
                    replyRequestDocId := some "earlier" }]
             | _ => [] }

open Identity.QuestionAccess in
private def created : ClaimOutput :=
  { admitted := true, creates := true
    recipientsRead := onAnswer fixture "user" "read" && onAnswer fixture "partner" "read"
    outsiderReads := onAnswer fixture "other" "read" }

private def observe : Outcome → ClaimOutput
  | .untouched | .unchanged =>
      { admitted := true, creates := false, recipientsRead := false, outsiderReads := false }
  | .refused _ =>
      { admitted := false, creates := false, recipientsRead := false, outsiderReads := false }
  | .answered _ => created

@[conformance_family]
def claim : Family ClaimInput ClaimOutput where
  inputs :=
    [ { interactive := false, source := "question", authenticated := true, sameSession := true
        sameAgent := true, signerMayAnswer := true, accepted := true, held := "open" }
    , { interactive := true, source := "none", authenticated := true, sameSession := true
        sameAgent := true, signerMayAnswer := true, accepted := true, held := "open" }
    , { interactive := true, source := "other", authenticated := true, sameSession := true
        sameAgent := true, signerMayAnswer := true, accepted := true, held := "open" } ] ++
    (["open", "withdrawn", "answered_here", "answered_elsewhere"].flatMap fun held =>
      [false, true].flatMap fun authenticated =>
        [false, true].flatMap fun sameSession =>
          [false, true].flatMap fun sameAgent =>
            [false, true].flatMap fun signerMayAnswer =>
              [false, true].map fun accepted =>
                { interactive := true, source := "question", authenticated, sameSession
                  sameAgent, signerMayAnswer, accepted, held }) ++
    [true, false].map fun signerMayAnswer =>
      ({ interactive := true, source := "question", authenticated := true, sameSession := true
         sameAgent := true, signerMayAnswer, accepted := true, held := "open"
         signerIsAsker := true } : ClaimInput)
  model := fun i =>
    observe (Question.Reply.claim (claimedOf i) (recordOf i) (some i.signerMayAnswer) i.accepted)

end Conformance.QuestionReplyContracts
