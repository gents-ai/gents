import Proofs.Shared.Decimal
import Proofs.Session.AgentSession
import Proofs.Session.SessionQueue.State
import Proofs.P2P.Enrollment.State
import Proofs.Session.Enrollment.CapturedContext
import Proofs.Session.Workspace.Types

namespace Enrollment

structure QueuePosition where
  slotRequestDocId : String
  replacesRequestDocId : String
  deriving DecidableEq, Repr

structure RequestQueue where
  source : SessionQueue.QueueSource
  policy : SessionQueue.QueuePolicy
  key : Option String := none
  queuedAfterRequestId : Option String := none
  interruptedRequestId : Option String := none
  backgroundCompletionWakeVersion : Option Nat := none
  delivery : SessionQueue.QueueDelivery := .queue
  position : Option QueuePosition := none
  deriving DecidableEq, Repr

structure GoalContinuationInput where
  sequence : Int
  wrapup : Bool
  deriving DecidableEq, Repr

/-- The opening request uses `none` for its own physical document identity.
Descendants replace that sentinel with the authenticated parent's physical ID.
The reference attributes work; existing admission and ACP retain authority. -/
structure GoalAssignmentInput where
  goalId : String
  rootRequestDocId : Option String := none
  deriving DecidableEq, Repr

/-- A file with its bytes in base64, as a person attaches it and as a provider
receives it; never a path to reopen. Base64 validity and media decoding are
wire-codec obligations. -/
structure RequestAttachment where
  name : String
  mediaType : String
  data : String
  deriving DecidableEq, Repr

/-- OpenAI's chat transport requires explicit image detail even when automatic
resolution is desired. -/
def attachmentImageDetail : String := "auto"

/-- The chat-completions adapter cannot transport PDFs as documents. Reject
them rather than allowing its generic document conversion to emit base64 prose. -/
def RequestAttachment.chatCompletionsSupported (a : RequestAttachment) : Bool :=
  a.mediaType != "application/pdf"

/-- UTF-8 text attachments decode at the provider boundary; binary attachments
retain their native media kind. Base64 decoding remains a wire-codec obligation. -/
def RequestAttachment.providerKind (a : RequestAttachment) : String :=
  if a.mediaType == "text/plain" then "text"
  else if a.mediaType.startsWith "image/" then "image" else "document"

inductive ClaudeAttachmentBlock where
  | text
  | base64 (blockType mediaType data : String)
  deriving DecidableEq, Repr

/-- Claude's Messages API reads every accepted image format as an `image` block
and PDFs as a `document` block, so no attachment is dropped or refused there,
unlike `chatCompletionsSupported`. The base64 source keeps the attachment's media
type and bytes; Claude takes no image detail. Text attachments are provider text. -/
def RequestAttachment.claudeBlock (a : RequestAttachment) : ClaudeAttachmentBlock :=
  if a.providerKind == "text" then .text else .base64 a.providerKind a.mediaType a.data

theorem claude_block_keeps_binary_bytes (a : RequestAttachment) (h : a.providerKind ≠ "text") :
    a.claudeBlock = .base64 a.providerKind a.mediaType a.data := by
  simp [RequestAttachment.claudeBlock, h]

/-- The quoted name is supplied by the JSON string codec so filenames cannot
introduce new header lines. Keep attached file text distinct from authored prose. -/
def attachmentTextHeader (quotedName : String) : String :=
  "Attached file " ++ quotedName ++ ":\n\n"

/-- What a signed request, a stored message and the record of a model call hold
of a file. The session stores the bytes once, under the digest
(`AttachmentStaging.decide`), and they are read back before a provider's wire
format is built. `digest` is the BLAKE3 hash of the raw bytes in 64 lowercase
hexadecimal digits and `size` is their count.

External premise: BLAKE3 has no collisions, so signing a digest signs the bytes
and equal digests name equal bytes. -/
structure AttachmentReference where
  name : String
  mediaType : String
  digest : String
  size : Nat
  deriving DecidableEq, Repr

/-- The reference a file is signed and stored under. The codec supplies the
digest and the count of the decoded bytes. -/
def RequestAttachment.freeze (a : RequestAttachment) (digest : String) (size : Nat) :
    AttachmentReference :=
  ⟨a.name, a.mediaType, digest, size⟩

/-- The file a reference names, with the bytes the session stores for it. -/
def AttachmentReference.open (r : AttachmentReference) (data : String) : RequestAttachment :=
  ⟨r.name, r.mediaType, data⟩

theorem frozen_file_opens_unchanged (a : RequestAttachment) (digest : String) (size : Nat) :
    (a.freeze digest size).open a.data = a := rfl

/-- The length of `size` bytes in canonical base64. -/
def encodedLength (size : Nat) : Nat := 4 * ((size + 2) / 3)

