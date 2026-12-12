import Proofs.Documents.VoiceProfile
import Proofs.Conformance.Family

/-! Hand-chosen conformance family for `VoiceProfile.violations`: every rule,
both boundaries of every numeric range, URL and regex external premises,
`yes`/`no` shared-word overlap, and multi-violation accumulation. -/

namespace Conformance.VoiceProfile

open Lean _root_.VoiceProfile

deriving instance ToJson for Violation

structure ValidationInput where
  name : String
  voiceProfileId : String
  nodeDid : String
  agentDid : Option String
  language : String
  transcriptionUrl : String
  transcriptionModel : String
  speechUrl : String
  speechModel : String
  sampleRate : Nat
  pauseMillis : Nat
  quickPauseMillis : Nat
  echoGuardMillis : Nat
  sayApproval : String
  sayApprovalAgain : String
  sayApproved : String
  sayDenied : String
  sayNoAnswer : String
  yes : List String
  no : List String
  correctionPatterns : List String
  deriving ToJson

/-- External premise (`url::Url::parse` with `http`/`https` scheme) evaluated
on the concrete URL strings exercised by this family. -/
private def fixtureUrlValid (url : String) : Bool :=
  url.startsWith "http://" || url.startsWith "https://"

/-- External premise (`regex::RegexBuilder` case-insensitive compilation)
evaluated on the concrete pattern strings exercised by this family. -/
private def fixtureRegexValid (pattern : String) : Bool :=
  pattern != "(" && pattern != "[unclosed"

private def toFacts (i : ValidationInput) : ProfileFacts :=
  { voiceProfileId := i.voiceProfileId
    nodeDid := i.nodeDid
    agentDid := i.agentDid
    language := i.language
    transcriptionModel := i.transcriptionModel
    speechModel := i.speechModel
    transcriptionUrlValid := fixtureUrlValid i.transcriptionUrl
    speechUrlValid := fixtureUrlValid i.speechUrl
    sampleRate := i.sampleRate
    turn :=
      { pauseMillis := i.pauseMillis
        quickPauseMillis := i.quickPauseMillis
        echoGuardMillis := i.echoGuardMillis }
    say :=
      { approval := i.sayApproval
        approvalAgain := i.sayApprovalAgain
        approved := i.sayApproved
        denied := i.sayDenied
        noAnswer := i.sayNoAnswer }
    yes := i.yes
    no := i.no
    correctionPatternsValid := i.correctionPatterns.map fixtureRegexValid }

private def base (name : String) : ValidationInput :=
  { name := name
    voiceProfileId := "desk"
    nodeDid := "did:key:n"
    agentDid := some "did:key:agent"
    language := "en"
    transcriptionUrl := "http://127.0.0.1:8080/v1/audio/transcriptions"
    transcriptionModel := "whisper-1"
    speechUrl := "https://voice.example.com/v1/audio/speech"
    speechModel := "tts-1"
    sampleRate := 24000
    pauseMillis := defaultTurn.pauseMillis
    quickPauseMillis := defaultTurn.quickPauseMillis
    echoGuardMillis := defaultTurn.echoGuardMillis
    sayApproval := "The agent asks: {question}. Say yes or no."
    sayApprovalAgain := "Still waiting: {question}. Yes or no?"
    sayApproved := "Approved."
    sayDenied := "Denied."
    sayNoAnswer := "No answer, so I will not do it."
    yes := ["yes", "yeah"]
    no := ["no", "nope"]
    correctionPatterns := ["defra db"] }

def validationCases : List ValidationInput :=
  [ base "valid_full"
  , { base "valid_boundary_low" with
      agentDid := none
      sampleRate := minSampleRate
      pauseMillis := minPauseMillis
      quickPauseMillis := minQuickPauseMillis
      echoGuardMillis := 0
      correctionPatterns := [] }
  , { base "valid_boundary_high" with
      sampleRate := maxSampleRate
      pauseMillis := maxPauseMillis
      quickPauseMillis := maxPauseMillis
      echoGuardMillis := maxEchoGuardMillis }
  , { base "blank_voice_profile_id" with voiceProfileId := " " }
  , { base "empty_node_did" with nodeDid := "" }
  , { base "blank_agent_did" with agentDid := some "  " }
  , { base "blank_language" with language := " " }
  , { base "unicode_whitespace_language" with language := "\u00a0\u2003" }
  , { base "empty_transcription_model" with transcriptionModel := "" }
  , { base "blank_speech_model" with speechModel := " " }
  , { base "ftp_transcription_url" with transcriptionUrl := "ftp://h/v1/audio/transcriptions" }
  , { base "invalid_speech_url" with speechUrl := "not a url" }
  , { base "relative_transcription_url" with transcriptionUrl := "/v1/audio/transcriptions" }
  , { base "sample_rate_below_min" with sampleRate := 7999 }
  , { base "sample_rate_above_max" with sampleRate := 48001 }
  , { base "pause_below_min" with pauseMillis := 199, quickPauseMillis := 150 }
  , { base "pause_above_max" with pauseMillis := 5001 }
  , { base "quick_pause_below_min" with quickPauseMillis := 99 }
  , { base "quick_pause_above_pause" with pauseMillis := 700, quickPauseMillis := 701 }
  , { base "echo_guard_above_max" with echoGuardMillis := 2001 }
  , { base "approval_missing_question_slot" with sayApproval := "The agent asks a question." }
  , { base "blank_say_approval" with sayApproval := " " }
  , { base "blank_say_approval_again" with sayApprovalAgain := "" }
  , { base "blank_say_approved" with sayApproved := " " }
  , { base "blank_say_denied" with sayDenied := "" }
  , { base "blank_say_no_answer" with sayNoAnswer := " " }
  , { base "empty_yes_list" with yes := [] }
  , { base "blank_yes_word" with yes := ["yes", " "] }
  , { base "unicode_whitespace_blank_yes_word" with yes := ["yes", "\u00a0"] }
  , { base "empty_no_list" with no := [] }
  , { base "blank_no_word" with no := ["no", ""] }
  , { base "shared_yes_no_exact" with yes := ["yes"], no := ["yes"] }
  , { base "shared_yes_no_case_and_whitespace" with yes := ["Yes", "yeah"], no := ["no", " yes "] }
  , { base "shared_yes_no_unicode_whitespace" with yes := ["yes"], no := ["\u00a0yes\u00a0"] }
  , { base "blank_words_do_not_overlap" with yes := ["yes", ""], no := ["no", " "] }
  , { base "invalid_correction_pattern" with correctionPatterns := ["("] }
  , { base "multiple_invalid_correction_patterns" with
      correctionPatterns := ["(", "defra db", "[unclosed"] }
  , { base "multiple_violations_reported_together" with
      language := ""
      sampleRate := 123
      echoGuardMillis := 9000
      yes := ["yes"]
      no := ["yes"] }
  ]

@[conformance_family]
def validation : Conformance.Family ValidationInput (List Violation) where
  inputs := validationCases
  model := fun i => violations (toFacts i)

end Conformance.VoiceProfile
