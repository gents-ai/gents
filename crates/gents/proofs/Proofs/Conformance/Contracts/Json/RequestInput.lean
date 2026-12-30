import Proofs.Conformance.Contracts.Json.Helpers
import Proofs.Conformance.ContractCases.RequestInput
import Proofs.Session.PromptAssembly.CapturedContext

namespace Conformance.Contracts
open Conformance.ContractCases
open Enrollment

private def capturedNativeBlockJson : CanonicalOutput.MessageBlock (List UInt8) → String
  | .text bytes =>
      "{\"type\":\"text\",\"text\":" ++ jsonString (String.fromUTF8! ⟨bytes.toArray⟩) ++ "}"
  | .media media =>
      let metadata := ((Lean.Json.parse (media.additionalParams.getD "{}")) >>= fun value =>
        value.getObjVal? "captured_context").toOption.getD Lean.Json.null
      let text := match media.data with
        | .string bytes => String.fromUTF8! ⟨bytes.toArray⟩
        | _ => panic! "captured context must reference native string bytes"
      "{\"type\":\"document\",\"data\":{\"type\":\"string\",\"value\":" ++ jsonString text ++
      "},\"media_type\":" ++ jsonString (media.mediaType.getD "") ++
      ",\"captured_context\":" ++ metadata.compress ++ "}"
  | _ => panic! "captured input must contain only prose and documents"

private def mediaBlockJson (mediaType source value : String) (name : Option String) : String :=
  let image := mediaType.startsWith "image/"
  let media := if image then mediaType.drop 6 else if mediaType == "application/pdf" then "pdf" else "txt"
  "{\"type\":" ++ jsonString (if image then "image" else "document") ++
    ",\"data\":{\"type\":" ++ jsonString source ++ ",\"value\":" ++ jsonString value ++
    "},\"media_type\":" ++ jsonString media ++
    (if image then ",\"detail\":" ++ jsonString attachmentImageDetail else "") ++
    (name.map fun name => ",\"gents_attachment\":" ++ jsonString name).getD "" ++ "}"

private def attachmentNativeJson (a : AttachmentReference) : String :=
  mediaBlockJson a.mediaType "url" a.url (some a.name)

private def attachmentProviderJson (a : RequestAttachment) : String :=
  if a.providerKind == "text" then
    "{\"type\":\"text\",\"prefix\":" ++ jsonString (attachmentTextHeader (jsonString a.name)) ++
      ",\"encoded_text\":" ++ jsonString a.data ++ "}"
  else mediaBlockJson a.mediaType "base64" a.data none

private def attachmentClaudeJson (a : RequestAttachment) : String :=
  match a.claudeBlock with
  | .text => attachmentProviderJson a
  | .base64 blockType mediaType data =>
      "{\"type\":" ++ jsonString blockType ++ ",\"source\":{\"type\":\"base64\",\"media_type\":" ++
        jsonString mediaType ++ ",\"data\":" ++ jsonString data ++ "}}"

private def capturedNativeMessageJson (c : RequestInputCase) : String :=
  let message := PromptAssembly.CapturedContext.authoredMessage c.authoredText c.input.capturedContext
  let blocks := if c.authoredText.isEmpty && !c.input.attachments.isEmpty && c.input.capturedContext.isEmpty then [] else message.blocks.map capturedNativeBlockJson
  "{\"role\":\"user\",\"content\":" ++ jsonArray (blocks ++ c.input.attachments.map attachmentNativeJson) ++ "}"

end Conformance.Contracts

namespace Conformance.RequestInputContracts

open Lean Conformance.ContractCases Conformance.Contracts Enrollment

structure TitleWire where
  text : String
  source : String
  deriving ToJson

structure PositionWire where
  slotRequestDocId : String
  replacesRequestDocId : String
  deriving ToJson

structure QueueWire where
  source : String
  policy : String
  key : Option String
  queuedAfterRequestId : Option String
  interruptedRequestId : Option String
  backgroundCompletionWakeVersion : Option Nat
  delivery : String
  position : Option PositionWire
  deriving ToJson

structure GoalWire where
  sequence : Int
  wrapup : Bool
  deriving ToJson

structure CapturedPositionWire where
  line : Nat
  character : Nat
  deriving ToJson

structure CapturedRangeWire where
  start : CapturedPositionWire
  «end» : CapturedPositionWire
  deriving ToJson