/-- The limits of one file. They bound the encoded length, the one a provider
receives, whether or not the bytes are at hand. -/
def fileWellFormed (name mediaType : String) (encoded : Nat) : Bool :=
  !name.trim.isEmpty && name.utf8ByteSize <= 1024 &&
    ["image/png", "image/jpeg", "image/gif", "image/webp", "application/pdf", "text/plain"].contains mediaType &&
    encoded != 0 && encoded <= 5592408

def RequestAttachment.wellFormed (a : RequestAttachment) : Bool :=
  fileWellFormed a.name a.mediaType a.data.utf8ByteSize

def digestWellFormed (digest : String) : Bool :=
  digest.length == 64 &&
    digest.data.all fun c => ('0' ≤ c && c ≤ '9') || ('a' ≤ c && c ≤ 'f')

def AttachmentReference.wellFormed (r : AttachmentReference) : Bool :=
  fileWellFormed r.name r.mediaType (encodedLength r.size) && digestWellFormed r.digest

/-- Naming a file neither admits nor refuses it: the reference meets the limits
exactly when the file does. `canonical` and `hash` are the codec's facts. -/
theorem frozen_wellFormed_iff (a : RequestAttachment) (digest : String) (size : Nat)
    (canonical : a.data.utf8ByteSize = encodedLength size)
    (hash : digestWellFormed digest = true) :
    (a.freeze digest size).wellFormed = true ↔ a.wellFormed = true := by
  simp [AttachmentReference.wellFormed, RequestAttachment.wellFormed,
    RequestAttachment.freeze, canonical, hash]

def attachmentScheme : String := "gents-attachment:"

/-- How a message names a file: the source of its media block is this URL. The
size in it lets a reader count the file without reading it. -/
def AttachmentReference.url (r : AttachmentReference) : String :=
  attachmentScheme ++ r.digest ++ ":" ++ toString r.size

/-- The digest a URL of `AttachmentReference.url` names. -/
def referencedDigest (url : String) : Option String :=
  if attachmentScheme.data.isPrefixOf url.data then
    some ⟨(url.data.drop attachmentScheme.length).takeWhile (· != ':')⟩
  else none

theorem reference_url_names_its_digest (r : AttachmentReference) (h : r.wellFormed = true) :
    referencedDigest r.url = some r.digest := by
  have colon : ':' ∉ r.digest.data := by
    intro member
    simp only [AttachmentReference.wellFormed, digestWellFormed, Bool.and_eq_true,
      List.all_eq_true] at h
    exact absurd (h.2.2 ':' member) (by decide)
  have split : r.url.data =
      attachmentScheme.data ++ (r.digest.data ++ ':' :: (toString r.size).data) := by
    simp [AttachmentReference.url, String.data_append]
  have chosen : (r.url.data.drop attachmentScheme.length).takeWhile (· != ':') =
      r.digest.data := by
    rw [split, show attachmentScheme.length = attachmentScheme.data.length from rfl,
      List.drop_left]
    exact Decimal.before_colon _ _ colon
  have scheme : attachmentScheme.data.isPrefixOf r.url.data = true := by
    rw [split]
    simp [List.isPrefixOf_iff_prefix]
  simp [referencedDigest, scheme, chosen]

private def ascii (text : String) : List UInt8 := text.toList.map (·.toNat.toUInt8)

/-- External premise: a clipboard can answer another format than the one asked
for (WSLg gives BMP for PNG) and a file name can lie, so an attachment frozen
from bytes takes its media type from their signature alone. Text has no
signature and is never sniffed. -/
def sniffedMediaType (bytes : List UInt8) : Option String :=
  if bytes.take 8 == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] then some "image/png"
  else if bytes.take 3 == [0xFF, 0xD8, 0xFF] then some "image/jpeg"
  else if bytes.take 6 == ascii "GIF87a" || bytes.take 6 == ascii "GIF89a" then some "image/gif"
  else if bytes.take 4 == ascii "RIFF" && (bytes.drop 8).take 4 == ascii "WEBP" then some "image/webp"
  else if bytes.take 5 == ascii "%PDF-" then some "application/pdf"
  else none

theorem sniffed_media_type_is_accepted (bytes : List UInt8) (mediaType : String)
    (h : sniffedMediaType bytes = some mediaType) :
    mediaType ∈ ["image/png", "image/jpeg", "image/gif", "image/webp", "application/pdf"] := by
  unfold sniffedMediaType at h
  repeat' split at h
  all_goals simp_all

theorem no_bytes_have_no_media_type : sniffedMediaType [] = none := by decide

def attachmentsWellFormed (attachments : List AttachmentReference) : Bool :=
  attachments.length <= 4 && attachments.all AttachmentReference.wellFormed &&
    (attachments.map (fun a => encodedLength a.size)).sum <= 11184816

