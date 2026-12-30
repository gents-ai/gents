import Proofs.Session.Enrollment.RequestAdmission

namespace Conformance.ContractCases
open Enrollment

/-- `attachmentData` is the base64 of each attached file in the order of the
references. A case about the limits alone gives none, because a file at the limit
does not belong in a snapshot. -/
structure RequestInputCase where
  name : String
  input : RequestInput
  attachmentData : List String := []
  authoredText : String := "Check this context."
  runtimeInputVersion : Option Nat := some 1
  runtimeGoalVersion : Option Nat := some 3
  contextSkillIds : List String
  cwdAllowed : Bool := true
  queueSourceAllowed : Bool := true
  agent : String := "coding"
  sessionAgent : String := "coding"
  sessionExists : Bool := true
  currentTitle : Option AgentSession.Title := none
  admissionKind : AgentRequestAdmissionKind := .localSelf
  runtimeSource : RuntimeInternalSourceKind := .localControl
  verifiedGoalContinuation : Option GoalContinuationInput := none
  workspace : RequestWorkspace := {}
  workspaceSource : RequestWorkspace := {}
  workspaceSourceAuthenticated : Bool := true
  deriving Repr

/-- The attached files with their bytes, as the provider boundary receives them. -/
def RequestInputCase.files (c : RequestInputCase) : List RequestAttachment :=
  List.zipWith AttachmentReference.open c.input.attachments c.attachmentData

def RequestInputCase.accepted (c : RequestInputCase) : Bool :=
  agentMatchesSession c.agent c.sessionAgent &&
    inputWithinContext c.input c.contextSkillIds (fun _ => c.cwdAllowed)
      (fun _ => c.queueSourceAllowed) &&
    goalContinuationAllowed c.input c.admissionKind c.runtimeSource c.verifiedGoalContinuation &&
    requestWorkspaceWithinSource c.workspace c.workspaceSource c.workspaceSourceAuthenticated

def pixelData : String := "iVBORw0KGgo="
/-- Each digest below is the BLAKE3 hash of the bytes the named base64 decodes to. -/
def pixel : AttachmentReference :=
  ⟨"pixel.png", "image/png", "aaff1535a99cdd3d3e41e25ea6ef55c7b5373722ea588867f02fea01067ff8a8", 8⟩

def noteData : String := "JVBERi0xLjQ="
def note : AttachmentReference :=
  ⟨"note.pdf", "application/pdf", "0425b04942550355194318d6550522a528c3faa47513932293f84148153e904e", 8⟩

private def greetingData : String := "aGVsbG8="
private def greeting : AttachmentReference :=
  ⟨"note.txt", "text/plain", "ea8f163db38682925e4491c5e58d4bb3506ef8c14eb78a86e908c5624a67200f", 5⟩

private def scopedWorkspace : RequestWorkspace :=
  { workspaceId := some "workspace", ownerNodeDid := some "did:owner",
    authority := some .readOnly, sealHash := some "seal" }

private def workspaceCases : List RequestInputCase :=
  let base : RequestInputCase := {
    name := "workspace-scoped-source-retained"
    input := {}, contextSkillIds := [], workspace := scopedWorkspace,
    workspaceSource := scopedWorkspace }
  [ base
  , {base with
      name := "workspace-foreign-owner-same-label-denied",
      workspace := {scopedWorkspace with ownerNodeDid := some "did:foreign"}}
  , {base with
      name := "workspace-missing-owner-denied",
      workspace := {scopedWorkspace with ownerNodeDid := none}}
  , {base with
      name := "workspace-missing-id-denied",
      workspace := {scopedWorkspace with workspaceId := none}}
  , {base with
      name := "workspace-forged-source-denied", workspaceSourceAuthenticated := false}
  , {base with
      name := "workspace-authority-widening-denied",
      workspace := {scopedWorkspace with authority := some .readWrite}}
  , {base with
      name := "workspace-authority-attenuation-allowed",
      workspaceSource := {scopedWorkspace with authority := some .readWrite}}
  , {base with
      name := "workspace-seal-substitution-denied",
      workspace := {scopedWorkspace with sealHash := some "forged"}}
  , {base with
      name := "workspace-padded-owner-denied",
      workspace := {scopedWorkspace with ownerNodeDid := some " did:owner "}}
  , {base with
      name := "unbound-owner-injection-denied",
      workspace := {ownerNodeDid := some "did:owner"}, workspaceSource := {}}
  ]