structure CapturedWire where
  kind : String
  source : String
  capturedAt : String
  uri : Option String
  terminalName : Option String
  workspaceUri : Option String
  version : Option Nat
  unsaved : Bool
  range : Option CapturedRangeWire
  content : String
  deriving ToJson

structure AssignmentWire where
  goalId : String
  rootRequestDocId : Option String
  deriving ToJson

structure AttachmentWire where
  name : String
  mediaType : String
  digest : String
  size : Nat
  deriving ToJson

structure QuestionResponseWire where
  optionIds : List String
  freeText : Option String
  skip : Bool
  deriving ToJson

structure QuestionReplyWire where
  sourceDocId : String
  questionHash : String
  answer : QuestionResponseWire
  deriving ToJson

structure InputWire where
  selectedSkillIds : List String
  cwd : Option String
  initialTitle : Option TitleWire
  queue : Option QueueWire
  goalContinuation : Option GoalWire
  capturedContext : List CapturedWire
  goalAssignment : Option AssignmentWire
  questionReply : Option QuestionReplyWire
  attachments : List AttachmentWire
  unrestrictedRun : Bool
  /-- The caller's turn budget, absent when the run inherits the agent's
  ceiling. Signing it keeps the narrowed budget out of reach after the caller
  signs the request. -/
  maxTurns : Option Nat
  /-- The caller's write-within limit, signed for the same reason. -/
  writeWithin : Option Nat
  withholdAsk : Bool
  /-- Whether the run ends with its answer, signed for the same reason. -/
  endsWithAnswer : Bool
  deriving ToJson

structure WorkspaceWire where
  workspaceId : Option String
  workspaceOwnerNodeDid : Option String
  workspaceAuthority : Option String
  workspaceSealHash : Option String
  deriving ToJson

def QueueWire.ofModel (queue : RequestQueue) : QueueWire :=
  { source := queue.source.toDefraDB, policy := queue.policy.toDefraDB, key := queue.key
    queuedAfterRequestId := queue.queuedAfterRequestId
    interruptedRequestId := queue.interruptedRequestId
    backgroundCompletionWakeVersion := queue.backgroundCompletionWakeVersion
    delivery := queue.delivery.toDefraDB
    position := queue.position.map fun p => ⟨p.slotRequestDocId, p.replacesRequestDocId⟩ }

def GoalWire.ofModel (goal : GoalContinuationInput) : GoalWire := ⟨goal.sequence, goal.wrapup⟩

def CapturedWire.ofModel (context : CapturedContext) : CapturedWire :=
  { kind := context.kind.toWireName, source := context.source.toWireName
    capturedAt := context.capturedAt, uri := context.uri, terminalName := context.terminalName
    workspaceUri := context.workspaceUri, version := context.version, unsaved := context.unsaved
    range := context.range.map fun r =>
      ⟨⟨r.start.line, r.start.character⟩, ⟨r.end.line, r.end.character⟩⟩
    content := context.content }

def InputWire.ofModel (input : RequestInput) : InputWire :=
  { selectedSkillIds := input.selectedSkillIds, cwd := input.cwd
    initialTitle := input.initialTitle.map fun t => ⟨t.text, t.source.toWireName⟩
    queue := input.queue.map QueueWire.ofModel
    goalContinuation := input.goalContinuation.map GoalWire.ofModel
    capturedContext := input.capturedContext.map CapturedWire.ofModel
    goalAssignment := input.goalAssignment.map fun r => ⟨r.goalId, r.rootRequestDocId⟩
    questionReply := input.questionReply.map fun r =>
      ⟨r.sourceDocId, r.questionHash, ⟨r.answer.optionIds, r.answer.freeText, r.answer.skip⟩⟩
    attachments := input.attachments.map fun a => ⟨a.name, a.mediaType, a.digest, a.size⟩
    unrestrictedRun := input.unrestrictedRun, maxTurns := input.maxTurns
    writeWithin := input.writeWithin, withholdAsk := input.withholdAsk
    endsWithAnswer := input.endsWithAnswer }

def WorkspaceWire.ofModel (workspace : RequestWorkspace) : WorkspaceWire :=
  ⟨workspace.workspaceId, workspace.ownerNodeDid,
    workspace.authority.map BindingAuthority.toDefraDB, workspace.sealHash⟩

/-- The physical document a runtime continuation, reissue or edit names as its
parent or source; the opening request's self reference resolves to it. -/
def parentDocId : String := "physical:parent"