def attachmentFields (attachments : List AttachmentReference) : List String :=
  if attachments.isEmpty then [] else
    ["attachments", toString attachments.length] ++
      attachments.flatMap (fun a => [a.name, a.mediaType, a.digest, toString a.size])

theorem attachment_singleton_binds_content (a b : AttachmentReference)
    (h : attachmentFields [a] = attachmentFields [b]) : a = b := by
  have fields (file : AttachmentReference) : attachmentFields [file] =
      ["attachments", toString 1, file.name, file.mediaType, file.digest, toString file.size] := rfl
  rw [fields, fields] at h
  cases a
  cases b
  simp only [List.cons.injEq, true_and, and_true] at h
  simp only [AttachmentReference.mk.injEq]
  exact ⟨h.1, h.2.1, h.2.2.1, Decimal.toString_nat_injective _ _ h.2.2.2⟩

theorem empty_attachments_keep_existing_framing : attachmentFields [] = [] := rfl

structure QuestionResponseInput where
  optionIds : List String := []
  freeText : Option String := none
  skip : Bool := false
  deriving DecidableEq, Repr

structure QuestionReplyInput where
  sourceDocId : String
  questionHash : String
  answer : QuestionResponseInput
  deriving DecidableEq, Repr

structure RequestInput where
  selectedSkillIds : List String := []
  cwd : Option String := none
  initialTitle : Option AgentSession.Title := none
  queue : Option RequestQueue := none
  goalContinuation : Option GoalContinuationInput := none
  capturedContext : List CapturedContext := []
  attachments : List AttachmentReference := []
  goalAssignment : Option GoalAssignmentInput := none
  questionReply : Option QuestionReplyInput := none
  unrestrictedRun : Bool := false
  /-- The caller's turn budget. Absence inherits the agent's ceiling, so this is
  a narrowing hint the executing runtime clamps rather than a grant. -/
  maxTurns : Option Nat := none
  /-- The caller's write-within limit: calls without a write before the request
  is reminded, and twice that before it ends. Absence keeps the nudge interval
  and never ends the request. -/
  writeWithin : Option Nat := none
  /-- Withhold the built-in `ask` tool from this request's turn so an automated
  caller never stalls waiting on a person. Narrows only; never widens configured
  capabilities. -/
  withholdAsk : Bool := false
  /-- Once this request completes, its background results wait for the next turn
  instead of starting one: nobody reads on after `gents -p` has printed. -/
  endsWithAnswer : Bool := false
  deriving DecidableEq, Repr

/-- User submission and queue replacement may contain only selected skills or typed captures.
This is content presence, not admission authority or a requirement on internal
runtime requests. -/
def hasAuthoredInput (input : RequestInput) (prose : String) : Bool :=
  !prose.trim.isEmpty || !input.selectedSkillIds.isEmpty || !input.capturedContext.isEmpty || !input.attachments.isEmpty

/-- This observation prevents sending typed captures to a process that cannot
decode them. It grants no authority; the selected runtime's identity, readiness
and request admission retain their existing owners. Plain input does not need
this new contract advertisement. Files need version 4, the one that signs a file
by reference. -/
def capturedInputCompatible (input : RequestInput) (runtimeVersion : Option Nat) : Bool :=
  (input.attachments.isEmpty || runtimeVersion == some 4) &&
    (input.capturedContext.isEmpty || runtimeVersion == some 1 || runtimeVersion == some 2 ||
      runtimeVersion == some 3 || runtimeVersion == some 4) &&
    (input.capturedContext.all (fun context => context.source != .composer) ||
      runtimeVersion == some 3 || runtimeVersion == some 4)

def goalAssignmentCompatible (input : RequestInput) (runtimeVersion : Option Nat) : Bool :=
  input.goalAssignment.isNone || runtimeVersion == some 3

/-- Retry and queue replacement publish a fresh physical request in the same
session. The opening request's self sentinel must still name its original
physical document; per-run unrestricted execution is cleared so retrying or
editing a queued request from a normal session never silently re-runs
unrestricted; all other captured invocation facts retain their owner. -/
def reissuedInput (source : RequestInput) (sourceDocId : String) : RequestInput :=
  { source with
    goalAssignment := source.goalAssignment.map fun reference =>
      { reference with rootRequestDocId := some (reference.rootRequestDocId.getD sourceDocId) }
    questionReply := none
    unrestrictedRun := false }

theorem reissued_input_preserves_attachments (source : RequestInput) (sourceDocId : String) :
    (reissuedInput source sourceDocId).attachments = source.attachments := rfl

theorem reissued_input_preserves_captures (source : RequestInput) (sourceDocId : String) :
    (reissuedInput source sourceDocId).capturedContext = source.capturedContext := rfl