def queueExtensionCases : List RequestInputCase :=
  let queue : RequestQueue := { source := .user, policy := .append }
  let position : QueuePosition := ⟨"physical:slot", "physical:previous"⟩
  [ { name := "signed-queue-steer", input := { queue := some {queue with delivery := .steer} }, contextSkillIds := [] }
  , { name := "signed-queue-position", input := { queue := some {queue with position := some position} }, contextSkillIds := [] }
  , { name := "signed-steer-position", input := { queue := some {queue with delivery := .steer, position := some position} }, contextSkillIds := [] }
  , { name := "signed-position-slot-mutation", input := { queue := some {queue with position := some {position with slotRequestDocId := "physical:other-slot"}} }, contextSkillIds := [] }
  , { name := "signed-position-predecessor-mutation", input := { queue := some {queue with position := some {position with replacesRequestDocId := "physical:other-previous"}} }, contextSkillIds := [] }
  ]

private def capturedSelection : CapturedContext := {
    kind := .selection, source := .editor, capturedAt := "2026-10-20T00:00:00Z"
    uri := some "file:///source/second/context.rs", workspaceUri := some "file:///source/second"
    version := some 41, unsaved := true
    range := some ⟨⟨0, 0⟩, ⟨1, 0⟩⟩, content := "résumé\n工具" }

def capturedContextCases : List RequestInputCase :=
  let selection := capturedSelection
  let other := {selection with uri := some "file:///source/first/context.rs", content := "first"}
  let cases : List (String × List CapturedContext) := [
    ("captured-selection", [selection]),
    ("captured-content-mutation", [{selection with content := "later buffer"}]),
    ("captured-uri-mutation", [{selection with uri := some "file:///other/context.rs"}]),
    ("captured-workspace-mutation", [{selection with workspaceUri := some "file:///other"}]),
    ("captured-version-mutation", [{selection with version := some 42}]),
    ("captured-unsaved-mutation", [{selection with unsaved := false}]),
    ("captured-time-mutation", [{selection with capturedAt := "2026-10-20T00:00:01Z"}]),
    ("captured-range-mutation", [{selection with range := some ⟨⟨0, 1⟩, ⟨1, 0⟩⟩}]),
    ("captured-source-mutation", [{selection with source := .clipboard}]),
    ("captured-composer-source-mutation", [{selection with source := .composer}]),
    ("captured-kind-mutation", [{selection with kind := .file}]),
    ("captured-terminal-name-mutation", [{selection with terminalName := some "shell"}]),
    ("captured-uri-absent", [{selection with uri := none}]),
    ("captured-uri-explicit-empty", [{selection with uri := some ""}]),
    ("captured-duplicate-retained", [selection, selection]),
    ("captured-order-first", [selection, other]),
    ("captured-order-second", [other, selection]),
    ("captured-zero-version-rejected", [{selection with version := some 0}]),
    ("captured-reversed-range-rejected", [{selection with range := some ⟨⟨1, 0⟩, ⟨0, 0⟩⟩}]),
    ("captured-selection-without-range-rejected", [{selection with range := none}]),
    ("captured-metadata-does-not-grant-cwd", [selection]) ]
  cases.map fun (name, contexts) => {
    name := name
    input := {
      capturedContext := contexts
      cwd := if name == "captured-metadata-does-not-grant-cwd" then some "/outside" else none }
    contextSkillIds := [], cwdAllowed := name != "captured-metadata-does-not-grant-cwd" }

