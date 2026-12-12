import Proofs.Shared.TextNormalization

namespace VoiceProfile

def minSampleRate : Nat := 8000
def maxSampleRate : Nat := 48000
def minPauseMillis : Nat := 200
def maxPauseMillis : Nat := 5000
def minQuickPauseMillis : Nat := 100
def maxEchoGuardMillis : Nat := 2000
def approvalQuestion : String := "{question}"

/-- Turn-ending timing bounds for a voice conversation. -/
structure Turn where
  pauseMillis : Nat
  quickPauseMillis : Nat
  echoGuardMillis : Nat
  deriving DecidableEq, Repr

/-- Default timings when a pack omits `turn` or writes `"turn": null`. -/
def defaultTurn : Turn :=
  { pauseMillis := 1500
    quickPauseMillis := 800
    echoGuardMillis := 250 }

/-- Spoken prompt templates around tool approval. -/
structure Say where
  approval : String
  approvalAgain : String
  approved : String
  denied : String
  noAnswer : String
  deriving DecidableEq, Repr

/-- Validation inputs for a `VoiceProfile` document.

External premises:
- `transcriptionUrlValid` and `speechUrlValid` report whether the URL strings
  parse as absolute `http` or `https` URLs (`url::Url::parse`).
- `correctionPatternsValid` reports, in order, whether each correction pattern
  compiles as a case-insensitive regular expression (`regex::RegexBuilder`). -/
structure ProfileFacts where
  voiceProfileId : String
  nodeDid : String
  agentDid : Option String
  language : String
  transcriptionModel : String
  speechModel : String
  transcriptionUrlValid : Bool
  speechUrlValid : Bool
  sampleRate : Nat
  turn : Turn
  say : Say
  yes : List String
  no : List String
  correctionPatternsValid : List Bool
  deriving DecidableEq, Repr

/-- Every distinct validation rule a `VoiceProfile` can violate. Reported
together rather than stopping at the first so callers can fix every issue in
one pass. -/
inductive Violation where
  | emptyVoiceProfileId
  | emptyNodeDid
  | emptyAgentDid
  | emptyLanguage
  | emptyTranscriptionModel
  | emptySpeechModel
  | invalidTranscriptionUrl
  | invalidSpeechUrl
  | sampleRateOutOfRange
  | pauseMillisOutOfRange
  | quickPauseMillisOutOfRange
  | echoGuardMillisOutOfRange
  | approvalMissingQuestionSlot
  | emptySayApproval
  | emptySayApprovalAgain
  | emptySayApproved
  | emptySayDenied
  | emptySayNoAnswer
  | emptyYesList
  | blankYesWord
  | emptyNoList
  | blankNoWord
  | overlappingYesNoWord
  | invalidCorrectionPattern
  deriving DecidableEq, Repr

def isBlank (s : String) : Bool :=
  (TextNormalization.canonicalObjective s).isEmpty

def containsQuestionSlot (s : String) : Bool :=
  (s.splitOn approvalQuestion).length > 1

def normalizeWord (s : String) : String :=
  (TextNormalization.canonicalObjective s).toLower

/-- Decision: no non-blank word may appear in both `yes` and `no` (compared
case-insensitively after trimming), because a shared word could both approve
and deny the same tool call. Blank words are reported separately and do not
trigger an overlap violation on their own. -/
def hasYesNoOverlap (yes no : List String) : Bool :=
  let yesWords := (yes.map normalizeWord).filter fun w => !w.isEmpty
  no.any fun word =>
    let normalized := normalizeWord word
    !normalized.isEmpty && yesWords.contains normalized

def turnViolations (t : Turn) : List Violation :=
  (if t.pauseMillis < minPauseMillis || t.pauseMillis > maxPauseMillis then [.pauseMillisOutOfRange] else []) ++
  (if t.quickPauseMillis < minQuickPauseMillis || t.quickPauseMillis > t.pauseMillis then [.quickPauseMillisOutOfRange] else []) ++
  (if t.echoGuardMillis > maxEchoGuardMillis then [.echoGuardMillisOutOfRange] else [])

def sayViolations (s : Say) : List Violation :=
  (if !containsQuestionSlot s.approval then [.approvalMissingQuestionSlot] else []) ++
  (if isBlank s.approval then [.emptySayApproval] else []) ++
  (if isBlank s.approvalAgain then [.emptySayApprovalAgain] else []) ++
  (if isBlank s.approved then [.emptySayApproved] else []) ++
  (if isBlank s.denied then [.emptySayDenied] else []) ++
  (if isBlank s.noAnswer then [.emptySayNoAnswer] else [])

def phraseWordViolations (yes no : List String) : List Violation :=
  (if yes.isEmpty then [.emptyYesList] else []) ++
  (if yes.any isBlank then [.blankYesWord] else []) ++
  (if no.isEmpty then [.emptyNoList] else []) ++
  (if no.any isBlank then [.blankNoWord] else []) ++
  (if hasYesNoOverlap yes no then [.overlappingYesNoWord] else [])

def correctionViolations (patternsValid : List Bool) : List Violation :=
  patternsValid.filterMap fun valid =>
    if valid then none else some .invalidCorrectionPattern

/-- Complete ordered list of violations for a `VoiceProfile`. -/
def violations (p : ProfileFacts) : List Violation :=
  (if isBlank p.voiceProfileId then [.emptyVoiceProfileId] else []) ++
  (if isBlank p.nodeDid then [.emptyNodeDid] else []) ++
  (if match p.agentDid with | some id => isBlank id | none => false then [.emptyAgentDid] else []) ++
  (if isBlank p.language then [.emptyLanguage] else []) ++
  (if isBlank p.transcriptionModel then [.emptyTranscriptionModel] else []) ++
  (if isBlank p.speechModel then [.emptySpeechModel] else []) ++
  (if !p.transcriptionUrlValid then [.invalidTranscriptionUrl] else []) ++
  (if !p.speechUrlValid then [.invalidSpeechUrl] else []) ++
  (if p.sampleRate < minSampleRate || p.sampleRate > maxSampleRate then [.sampleRateOutOfRange] else []) ++
  turnViolations p.turn ++
  sayViolations p.say ++
  phraseWordViolations p.yes p.no ++
  correctionViolations p.correctionPatternsValid