theorem reissued_input_clears_unrestricted_run (source : RequestInput) (sourceDocId : String) :
    (reissuedInput source sourceDocId).unrestrictedRun = false := rfl

theorem reissued_input_clears_question_reply (source : RequestInput) (sourceDocId : String) :
    (reissuedInput source sourceDocId).questionReply = none := rfl

/-- An edit replaces authored input. The queue owner supplies the replacement
position and delivery, and the original request retains its execution directory
and goal lineage. A replacement does not repeat the original title intent or
per-run unrestricted flag. -/
def editedInput (source authored : RequestInput) (sourceDocId : String)
    (queue : RequestQueue) : RequestInput :=
  { reissuedInput source sourceDocId with
    selectedSkillIds := authored.selectedSkillIds
    capturedContext := authored.capturedContext
    attachments := authored.attachments
    initialTitle := none
    queue := some queue }

theorem edited_input_clears_unrestricted_run (source authored : RequestInput) (sourceDocId : String)
    (queue : RequestQueue) :
    (editedInput source authored sourceDocId queue).unrestrictedRun = false := rfl

def editDirectoryCompatible (source replacement : RequestInput) : Bool :=
  source.cwd == replacement.cwd

theorem edited_input_uses_authored_fields (source authored : RequestInput) (sourceDocId : String)
    (queue : RequestQueue) :
    (editedInput source authored sourceDocId queue).selectedSkillIds = authored.selectedSkillIds ∧
    (editedInput source authored sourceDocId queue).capturedContext = authored.capturedContext ∧
    (editedInput source authored sourceDocId queue).attachments = authored.attachments := ⟨rfl, rfl, rfl⟩

theorem edited_input_preserves_execution_and_lineage (source authored : RequestInput)
    (sourceDocId : String) (queue : RequestQueue) :
    (editedInput source authored sourceDocId queue).cwd = source.cwd ∧
    (editedInput source authored sourceDocId queue).initialTitle = none ∧
    (editedInput source authored sourceDocId queue).queue = some queue ∧
    (editedInput source authored sourceDocId queue).goalContinuation = source.goalContinuation ∧
    (editedInput source authored sourceDocId queue).goalAssignment =
      (reissuedInput source sourceDocId).goalAssignment := ⟨rfl, rfl, rfl, rfl, rfl⟩

theorem reissued_input_preserves_known_root (source : RequestInput) (sourceDocId root : String)
    (reference : GoalAssignmentInput) (hasReference : source.goalAssignment = some reference)
    (hasRoot : reference.rootRequestDocId = some root) :
    (reissuedInput source sourceDocId).goalAssignment = some reference := by
  simp [reissuedInput, hasReference, hasRoot]
  cases reference
  simp_all

theorem reissued_input_preserves_opening_request (source : RequestInput) (sourceDocId : String)
    (reference : GoalAssignmentInput) (hasReference : source.goalAssignment = some reference)
    (selfRoot : reference.rootRequestDocId = none) :
    (reissuedInput source sourceDocId).goalAssignment =
      some { reference with rootRequestDocId := some sourceDocId } := by
  simp [reissuedInput, hasReference, selfRoot]

theorem reissued_input_does_not_join_an_assignment (source : RequestInput) (sourceDocId : String)
    (unassigned : source.goalAssignment = none) :
    (reissuedInput source sourceDocId).goalAssignment = none := by
  simp [reissuedInput, unassigned]

def freshSessionInput (source : RequestInput) : RequestInput :=
  { source with
    queue := none
    goalContinuation := none
    goalAssignment := none
    questionReply := none
    unrestrictedRun := false }

theorem fresh_session_preserves_attachments (source : RequestInput) :
    (freshSessionInput source).attachments = source.attachments := rfl

theorem fresh_session_clears_unrestricted_run (source : RequestInput) :
    (freshSessionInput source).unrestrictedRun = false := rfl

theorem fresh_session_clears_question_reply (source : RequestInput) :
    (freshSessionInput source).questionReply = none := rfl

/-- Runtime continuations remain in their parent's invocation directory. They
do not replay the parent's title intent, queue position, captured context,
goal issuance facts, or per-run unrestricted flag. The executing host still
validates the inherited directory against its policy. -/
def continuationInput (parent : RequestInput) (queue : RequestQueue)
    (goal : Option GoalContinuationInput) (parentDocId : String) : RequestInput :=
  { cwd := parent.cwd, queue := some queue, goalContinuation := goal
    goalAssignment := parent.goalAssignment.map fun reference =>
      { reference with rootRequestDocId := some (reference.rootRequestDocId.getD parentDocId) }
    withholdAsk := parent.withholdAsk }

theorem continuation_preserves_withhold_ask (parent : RequestInput)
    (queue : RequestQueue) (goal : Option GoalContinuationInput) (parentDocId : String) :
    (continuationInput parent queue goal parentDocId).withholdAsk = parent.withholdAsk := rfl