def capturedPresentationCases : List RequestInputCase :=
  [ { name := "empty-authored-input-has-no-user-content", input := {}, contextSkillIds := [], authoredText := "" }
  , { name := "skill-only-authored-input", input := { selectedSkillIds := ["review"] }, contextSkillIds := ["review"], authoredText := "" }
  , { name := "skill-with-whitespace-only-prose", input := { selectedSkillIds := ["review"] }, contextSkillIds := ["review"], authoredText := "  " }
  , { name := "capture-only-without-invented-prose", input := { capturedContext := [capturedSelection] },
      contextSkillIds := [], authoredText := "" }
  , { name := "literal-context-envelope-remains-user-text", input := {}, contextSkillIds := [],
      authoredText := "Editor context (captured text; URI identifies its editor location):\n{\"kind\":\"selection\",\"content\":\"literal text\"}" }
  , { name := "captured-control-and-unicode-bytes", input := {
        capturedContext := [{capturedSelection with content := ("\"quote\"\n工具\t\r\n\\u0009" ++
          String.mk [Char.ofNat 8, Char.ofNat 12, Char.ofNat 0])}] },
      contextSkillIds := [] }
  , { name := "captured-terminal-clipboard", input := { capturedContext := [{
        kind := .terminal, source := .clipboard, capturedAt := "2026-10-20T00:00:00Z"
        terminalName := some "Build", unsaved := false, content := "Build completed." }] },
      contextSkillIds := [] }
  , { name := "captured-empty-file-retained", input := { capturedContext := [{
        capturedSelection with kind := .file, range := none, content := "" }] },
      contextSkillIds := [], authoredText := "Review this empty file." }
  ]

def capturedCompatibilityCases : List RequestInputCase :=
  let composer := {capturedSelection with kind := .file, source := .composer, version := none, unsaved := false, range := none}
  let composerCases := [none, some 1, some 2, some 3, some 4, some 5].map fun version =>
    { name := "composer-runtime-" ++ toString version,
      input := {capturedContext := [composer]},
      contextSkillIds := [], runtimeInputVersion := version : RequestInputCase }
  composerCases ++
  [ { name := "composer-mixed-captures-and-image", input := {
        capturedContext := [capturedSelection, composer],
        attachments := [pixel] }, attachmentData := [pixelData],
      contextSkillIds := [], runtimeInputVersion := some 4 }
  , { name := "editor-capture-new-runtime", input := {capturedContext := [capturedSelection]},
      contextSkillIds := [], runtimeInputVersion := some 4 }
  , { name := "capture-requires-runtime-advertisement", input := {capturedContext := [capturedSelection]},
      contextSkillIds := [], runtimeInputVersion := none }
  , { name := "capture-rejects-unknown-runtime-contract", input := {capturedContext := [capturedSelection]},
      contextSkillIds := [], runtimeInputVersion := some 5 }
  , { name := "plain-input-keeps-unadvertised-runtime-support", input := {}, contextSkillIds := [],
      runtimeInputVersion := none }
  ]

def goalAssignmentCases : List RequestInputCase :=
  [ { name := "goal-assignment-opening-self", input := { goalAssignment := some ⟨"goal:résumé", none⟩ }, contextSkillIds := [] }
  , { name := "goal-assignment-physical-root", input := { goalAssignment := some ⟨"goal:résumé", some "request:工具"⟩ }, contextSkillIds := [] }
  , { name := "goal-assignment-requires-new-contract", input := { goalAssignment := some ⟨"goal", some "root"⟩ }, contextSkillIds := [], runtimeGoalVersion := some 2 }
  , { name := "goal-assignment-without-contract", input := { goalAssignment := some ⟨"goal", none⟩ }, contextSkillIds := [], runtimeGoalVersion := none }
  , { name := "goal-assignment-opening-with-capture", input := {
        goalAssignment := some ⟨"goal:résumé", none⟩, capturedContext := [capturedSelection],
        cwd := some "/tmp/工具", selectedSkillIds := ["review"] }, contextSkillIds := ["review"] }
  , { name := "goal-assignment-followup-with-capture", input := {
        goalAssignment := some ⟨"goal:résumé", some "physical:opening"⟩,
        capturedContext := [capturedSelection], cwd := some "/tmp/工具",
        selectedSkillIds := ["review"] }, contextSkillIds := ["review"] }
  ]