def continuationQueue (c : RequestInputCase) : RequestQueue :=
  c.input.queue.getD { source := .backgroundCompletion, policy := .coalesce }

example : (requestInputCases.map (·.name)).Nodup := by native_decide

def caseNamed (name : String) : RequestInputCase :=
  (requestInputCases.find? (·.name == name)).getD { name, input := {}, contextSkillIds := [] }

private def parsed (text : String) : Json := (Json.parse text).toOption.getD Json.null

def nativeInput (c : RequestInputCase) : Json := parsed (capturedNativeMessageJson c)

def providerAccepted (c : RequestInputCase) : Bool :=
  attachmentsWellFormed c.input.attachments && c.input.capturedContext.all CapturedContext.wellFormed

/-- The cases whose files are at hand: only those can be restored for a provider
or stored in a session. -/
def restorableCases : List RequestInputCase :=
  requestInputCases.filter fun c => c.attachmentData.length == c.input.attachments.length

structure DerivationInput where
  name : String
  input : InputWire
  authoredText : String
  runtimeInputVersion : Option Nat
  runtimeGoalVersion : Option Nat
  continuationParentDocId : String
  continuationQueue : QueueWire
  continuationGoal : Option GoalWire
  reissuedSourceDocId : String
  editQueue : QueueWire
  editAuthoredInput : InputWire
  deriving ToJson

structure Derived where
  capturedInputCompatible : Bool
  goalAssignmentCompatible : Bool
  capturesWellFormed : Bool
  attachmentsWellFormed : Bool
  hasAuthoredInput : Bool
  nativeInput : Json
  agentNewLocalCwd : Option String
  agentNewRemoteCwd : Option String
  continuation : InputWire
  freshInput : InputWire
  reissuedInput : InputWire
  editedInput : InputWire
  editedFromEmpty : InputWire
  deriving ToJson

@[conformance_family]
def derivation : Family DerivationInput Derived where
  inputs := requestInputCases.map fun c =>
    { name := c.name, input := .ofModel c.input, authoredText := c.authoredText
      runtimeInputVersion := c.runtimeInputVersion, runtimeGoalVersion := c.runtimeGoalVersion
      continuationParentDocId := parentDocId, continuationQueue := .ofModel (continuationQueue c)
      continuationGoal := c.input.goalContinuation.map GoalWire.ofModel
      reissuedSourceDocId := parentDocId, editQueue := .ofModel (continuationQueue c)
      editAuthoredInput := .ofModel {} }
  model := fun i =>
    let c := caseNamed i.name
    let queue := continuationQueue c
    { capturedInputCompatible := capturedInputCompatible c.input c.runtimeInputVersion
      goalAssignmentCompatible := goalAssignmentCompatible c.input c.runtimeGoalVersion
      capturesWellFormed := c.input.capturedContext.all CapturedContext.wellFormed
      attachmentsWellFormed := attachmentsWellFormed c.input.attachments
      hasAuthoredInput := hasAuthoredInput c.input c.authoredText
      nativeInput := nativeInput c
      agentNewLocalCwd := agentNewCwd c.input true
      agentNewRemoteCwd := agentNewCwd c.input false
      continuation := .ofModel (continuationInput c.input queue c.input.goalContinuation parentDocId)
      freshInput := .ofModel (freshSessionInput c.input)
      reissuedInput := .ofModel (reissuedInput c.input parentDocId)
      editedInput := .ofModel (editedInput c.input {} parentDocId queue)
      editedFromEmpty := .ofModel (editedInput {} c.input parentDocId queue) }

structure SigningInput where
  name : String
  input : InputWire
  deriving ToJson

structure Signed where
  canonicalInputFields : List (List Nat)
  deriving ToJson

@[conformance_family]
def signedFields : Family SigningInput Signed where
  inputs := requestInputCases.map fun c => { name := c.name, input := .ofModel c.input }
  model := fun i =>
    { canonicalInputFields :=
        (requestInputFields (caseNamed i.name).input).map fun field => field.map (·.toNat) }

structure ProviderInput where
  name : String
  input : InputWire
  authoredText : String
  attachmentData : List String
  deriving ToJson

def RequestInputCase.providerInput (c : RequestInputCase) : ProviderInput :=
  { name := c.name, input := .ofModel c.input, authoredText := c.authoredText
    attachmentData := c.attachmentData }

structure ProviderParts where
  chatAttachmentsSupported : Bool
  providerParts : List String
  attachmentParts : Json
  claudeAttachmentParts : Json
  deriving ToJson

