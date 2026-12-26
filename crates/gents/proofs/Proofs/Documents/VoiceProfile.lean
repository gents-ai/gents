import Proofs.Shared.TextNormalization

namespace VoiceProfile

def minSampleRate : Nat := 8000
def maxSampleRate : Nat := 48000
def minPauseMillis : Nat := 200
def maxPauseMillis : Nat := 5000
def minQuickPauseMillis : Nat := 100
def maxEchoGuardMillis : Nat := 2000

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

/-- The speech request fields Gents itself sets. A profile's speech `options`
are merged into the same request body, so they may not name these. -/
def reservedSpeechOptionKeys : List String :=
  ["model", "input", "voice", "response_format"]

/-- Validation inputs for a `VoiceProfile` document.

External premises:
- `transcriptionUrlValid` and `speechUrlValid` report whether the URL strings
  parse as absolute `http` or `https` URLs (`url::Url::parse`).
- `speechOptionKeys` are the keys of the speech `options` object, exactly as
  written (none when a pack omits `options` or writes `"options": null`). -/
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
  speechOptionKeys : List String
  turn : Turn
  dictionaryIds : List String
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
  | reservedSpeechOption
  | pauseMillisOutOfRange
  | quickPauseMillisOutOfRange
  | echoGuardMillisOutOfRange
  | emptyDictionaryId
  | duplicateDictionaryId
  deriving DecidableEq, Repr

def isBlank (s : String) : Bool :=
  (TextNormalization.canonicalObjective s).isEmpty

def turnViolations (t : Turn) : List Violation :=
  (if t.pauseMillis < minPauseMillis || t.pauseMillis > maxPauseMillis then [.pauseMillisOutOfRange] else []) ++
  (if t.quickPauseMillis < minQuickPauseMillis || t.quickPauseMillis > t.pauseMillis then [.quickPauseMillisOutOfRange] else []) ++
  (if t.echoGuardMillis > maxEchoGuardMillis then [.echoGuardMillisOutOfRange] else [])

/-- Decision: every non-blank dictionary ID may appear at most once (compared
after trimming Unicode whitespace). Blank IDs are reported separately and do not
trigger a duplicate violation on their own. -/
def duplicateDictionaryViolations (ids : List String) : List Violation :=
  (ids.foldl
    (fun (acc : List String × List Violation) raw =>
      let trimmed := TextNormalization.canonicalObjective raw
      if trimmed.isEmpty then acc
      else if acc.1.contains trimmed then (acc.1, acc.2 ++ [.duplicateDictionaryId])
      else (trimmed :: acc.1, acc.2))
    ([], [])).2

def dictionaryViolations (ids : List String) : List Violation :=
  (if ids.any isBlank then [.emptyDictionaryId] else []) ++
  duplicateDictionaryViolations ids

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
  (if p.speechOptionKeys.any (reservedSpeechOptionKeys.contains ·) then [.reservedSpeechOption] else []) ++
  turnViolations p.turn ++
  dictionaryViolations p.dictionaryIds

def isValid (p : ProfileFacts) : Bool :=
  (violations p).isEmpty

theorem default_turn_is_valid : turnViolations defaultTurn = [] := by
  decide

theorem valid_iff_no_violations (p : ProfileFacts) :
    isValid p = true ↔ violations p = [] := by
  simp [isValid, List.isEmpty_iff]

theorem blank_dictionary_id_rejected (p : ProfileFacts) (d : String)
    (hd : d ∈ p.dictionaryIds) (hBlank : isBlank d = true) :
    .emptyDictionaryId ∈ violations p ∧ isValid p = false := by
  have hAny : p.dictionaryIds.any isBlank = true := by
    rw [List.any_eq_true]
    exact ⟨d, hd, hBlank⟩
  have hMem : .emptyDictionaryId ∈ violations p := by
    simp [violations, dictionaryViolations, hAny]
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

theorem reserved_speech_option_rejected (p : ProfileFacts) (k : String)
    (hk : k ∈ p.speechOptionKeys) (hReserved : k ∈ reservedSpeechOptionKeys) :
    .reservedSpeechOption ∈ violations p ∧ isValid p = false := by
  have hMem : .reservedSpeechOption ∈ violations p := by
    simp [violations]
    exact Or.inl ⟨k, hk, hReserved⟩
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

theorem multiple_violations_accumulated (p : ProfileFacts)
    (hLang : isBlank p.language = true)
    (hRate : p.sampleRate < minSampleRate)
    (hEcho : p.turn.echoGuardMillis > maxEchoGuardMillis) :
    .emptyLanguage ∈ violations p ∧
    .sampleRateOutOfRange ∈ violations p ∧
    .echoGuardMillisOutOfRange ∈ violations p := by
  simp [violations, turnViolations, hLang, hRate, hEcho]

end VoiceProfile