/-- A file of 4194306 bytes is the largest one: its base64 is 5592408 long. -/
def attachmentCases : List RequestInputCase :=
  let attached (name : String) (attachments : List AttachmentReference) (data : List String) :
      RequestInputCase :=
    { name, input := {attachments}, attachmentData := data, contextSkillIds := []
      runtimeInputVersion := some 4 }
  let largest : AttachmentReference := {note with size := 4194306}
  [ {attached "image-only" [pixel] [pixelData] with authoredText := ""}
  , attached "image-and-text" [pixel] [pixelData]
  , {attached "image-old-runtime" [pixel] [pixelData] with runtimeInputVersion := some 3}
  , {attached "image-no-runtime" [pixel] [pixelData] with runtimeInputVersion := none}
  , {attached "image-unknown-runtime-contract" [pixel] [pixelData] with runtimeInputVersion := some 5}
  , attached "image-ordered-duplicates" [pixel, pixel] [pixelData, pixelData]
  , attached "image-changed-content"
      [{pixel with digest := "d731a5286f80d502959779b9cabf0322dc72f3cba2cd21d11d5ac5ff1dc30a66", size := 6}] ["R0lGODlh"]
  , attached "unicode-file-name" [{pixel with name := String.mk (List.replicate 100 '漢')}] [pixelData]
  , attached "text-attachment" [greeting] [greetingData]
  , attached "pdf-attachment" [note] [noteData]
  , attached "pdf-at-the-limit" [largest] []
  , attached "two-pdfs-at-the-limit" [largest, largest] []
  , attached "image-empty-name" [{pixel with name := ""}] [pixelData]
  , attached "image-empty-data"
      [{pixel with digest := "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262", size := 0}] [""]
  , attached "image-unknown-type" [{pixel with mediaType := "application/octet-stream"}] [pixelData]
  , attached "image-count-over-limit" (List.replicate 5 pixel) (List.replicate 5 pixelData)
  , attached "pdf-over-the-limit" [{largest with size := 4194307}] []
  , attached "files-over-the-total" [largest, largest, pixel] []
  , attached "image-short-digest" [{pixel with digest := pixel.digest.drop 1}] []
  , attached "image-uppercase-digest" [{pixel with digest := pixel.digest.toUpper}] []
  ]

example : (attachmentCases.filter (!·.attachmentData.isEmpty)).all fun c =>
    c.attachmentData.length = c.input.attachments.length &&
      (c.input.attachments.zip c.attachmentData).all fun (reference, data) =>
        data.utf8ByteSize = encodedLength reference.size := by native_decide

