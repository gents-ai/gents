import Proofs.Automation.Mailbox.Reply
import Proofs.Automation.Mailbox.Executable
import Proofs.Conformance.Family
import Proofs.Conformance.Functions.Automation

namespace Conformance.MailboxReplyContracts
open Mailbox

private def baselineItem (status : Status) (receipt : String) : Item :=
  { identity :=
      { itemKey := "notice"
        requesterDid := "owner"
        nodeDid := "node"
        sourceKind := .session
        sourceId := "source"
        kind := .gate }
    status := status
    resolvedDocId := receipt }

private def baselineEnvelope : ReplyEnvelope :=
  { docId := "mailbox-doc", handling := .startRequest, targetNodeDid := "node", agentDid := "repair",
    sessionId := some "session", deadlineValid := true }

private def baselineReply : ReplyEvidence :=
  { requestDocId := "request-doc", sourceDocId := "mailbox-doc", requesterDid := "owner",
    nodeDid := "node", agentDid := "repair", sessionId := "session",
    authenticated := true, recipientAuthorized := true, interactive := true }

private def variants : List (String × ReplyEnvelope × ReplyEvidence) :=
  [ ("matching", baselineEnvelope, baselineReply)
  , ("routed-agent", { baselineEnvelope with targetNodeDid := "repair-agent" },
      { baselineReply with nodeDid := "repair-agent" })
  , ("ack", { baselineEnvelope with handling := .ack }, baselineReply)
  , ("write-document", { baselineEnvelope with handling := .writeDocument }, baselineReply)
  , ("expired-deadline", { baselineEnvelope with deadlineValid := false }, baselineReply)
  , ("empty-mailbox", { baselineEnvelope with docId := "" }, baselineReply)
  , ("empty-target", { baselineEnvelope with agentDid := "" }, baselineReply)
  , ("unbound-session", { baselineEnvelope with sessionId := none }, baselineReply)
  , ("new-client-session", { baselineEnvelope with sessionId := none }, { baselineReply with requesterDid := "other" })
  , ("unauthenticated", baselineEnvelope, { baselineReply with authenticated := false })
  , ("recipient-denied", baselineEnvelope, { baselineReply with recipientAuthorized := false })
  , ("automated", baselineEnvelope, { baselineReply with interactive := false })
  , ("empty-request", baselineEnvelope, { baselineReply with requestDocId := "" })
  , ("empty-requester", baselineEnvelope, { baselineReply with requesterDid := "" })
  , ("foreign-requester", baselineEnvelope, { baselineReply with requesterDid := "other" })
  , ("foreign-agent", baselineEnvelope, { baselineReply with nodeDid := "other" })
  , ("empty-agent", baselineEnvelope, { baselineReply with nodeDid := "" })
  , ("wrong-agent", baselineEnvelope, { baselineReply with agentDid := "other" })
  , ("wrong-session", baselineEnvelope, { baselineReply with sessionId := "other" })
  , ("wrong-source", baselineEnvelope, { baselineReply with sourceDocId := "other" })
  , ("stale-question", { baselineEnvelope with questionCurrent := false }, baselineReply)
  ]

structure ClaimInput where
  variant : String
  status : Status
  resolvedDocId : String
  handling : Handling
  mailboxDocId : String
  targetAgentDid : String
  targetNodeDid : String
  boundSessionId : Option String
  deadlineValid : Bool
  questionCurrent : Bool
  requestDocId : String
  sourceDocId : String
  requesterDid : String
  nodeDid : String
  agentDid : String
  sessionId : String
  authenticated : Bool
  recipientAuthorized : Bool
  interactive : Bool
  deriving Lean.ToJson

structure ClaimOutput where
  accepted : Bool
  postStatus : Option Status
  postResolvedDocId : Option String
  deriving Lean.ToJson

private def claimInput (item : Item) (name : String) (envelope : ReplyEnvelope)
    (reply : ReplyEvidence) : ClaimInput :=
  { variant := name, status := item.status, resolvedDocId := item.resolvedDocId
    handling := envelope.handling, mailboxDocId := envelope.docId
    targetAgentDid := envelope.agentDid, targetNodeDid := envelope.targetNodeDid
    boundSessionId := envelope.sessionId, deadlineValid := envelope.deadlineValid
    questionCurrent := envelope.questionCurrent, requestDocId := reply.requestDocId
    sourceDocId := reply.sourceDocId, requesterDid := reply.requesterDid, nodeDid := reply.nodeDid
    agentDid := reply.agentDid, sessionId := reply.sessionId, authenticated := reply.authenticated
    recipientAuthorized := reply.recipientAuthorized, interactive := reply.interactive }

private def claimOf (i : ClaimInput) : ClaimOutput :=
  let post := claimReply? (baselineItem i.status i.resolvedDocId)
    { docId := i.mailboxDocId, handling := i.handling, targetNodeDid := i.targetNodeDid
      agentDid := i.targetAgentDid, sessionId := i.boundSessionId
      deadlineValid := i.deadlineValid, questionCurrent := i.questionCurrent }
    { requestDocId := i.requestDocId, sourceDocId := i.sourceDocId
      requesterDid := i.requesterDid, nodeDid := i.nodeDid, agentDid := i.agentDid
      sessionId := i.sessionId, authenticated := i.authenticated
      recipientAuthorized := i.recipientAuthorized, interactive := i.interactive }
  { accepted := post.isSome
    postStatus := post.map Item.status
    postResolvedDocId := post.map Item.resolvedDocId }

private def claimInputs : List ClaimInput :=
  [Status.open, .acted, .dismissed, .expired].flatMap fun status =>
    ["", "request-doc", "other-request"].flatMap fun receipt =>
      variants.map fun (name, envelope, reply) =>
        claimInput (baselineItem status receipt) name envelope reply

example : claimInputs.any (fun i => i.variant == "expired-deadline" && i.status == .acted &&
    i.resolvedDocId == "request-doc" && (claimOf i).accepted) = true := by native_decide

@[conformance_family]
def claim : Family ClaimInput ClaimOutput where
  inputs := claimInputs
  model := claimOf

end Conformance.MailboxReplyContracts