/-- The provider boundary receives the files with their bytes, which the caller
restores from `attachmentData`, and converts only inputs whose attachments and
captures are well formed; `providerRefusal` replays the rest. -/
@[conformance_family]
def provider : Family ProviderInput ProviderParts where
  inputs := (restorableCases.filter providerAccepted).map RequestInputCase.providerInput
  model := fun i =>
    let c := caseNamed i.name
    { chatAttachmentsSupported := c.files.all RequestAttachment.chatCompletionsSupported
      providerParts :=
        if c.authoredText.isEmpty && !c.input.attachments.isEmpty && c.input.capturedContext.isEmpty
        then [] else PromptAssembly.CapturedContext.providerParts c.authoredText c.input.capturedContext
      attachmentParts := parsed (jsonArray (c.files.map attachmentProviderJson))
      claudeAttachmentParts := parsed (jsonArray (c.files.map attachmentClaudeJson)) }

structure ProviderRefused where
  chatAttachmentsSupported : Bool
  providerAccepted : Bool
  deriving ToJson

@[conformance_family]
def providerRefusal : Family ProviderInput ProviderRefused where
  inputs := (restorableCases.filter (!providerAccepted ·)).map RequestInputCase.providerInput
  model := fun i =>
    let c := caseNamed i.name
    { chatAttachmentsSupported := c.files.all RequestAttachment.chatCompletionsSupported
      providerAccepted := providerAccepted c }

structure BindingInput where
  visible : Bool
  «matches» : Bool
  root : Bool
  agent : Bool
  deriving ToJson

@[conformance_family]
def goalClaimBinding : Family BindingInput Bool where
  inputs := ([false, true] : List Bool).flatMap fun visible =>
    ([false, true] : List Bool).flatMap fun goalMatches =>
    ([false, true] : List Bool).flatMap fun root =>
    ([false, true] : List Bool).map fun agent => ⟨visible, goalMatches, root, agent⟩
  model := fun i => clientGoalClaimBinding i.visible i.«matches» i.root i.agent

structure CandidateInput where
  name : String
  input : InputWire
  deriving ToJson

structure Candidates where
  clientClaimQueueCandidate : Bool
  agentMessageClaimQueueCandidate : Bool
  deriving ToJson

@[conformance_family]
def claimQueueCandidate : Family CandidateInput Candidates where
  inputs := requestInputCases.map fun c => { name := c.name, input := .ofModel c.input }
  model := fun i =>
    let c := caseNamed i.name
    { clientClaimQueueCandidate := clientClaimQueueCandidate c.input false
      agentMessageClaimQueueCandidate := clientClaimQueueCandidate c.input true }

example : ["client-goal-original-edge-preserved", "goal-source-needs-owned-admission",
    "client-unrelated-runtime-queue-denied", "client-local-agent-message-steering-candidate"].all
    (fun name => requestInputCases.any (·.name == name)) := by native_decide

structure WorkspaceInput where
  name : String
  workspace : WorkspaceWire
  workspaceSource : WorkspaceWire
  workspaceSourceAuthenticated : Bool
  deriving ToJson

structure WorkspaceAdmission where
  workspaceAccepted : Bool
  deriving ToJson

@[conformance_family]
def workspaceSource : Family WorkspaceInput WorkspaceAdmission where
  inputs := requestInputCases.map fun c =>
    { name := c.name, workspace := .ofModel c.workspace, workspaceSource := .ofModel c.workspaceSource
      workspaceSourceAuthenticated := c.workspaceSourceAuthenticated }
  model := fun i =>
    let c := caseNamed i.name
    { workspaceAccepted :=
        requestWorkspaceWithinSource c.workspace c.workspaceSource c.workspaceSourceAuthenticated }

example : requestInputCases.any (·.name == "workspace-foreign-owner-same-label-denied") := by
  native_decide

structure EditInput where
  name : String
  input : InputWire
  editQueue : QueueWire
  editAuthoredInput : InputWire
  deriving ToJson

structure EditDirectory where
  editDirectorySame : Bool
  editDirectoryChanged : Bool
  deriving ToJson

@[conformance_family]
def editDirectory : Family EditInput EditDirectory where
  inputs := requestInputCases.map fun c =>
    { name := c.name, input := .ofModel c.input, editQueue := .ofModel (continuationQueue c)
      editAuthoredInput := .ofModel {} }
  model := fun i =>
    let c := caseNamed i.name
    { editDirectorySame :=
        editDirectoryCompatible c.input (editedInput c.input {} parentDocId (continuationQueue c))
      editDirectoryChanged :=
        editDirectoryCompatible c.input { c.input with cwd := some "/gents-edit-different" } }