theorem continuation_does_not_inherit_unrestricted_run (parent : RequestInput)
    (queue : RequestQueue) (goal : Option GoalContinuationInput) (parentDocId : String) :
    (continuationInput parent queue goal parentDocId).unrestrictedRun = false := rfl

theorem continuation_preserves_directory (parent : RequestInput) (queue : RequestQueue)
    (goal : Option GoalContinuationInput) (parentDocId : String) :
    (continuationInput parent queue goal parentDocId).cwd = parent.cwd := rfl

/-- A directory is a host-local observation. The destination still validates
an inherited same-node directory through its existing admission policy. -/
def agentNewCwd (parent : RequestInput) (sameNode : Bool) : Option String :=
  if sameNode then parent.cwd else none

theorem agent_new_local_inherits_cwd (parent : RequestInput) :
    agentNewCwd parent true = parent.cwd := rfl

theorem agent_new_remote_does_not_carry_cwd (parent : RequestInput) :
    agentNewCwd parent false = none := rfl

theorem continuation_does_not_replay_creation (parent : RequestInput) (queue : RequestQueue)
    (goal : Option GoalContinuationInput) (parentDocId : String) :
    (continuationInput parent queue goal parentDocId).initialTitle = none := rfl

theorem continuation_does_not_replay_captured_context (parent : RequestInput)
    (queue : RequestQueue) (goal : Option GoalContinuationInput) (parentDocId : String) :
    (continuationInput parent queue goal parentDocId).capturedContext = [] := rfl

theorem continuation_does_not_replay_attachments (parent : RequestInput)
    (queue : RequestQueue) (goal : Option GoalContinuationInput) (parentDocId : String) :
    (continuationInput parent queue goal parentDocId).attachments = [] := rfl

theorem continuation_uses_current_control (parent : RequestInput) (queue : RequestQueue)
    (goal : Option GoalContinuationInput) (parentDocId : String) :
    (continuationInput parent queue goal parentDocId).queue = some queue ∧
    (continuationInput parent queue goal parentDocId).goalContinuation = goal := ⟨rfl, rfl⟩

theorem continuation_keeps_assignment (parent : RequestInput) (queue : RequestQueue)
    (goal : Option GoalContinuationInput) (parentDocId : String) (reference : GoalAssignmentInput)
    (h : parent.goalAssignment = some reference) :
    (continuationInput parent queue goal parentDocId).goalAssignment =
      some { reference with rootRequestDocId := some (reference.rootRequestDocId.getD parentDocId) } := by
  simp [continuationInput, h]

/-- The implementation must use its one canonical input encoder for signing and
verification, rather than concatenating unescaped JSON or arbitrary metadata. -/
private def optionFields {α : Type} (encode : α → List String) : Option α → List String
  | none => ["none"]
  | some value => "some" :: encode value

private def titleFields (title : AgentSession.Title) : List String :=
  [title.text, title.source.toWireName]

/-- Default queue input retains its existing signed bytes. -/
def queueExtensionFields (queue : RequestQueue) : List String :=
  if queue.delivery == .queue && queue.position.isNone then []
  else ["queue-v2", queue.delivery.toDefraDB] ++
    optionFields (fun p => [p.slotRequestDocId, p.replacesRequestDocId]) queue.position

private def queueFields (queue : RequestQueue) : List String :=
  [queue.source.toDefraDB, queue.policy.toDefraDB] ++
  optionFields (fun s => [s]) queue.key ++
  optionFields (fun s => [s]) queue.queuedAfterRequestId ++
  optionFields (fun s => [s]) queue.interruptedRequestId ++
  optionFields (fun n => [toString n]) queue.backgroundCompletionWakeVersion ++
  queueExtensionFields queue

/-- Absent references retain the existing signed request bytes. A present
reference signs both the Goal and opening request; the self sentinel is explicit. -/
def goalAssignmentFields : Option GoalAssignmentInput → List String
  | none => []
  | some reference => ["goal-assignment", reference.goalId] ++
      optionFields (fun s => [s]) reference.rootRequestDocId

/-- Absent (`false`) retains the existing signed request bytes. -/
def unrestrictedRunFields (unrestrictedRun : Bool) : List String :=
  if unrestrictedRun then ["unrestricted-run-v1"] else []

/-- Absent retains the existing signed request bytes. A present request signs
its budget, so the turns a run is enforced under cannot be edited after the
caller signed the request; the applied value still clamps against the agent's
ceiling. -/
def maxTurnsFields : Option Nat → List String
  | none => []
  | some turns => ["max-turns-v1", toString turns]

def writeWithinFields : Option Nat → List String
  | none => []
  | some calls => ["write-within-v1", toString calls]