def isValid (p : ProfileFacts) : Bool :=
  (violations p).isEmpty

theorem default_turn_is_valid : turnViolations defaultTurn = [] := by
  decide

theorem valid_iff_no_violations (p : ProfileFacts) :
    isValid p = true ↔ violations p = [] := by
  simp [isValid, List.isEmpty_iff]

theorem shared_yes_no_word_rejected (p : ProfileFacts) (y n : String)
    (hy : y ∈ p.yes) (hn : n ∈ p.no)
    (hNonEmpty : (normalizeWord n).isEmpty = false)
    (hEq : normalizeWord y = normalizeWord n) :
    .overlappingYesNoWord ∈ violations p ∧ isValid p = false := by
  have hYesMem : normalizeWord n ∈ (p.yes.map normalizeWord).filter (fun w => !w.isEmpty) := by
    rw [List.mem_filter]
    refine ⟨?_, ?_⟩
    · rw [← hEq]
      exact List.mem_map_of_mem normalizeWord hy
    · simp [hNonEmpty]
  have hOverlap : hasYesNoOverlap p.yes p.no = true := by
    unfold hasYesNoOverlap
    rw [List.any_eq_true]
    refine ⟨n, hn, ?_⟩
    simp [hNonEmpty, hYesMem]
  have hMem : .overlappingYesNoWord ∈ violations p := by
    simp [violations, phraseWordViolations, hOverlap]
  refine ⟨hMem, ?_⟩
  cases h : violations p with
  | nil => simp [h] at hMem
  | cons _ _ => simp [isValid, h]

theorem approval_without_question_slot_rejected (p : ProfileFacts)
    (hMissing : containsQuestionSlot p.say.approval = false) :
    .approvalMissingQuestionSlot ∈ violations p ∧ isValid p = false := by
  have hMem : .approvalMissingQuestionSlot ∈ violations p := by
    simp [violations, sayViolations, hMissing]
  refine ⟨hMem, ?_⟩
  cases h : violations p with
  | nil => simp [h] at hMem
  | cons _ _ => simp [isValid, h]

theorem sample_rate_out_of_bounds_rejected (p : ProfileFacts)
    (hOut : p.sampleRate < minSampleRate ∨ p.sampleRate > maxSampleRate) :
    .sampleRateOutOfRange ∈ violations p ∧ isValid p = false := by
  have hCond : (decide (p.sampleRate < minSampleRate) || decide (p.sampleRate > maxSampleRate)) = true := by
    cases hOut with
    | inl h => simp [h]
    | inr h => simp [h]
  have hMem : .sampleRateOutOfRange ∈ violations p := by
    simp [violations, hCond]
  refine ⟨hMem, ?_⟩
  cases h : violations p with
  | nil => simp [h] at hMem
  | cons _ _ => simp [isValid, h]

theorem quick_pause_above_pause_rejected (p : ProfileFacts)
    (hGt : p.turn.quickPauseMillis > p.turn.pauseMillis) :
    .quickPauseMillisOutOfRange ∈ violations p ∧ isValid p = false := by
  have hMem : .quickPauseMillisOutOfRange ∈ violations p := by
    simp [violations, turnViolations, hGt]
  refine ⟨hMem, ?_⟩
  cases h : violations p with
  | nil => simp [h] at hMem
  | cons _ _ => simp [isValid, h]

theorem invalid_url_rejected (p : ProfileFacts)
    (hInvalid : p.transcriptionUrlValid = false ∨ p.speechUrlValid = false) :
    isValid p = false := by
  cases hInvalid with
  | inl h =>
    have hMem : .invalidTranscriptionUrl ∈ violations p := by
      simp [violations, h]
    cases hv : violations p with
    | nil => simp [hv] at hMem
    | cons _ _ => simp [isValid, hv]
  | inr h =>
    have hMem : .invalidSpeechUrl ∈ violations p := by
      simp [violations, h]
    cases hv : violations p with
    | nil => simp [hv] at hMem
    | cons _ _ => simp [isValid, hv]

theorem invalid_correction_pattern_rejected (p : ProfileFacts)
    (hBad : false ∈ p.correctionPatternsValid) :
    .invalidCorrectionPattern ∈ violations p ∧ isValid p = false := by
  have hCorr : .invalidCorrectionPattern ∈ correctionViolations p.correctionPatternsValid := by
    unfold correctionViolations
    rw [List.mem_filterMap]
    exact ⟨false, hBad, rfl⟩
  have hMem : .invalidCorrectionPattern ∈ violations p := by
    simp [violations, hCorr]
  refine ⟨hMem, ?_⟩
  cases h : violations p with
  | nil => simp [h] at hMem
  | cons _ _ => simp [isValid, h]

theorem multiple_violations_accumulated (p : ProfileFacts)
    (hLang : isBlank p.language = true)
    (hRate : p.sampleRate < minSampleRate)
    (hEcho : p.turn.echoGuardMillis > maxEchoGuardMillis) :
    .emptyLanguage ∈ violations p ∧
    .sampleRateOutOfRange ∈ violations p ∧
    .echoGuardMillisOutOfRange ∈ violations p := by
  simp [violations, turnViolations, hLang, hRate, hEcho]

end VoiceProfile