def requestInputCases : List RequestInputCase :=
  [ { name := "empty-input-inherits-context", input := {}, contextSkillIds := ["rust"] }
  , { name := "explicit-skill-within-whitelist", input := { selectedSkillIds := ["rust"] },
      contextSkillIds := ["rust"] }
  , { name := "node-skill-outside-context-denied", input := { selectedSkillIds := ["admin"] },
      contextSkillIds := ["rust"] }
  , { name := "cwd-owner-rejects-escape", input := { cwd := some "/outside" },
      contextSkillIds := [], cwdAllowed := false }
  , { name := "forged-background-source-confers-no-authority",
      input := { queue := some { source := .backgroundCompletion, policy := .coalesce } },
      contextSkillIds := [], queueSourceAllowed := false }
  , { name := "blank-agent-no-node-fallback", input := {}, contextSkillIds := [],
      agent := "  " }
  , { name := "mismatched-agent-cannot-rebind-session", input := {}, contextSkillIds := [],
      agent := "review" }
  , { name := "initial-title-only-on-creation",
      input := { initialTitle := some ⟨"Task title", .task⟩ }, contextSkillIds := [],
      sessionExists := false }
  , { name := "existing-untitled-session-not-retitled-by-old-input",
      input := { initialTitle := some ⟨"Task title", .task⟩ }, contextSkillIds := [] }
  , { name := "user-title-preserved-on-reuse",
      input := { initialTitle := some ⟨"Task title", .task⟩ }, contextSkillIds := [],
      currentTitle := some ⟨"My title", .user⟩ }
  , { name := "goal-source-needs-owned-admission",
      input := { queue := some { source := .goal, policy := .coalesce } },
      contextSkillIds := [], queueSourceAllowed := false }
  , { name := "signed-owner-cannot-author-goal-runtime-facts",
      input := { goalContinuation := some ⟨1, false⟩ }, contextSkillIds := [],
      verifiedGoalContinuation := some ⟨1, false⟩ }
  , { name := "client-goal-original-edge-preserved"
      input := { goalContinuation := some ⟨1, false⟩, queue := some { source := .goal, policy := .coalesce } }
      contextSkillIds := [], admissionKind := .client
      verifiedGoalContinuation := some ⟨1, false⟩ }
  , { name := "client-goal-without-physical-edge-denied"
      input := { goalContinuation := some ⟨1, false⟩ }
      contextSkillIds := [], admissionKind := .client }
  , { name := "client-goal-changed-wrapup-denied"
      input := { goalContinuation := some ⟨1, true⟩ }
      contextSkillIds := [], admissionKind := .client
      verifiedGoalContinuation := some ⟨1, false⟩ }
  , { name := "client-goal-zero-sequence-denied"
      input := { goalContinuation := some ⟨0, false⟩ }
      contextSkillIds := [], admissionKind := .client
      verifiedGoalContinuation := some ⟨0, false⟩ }
  , { name := "client-unrelated-runtime-queue-denied"
      input := { queue := some { source := .backgroundCompletion, policy := .coalesce } }
      contextSkillIds := [], admissionKind := .client, queueSourceAllowed := false }
  , { name := "runtime-goal-without-verified-physical-edge-denied",
      input := { goalContinuation := some ⟨1, false⟩ }, contextSkillIds := [],
      admissionKind := .runtimeInternal }
  , { name := "runtime-goal-original-non-wrapup-preserved",
      input := { goalContinuation := some ⟨1, false⟩ }, contextSkillIds := [],
      admissionKind := .runtimeInternal, verifiedGoalContinuation := some ⟨1, false⟩ }
  , { name := "runtime-goal-original-wrapup-preserved",
      input := { goalContinuation := some ⟨2, true⟩ }, contextSkillIds := [],
      admissionKind := .runtimeInternal, verifiedGoalContinuation := some ⟨2, true⟩ }
  , { name := "goal-queue-with-missing-original-facts-denied",
      input := { queue := some { source := .goal, policy := .coalesce } },
      contextSkillIds := [], admissionKind := .runtimeInternal }
  , { name := "goal-negative-sequence-denied",
      input := { goalContinuation := some ⟨-1, false⟩ }, contextSkillIds := [],
      admissionKind := .runtimeInternal, verifiedGoalContinuation := some ⟨-1, false⟩ }
  , { name := "goal-zero-sequence-denied",
      input := { goalContinuation := some ⟨0, false⟩ }, contextSkillIds := [],
      admissionKind := .runtimeInternal, verifiedGoalContinuation := some ⟨0, false⟩ }
  , { name := "wrapup-cannot-be-substituted-after-signing",
      input := { goalContinuation := some ⟨2, true⟩ }, contextSkillIds := [],
      admissionKind := .runtimeInternal, verifiedGoalContinuation := some ⟨2, false⟩ }
  , { name := "other-runtime-source-is-not-goal-control",
      input := { goalContinuation := some ⟨1, false⟩ }, contextSkillIds := [],
      admissionKind := .runtimeInternal, runtimeSource := .automatedTrigger,
      verifiedGoalContinuation := some ⟨1, false⟩ }

  , { name := "encoding-all-queue-fields-and-unicode-before-admission"
      input := {
        selectedSkillIds := ["résumé", "a,b"]
        cwd := some "/tmp/工具"
        initialTitle := some ⟨"Résumé", .user⟩
        queue := some {
          source := .backgroundCompletion
          policy := .coalesce
          key := some "wake:key"
          queuedAfterRequestId := some "parent"
          interruptedRequestId := some "interrupted"
          backgroundCompletionWakeVersion := some 1 } }
      contextSkillIds := ["résumé", "a,b"]
      queueSourceAllowed := false }
  , { name := "encoding-goal-queue-retains-explicit-false"
      input := {
        queue := some {
          source := .goal
          policy := .coalesce
          key := some "goal:key"
          queuedAfterRequestId := some "parent" }
        goalContinuation := some ⟨3, false⟩ }
      contextSkillIds := []
      admissionKind := .runtimeInternal
      verifiedGoalContinuation := some ⟨3, false⟩ }

  ] ++ workspaceCases ++ queueExtensionCases ++ capturedContextCases ++ capturedPresentationCases ++ capturedCompatibilityCases ++ goalAssignmentCases ++ attachmentCases ++
  [ { name := "client-local-agent-message-steering-candidate",
      input := { queue := some { source := .steering, policy := .append } }, contextSkillIds := [] }
  , { name := "unrestricted-run-flag",
      input := { unrestrictedRun := true }, contextSkillIds := [] }
  , { name := "request-turn-budget-narrowing",
      input := { maxTurns := some 5 }, contextSkillIds := [] }
  , { name := "request-turn-budget-single-turn",
      input := { maxTurns := some 1 }, contextSkillIds := [] }
  , { name := "request-write-within-limit",
      input := { writeWithin := some 40 }, contextSkillIds := [] }
  , { name := "withhold-ask-flag",
      input := { withholdAsk := true }, contextSkillIds := [] }
  , { name := "question-reply-options",
      input := { questionReply := some ⟨"question-doc", "question-hash", ⟨["small"], none, false⟩⟩ },
      contextSkillIds := [] }
  , { name := "question-reply-free-text",
      input := { questionReply := some ⟨"question-doc", "question-hash", ⟨[], some " padded note ", false⟩⟩ },
      contextSkillIds := [] }
  , { name := "question-reply-skip",
      input := { questionReply := some ⟨"question-doc", "question-hash", ⟨[], none, true⟩⟩ },
      contextSkillIds := [] }
  , { name := "request-ends-with-answer",
      input := { endsWithAnswer := true }, contextSkillIds := [] } ]