/-- Absent retains the existing signed request bytes. A present reply signs
 the target question, its filed hash, and the exact structured response. -/
def questionReplyFields : Option QuestionReplyInput → List String
  | none => []
  | some reply =>
      ["question-reply-v1", reply.sourceDocId, reply.questionHash,
        toString reply.answer.optionIds.length] ++
      reply.answer.optionIds ++
      optionFields (fun s => [s]) reply.answer.freeText ++
      [if reply.answer.skip then "true" else "false"]

/-- Absent (`false`) retains the existing signed request bytes. -/
def withholdAskFields (withholdAsk : Bool) : List String :=
  if withholdAsk then ["withhold-ask-v1"] else []

/-- Absent (`false`) retains the existing signed request bytes. -/
def endsWithAnswerFields (endsWithAnswer : Bool) : List String :=
  if endsWithAnswer then ["ends-with-answer-v1"] else []

def requestInputFields (input : RequestInput) : CanonicalFields :=
  textFieldsToBytes <|
    [toString input.selectedSkillIds.length] ++ input.selectedSkillIds ++
    optionFields (fun s => [s]) input.cwd ++
    optionFields titleFields input.initialTitle ++ optionFields queueFields input.queue ++
    optionFields (fun goal => [toString goal.sequence, toString goal.wrapup]) input.goalContinuation ++
    capturedContextExtensionFields input.capturedContext ++ goalAssignmentFields input.goalAssignment ++
    attachmentFields input.attachments ++ unrestrictedRunFields input.unrestrictedRun ++
    maxTurnsFields input.maxTurns ++ writeWithinFields input.writeWithin ++
    questionReplyFields input.questionReply ++ withholdAskFields input.withholdAsk ++
    endsWithAnswerFields input.endsWithAnswer

theorem default_unrestricted_run_has_no_encoding_extension :
    unrestrictedRunFields false = [] := rfl

theorem unrestricted_run_changes_signed_encoding :
    requestInputFields {} ≠ requestInputFields { unrestrictedRun := true } := by decide

theorem absent_max_turns_keeps_existing_framing : maxTurnsFields none = [] := rfl

theorem max_turns_changes_signed_encoding :
    requestInputFields {} ≠ requestInputFields { maxTurns := some 5 } := by decide

theorem absent_write_within_keeps_existing_framing : writeWithinFields none = [] := rfl

theorem write_within_changes_signed_encoding :
    requestInputFields {} ≠ requestInputFields { writeWithin := some 5 } := by decide

theorem absent_question_reply_keeps_existing_framing : questionReplyFields none = [] := rfl

theorem question_reply_changes_signed_encoding :
    requestInputFields {} ≠
      requestInputFields { questionReply := some ⟨"question-1", "hash-1", ⟨["small"], none, false⟩⟩ } ∧
    requestInputFields { questionReply := some ⟨"question-1", "hash-1", ⟨[], some "note", false⟩⟩ } ≠
      requestInputFields { questionReply := some ⟨"question-1", "hash-1", ⟨[], some " note ", false⟩⟩ } := by
  decide

theorem default_withhold_ask_has_no_encoding_extension :
    withholdAskFields false = [] := rfl

theorem withhold_ask_changes_signed_encoding :
    requestInputFields {} ≠ requestInputFields { withholdAsk := true } := by decide

theorem absent_ends_with_answer_keeps_existing_framing :
    endsWithAnswerFields false = [] := rfl

theorem ends_with_answer_changes_signed_encoding :
    requestInputFields {} ≠ requestInputFields { endsWithAnswer := true } := by decide

/-- Whether a request carrying `unrestrictedRun` (run-level approval and
command-sandbox bypass, `gents --yolo`) is admitted.