structure ReplacementInput where
  name : String
  input : InputWire
  reissuedSourceDocId : String
  deriving ToJson

/-- A pending-message replacement reissues its source without the title
intent; the queue owner supplies its queue, which the scenario checks against
the replaced slot. Signing refuses a replacement whose attachments are not
well formed, so none is built. -/
structure Replacement where
  replacementInput : Option InputWire
  deriving ToJson

@[conformance_family]
def replacement : Family ReplacementInput Replacement where
  inputs := requestInputCases.map fun c =>
    { name := c.name, input := .ofModel c.input, reissuedSourceDocId := parentDocId }
  model := fun i =>
    let c := caseNamed i.name
    { replacementInput := if attachmentsWellFormed c.input.attachments then
        some (.ofModel { reissuedInput c.input parentDocId with initialTitle := none, queue := none })
      else none }

/-- The served admission fixture signs a fresh local-self request in a session
whose Agent selects a context without skills or a directory policy, and then
tampers with the first stored capture; only captured inputs without a
directory can be built there. -/
def admittedCaptureCases : List RequestInputCase :=
  requestInputCases.filter fun c => !c.input.capturedContext.isEmpty && c.input.cwd.isNone

structure AdmissionInput where
  name : String
  input : InputWire
  attachmentData : List String
  deriving ToJson

structure Admission where
  accepted : Bool
  deriving ToJson

@[conformance_family]
def admittedCapture : Family AdmissionInput Admission where
  inputs := admittedCaptureCases.map fun c =>
    { name := c.name, input := .ofModel c.input, attachmentData := c.attachmentData }
  model := fun i => { accepted := (caseNamed i.name).accepted }

/-- Publication stores the native authored message of each input the provider
boundary accepts and that carries captures or attachments; plain text has no
sealed document to reconstruct. -/
def publishedCaptureCases : List RequestInputCase :=
  restorableCases.filter fun c =>
    (!c.input.capturedContext.isEmpty || !c.input.attachments.isEmpty) && providerAccepted c

structure Publication where
  nativeInput : Json
  deriving ToJson

@[conformance_family]
def publishedCapture : Family ProviderInput Publication where
  inputs := publishedCaptureCases.map RequestInputCase.providerInput
  model := fun i => { nativeInput := nativeInput (caseNamed i.name) }

structure BytesInput where
  name : String
  bytes : List Nat
  deriving ToJson

private def bytesOf (text : String) : List Nat := text.toList.map Char.toNat

/-- Each signature, a truncated or foreign one, and a name that lies about its bytes. -/
def attachmentBytesCases : List BytesInput :=
  [ ⟨"clipboard", [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13]⟩
  , ⟨"photo.png", [0xFF, 0xD8, 0xFF, 0xE0, 0, 16]⟩
  , ⟨"old.gif", bytesOf "GIF87a" ++ [1, 0]⟩
  , ⟨"new.gif", bytesOf "GIF89a" ++ [1, 0]⟩
  , ⟨"shot.webp", bytesOf "RIFF" ++ [36, 0, 0, 0] ++ bytesOf "WEBPVP8 "⟩
  , ⟨"paper.pdf", bytesOf "%PDF-1.7\n"⟩
  , ⟨"wsl.png", bytesOf "BM" ++ [54, 0, 0, 0]⟩
  , ⟨"short.png", [0x89, 0x50, 0x4E, 0x47]⟩
  , ⟨"short.jpg", [0xFF, 0xD8]⟩
  , ⟨"sound.webp", bytesOf "RIFF" ++ [36, 0, 0, 0] ++ bytesOf "WAVEfmt "⟩
  , ⟨"notes.txt", bytesOf "hello"⟩
  , ⟨"empty.png", []⟩ ]

/-- The media type an attachment frozen from the bytes carries; `none` is refused. -/
@[conformance_family]
def attachmentMediaType : Family BytesInput (Option String) where
  inputs := attachmentBytesCases
  model := fun i => sniffedMediaType (i.bytes.map Nat.toUInt8)

example : requestInputCases.any (·.input.cwd.isSome) ∧
    requestInputCases.any (·.name == "captured-selection") := by native_decide

end Conformance.RequestInputContracts