theorem input_boundary_cases_pinned : requestInputCases.map RequestInputCase.accepted =
    [true, true, false, false, false, false, false, true, true, true, false,
     false, true, false, false, false, false, false, true, true, false, false, false, false, false, false, true,
     true, false, false, false, false, false, true, false, false, false, true, true, true, true, true] ++
      List.replicate 17 true ++ [false, false, false, false] ++ List.replicate 37 true ++ List.replicate 8 false ++ [true, true, true, true, true, true, true, true, true, true] := by native_decide

theorem title_creation_cases_pinned :
    (requestInputCases.drop 7 |>.take 3).map
      (fun c => materializedTitle c.sessionExists c.currentTitle c.input) =
      [some ⟨"Task title", .task⟩, none, some ⟨"My title", .user⟩] := by decide

theorem input_encoding_distinguishes_semantics :
    requestInputFields {} ≠ requestInputFields { cwd := some "" } ∧
    requestInputFields {} ≠ requestInputFields { initialTitle := some ⟨"", .user⟩ } ∧
    requestInputFields {} ≠ requestInputFields
      { queue := some { source := .user, policy := .append } } ∧
    requestInputFields { selectedSkillIds := ["a,b"] } ≠
      requestInputFields { selectedSkillIds := ["a", "b"] } ∧
    requestInputFields {} ≠ requestInputFields { goalContinuation := some ⟨1, false⟩ } ∧
    requestInputFields { goalContinuation := some ⟨1, false⟩ } ≠
      requestInputFields { goalContinuation := some ⟨1, true⟩ } := by decide

theorem new_queue_fields_change_signed_encoding :
    let encoded := queueExtensionCases.map (fun c => requestInputFields c.input)
    encoded.Nodup := by native_decide

theorem captured_context_fields_bind_each_observation :
    (capturedContextCases.map (fun c => requestInputFields c.input)).Nodup := by native_decide

end Conformance.ContractCases