Decision (gents#3629): `--yolo` reuses the node's default Agent (the Engineer)
itself and changes only the approval and sandbox policy for that run. Only a
direct User-signed `Client` request — never an agent-to-agent message, trigger,
enrollment/peer request, local-self request, or runtime-internal continuation —
targeting the node's default Agent by an actor holding administrative ACP
standing (`session_admin` on the Agent: Node owner/admin or Agent admin, never
mere `session_writer` / `invoke`, `executor`, or `config_writer`) may set
`unrestrictedRun`. Ordinary requests (`requested = false`) are never refused
by this check. -/
def unrestrictedRunAdmitted
    (requested : Bool)
    (isDirectClient : Bool)
    (targetsDefaultAgent : Bool)
    (hasAdminStanding : Bool) : Bool :=
  !requested || (isDirectClient && targetsDefaultAgent && hasAdminStanding)

theorem ordinary_request_never_refused_by_unrestricted_run_gate
    (isDirectClient targetsDefaultAgent hasAdminStanding : Bool) :
    unrestrictedRunAdmitted false isDirectClient targetsDefaultAgent hasAdminStanding = true := rfl

theorem unrestricted_run_requires_direct_client (targetsDefaultAgent hasAdminStanding : Bool) :
    unrestrictedRunAdmitted true false targetsDefaultAgent hasAdminStanding = false := rfl

theorem unrestricted_run_requires_default_agent (isDirectClient hasAdminStanding : Bool) :
    unrestrictedRunAdmitted true isDirectClient false hasAdminStanding = false := by
  cases isDirectClient <;> rfl

theorem unrestricted_run_requires_admin_standing (isDirectClient targetsDefaultAgent : Bool) :
    unrestrictedRunAdmitted true isDirectClient targetsDefaultAgent false = false := by
  cases isDirectClient <;> cases targetsDefaultAgent <;> rfl

theorem default_queue_has_no_encoding_extension (queue : RequestQueue) :
    queueExtensionFields {queue with delivery := .queue, position := none} = [] := by
  simp [queueExtensionFields]

theorem queue_extension_encoding_is_injective (left right : RequestQueue)
    (h : queueExtensionFields left = queueExtensionFields right) :
    left.delivery = right.delivery ∧ left.position = right.position := by
  rcases left with ⟨_, _, _, _, _, _, ld, lp⟩
  rcases right with ⟨_, _, _, _, _, _, rd, rp⟩
  cases ld <;> cases rd <;> rcases lp with _ | ⟨ls, lr⟩ <;> rcases rp with _ | ⟨rs, rr⟩ <;>
    simp_all [queueExtensionFields, optionFields, SessionQueue.QueueDelivery.toDefraDB]

/-- Existing context allowlist is the sole skill grant. Invalid activation is
rejected rather than silently authorizing an extra node-wide skill. -/
def inputWithinContext (input : RequestInput) (skillIds : List String)
    (cwdAllowed : String → Bool) (queueSourceAllowed : SessionQueue.QueueSource → Bool) : Bool :=
  input.selectedSkillIds.all skillIds.contains &&
    (input.cwd.map cwdAllowed).getD true &&
    (input.queue.map (fun q => queueSourceAllowed q.source)).getD true &&
    input.capturedContext.all CapturedContext.wellFormed && attachmentsWellFormed input.attachments

theorem continuation_retains_host_policy_checks (parent : RequestInput)
    (queue : RequestQueue) (goal : Option GoalContinuationInput) (parentDocId : String) (skills : List String)
    (cwdAllowed : String → Bool) (queueAllowed : SessionQueue.QueueSource → Bool) :
    inputWithinContext (continuationInput parent queue goal parentDocId) skills cwdAllowed queueAllowed =
      ((parent.cwd.map cwdAllowed).getD true && queueAllowed queue.source) := by
  simp [continuationInput, inputWithinContext, attachmentsWellFormed]

/-- Signed source observations do not widen the existing skill, directory or
queue-source grants. Structural acceptance of a capture is not authorization. -/
theorem captures_do_not_widen_context (input : RequestInput) (skills : List String)
    (cwdAllowed : String → Bool) (queueAllowed : SessionQueue.QueueSource → Bool)
    (h : inputWithinContext input skills cwdAllowed queueAllowed = true) :
    inputWithinContext {input with capturedContext := []} skills cwdAllowed queueAllowed = true := by
  simp only [inputWithinContext, Bool.and_eq_true] at h ⊢
  exact ⟨⟨h.1.1, by simp⟩, h.2⟩

def agentMatchesSession (selected observed : String) : Bool :=
  !selected.trim.isEmpty && selected == observed

def materializedTitle (sessionExists : Bool) (current : Option AgentSession.Title)
    (input : RequestInput) : Option AgentSession.Title :=
  if sessionExists then current else input.initialTitle

theorem existing_title_owner_preserved (current : Option AgentSession.Title)
    (input : RequestInput) : materializedTitle true current input = current := by rfl

theorem activation_cannot_expand_allowlist (input : RequestInput) (skills : List String)
    (cwdAllowed : String → Bool) (queueAllowed : SessionQueue.QueueSource → Bool)
    (h : inputWithinContext input skills cwdAllowed queueAllowed = true) :
    ∀ skill ∈ input.selectedSkillIds, skill ∈ skills := by
  simp only [inputWithinContext, Bool.and_eq_true] at h
  simpa using h.1.1.1.1

theorem rejected_queue_source_cannot_grant (input : RequestInput)
    (queue : RequestQueue) (skills : List String) (cwdAllowed : String → Bool)
    (queueAllowed : SessionQueue.QueueSource → Bool)
    (hqueue : input.queue = some queue) (hdeny : queueAllowed queue.source = false) :
    inputWithinContext input skills cwdAllowed queueAllowed = false := by
  simp [inputWithinContext, hqueue, hdeny]

theorem rejected_cwd_cannot_override_host_policy (input : RequestInput)
    (cwd : String) (skills : List String) (cwdAllowed : String → Bool)
    (queueAllowed : SessionQueue.QueueSource → Bool)
    (hcwd : input.cwd = some cwd) (hdeny : cwdAllowed cwd = false) :
    inputWithinContext input skills cwdAllowed queueAllowed = false := by
  simp [inputWithinContext, hcwd, hdeny]

/-- An edit whose authored input selects only skills is admitted exactly when its
skill selection is inside the Agent's context allowlist: the cwd, queue and
captured-context conjuncts of `inputWithinContext` are vacuous for that input. -/
inductive QueueEditResult where
  | accepted
  | refusedSkill
  deriving DecidableEq, Repr

def queueEditResult (selectedSkillIds contextSkillIds : List String) : QueueEditResult :=
  if inputWithinContext { selectedSkillIds := selectedSkillIds } contextSkillIds
      (fun _ => true) (fun _ => true)
  then .accepted
  else .refusedSkill

inductive OriginalRequest where
  | superseded
  | unchanged
  deriving DecidableEq, Repr

/-- An accepted edit replaces the original request; a refused edit leaves the
original request exactly as it was. -/
def originalAfterEdit : QueueEditResult → OriginalRequest
  | .accepted => .superseded
  | .refusedSkill => .unchanged

theorem edited_skill_outside_context_does_not_supersede_the_original :
    originalAfterEdit (queueEditResult ["unavailable"] []) = .unchanged := by
  decide

structure RequestWorkspace where
  workspaceId : Option String := none
  ownerNodeDid : Option String := none
  authority : Option BindingAuthority := none
  sealHash : Option String := none
  deriving DecidableEq, Repr

def requestWorkspaceFields (workspace : RequestWorkspace) : CanonicalFields :=
  textFieldsToBytes <|
    optionFields (fun s => [s]) workspace.workspaceId ++
    optionFields (fun s => [s]) workspace.ownerNodeDid ++
    optionFields (fun a => [a.toDefraDB]) workspace.authority ++
    optionFields (fun s => [s]) workspace.sealHash

/-- Workspace ownership/grants/seal validity are resolved by the existing
admission and workspace adapters, never granted by this structural check. -/
def requestWorkspaceWellFormed (workspace : RequestWorkspace) : Bool :=
  match workspace.workspaceId, workspace.ownerNodeDid, workspace.authority with
  | none, none, none => workspace.sealHash.isNone
  | some id, some owner, some _ =>
      !id.trim.isEmpty && id == id.trim &&
      !owner.trim.isEmpty && owner == owner.trim
  | _, _, _ => false

private def authorityRank : BindingAuthority → Nat
  | .readOnly => 0
  | .integrate => 1
  | .readWrite => 2

/-- The source is the existing authenticated exact bridge/entry observation.
No parent replication premise: cross-node bridges retain opaque parent IDs.
The executing node is deliberately not substituted for the workspace owner. -/
def requestWorkspaceWithinSource (request source : RequestWorkspace)
    (sourceAuthenticated : Bool) : Bool :=
  sourceAuthenticated && requestWorkspaceWellFormed request &&
    requestWorkspaceWellFormed source &&
    request.workspaceId == source.workspaceId &&
    request.ownerNodeDid == source.ownerNodeDid &&
    request.sealHash == source.sealHash &&
    match request.authority, source.authority with
    | none, none => true
    | some requested, some granted => authorityRank requested <= authorityRank granted
    | _, _ => false

theorem unauthenticated_workspace_source_denied (request source : RequestWorkspace) :
    requestWorkspaceWithinSource request source false = false := by
  simp [requestWorkspaceWithinSource]

theorem workspace_source_preserves_owner (request source : RequestWorkspace)
    (h : requestWorkspaceWithinSource request source true = true) :
    request.ownerNodeDid = source.ownerNodeDid := by
  simp only [requestWorkspaceWithinSource, Bool.and_eq_true, beq_iff_eq] at h
  exact h.1.1.2

theorem workspace_source_preserves_identity (request source : RequestWorkspace)
    (h : requestWorkspaceWithinSource request source true = true) :
    request.workspaceId = source.workspaceId := by
  simp only [requestWorkspaceWithinSource, Bool.and_eq_true, beq_iff_eq] at h
  exact h.1.1.1.2

/-- The source adapter authenticates every edge independently. -/
theorem nested_workspace_owner_preserved (root child grandchild : RequestWorkspace)
    (hc : requestWorkspaceWithinSource child root true = true)
    (hg : requestWorkspaceWithinSource grandchild child true = true) :
    grandchild.ownerNodeDid = root.ownerNodeDid := by
  exact (workspace_source_preserves_owner grandchild child hg).trans
    (workspace_source_preserves_owner child root hc)

end Enrollment
