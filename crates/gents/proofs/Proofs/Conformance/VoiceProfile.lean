import Proofs.Documents.VoiceProfile
import Proofs.Conformance.Family

/-! Hand-chosen conformance family for `VoiceProfile.violations`: every rule,
both boundaries of every numeric range, URL external premises, dictionary ID
blanks and duplicates, and multi-violation accumulation. -/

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
  speechOptionKeys : List String
  pauseMillis : Nat
  quickPauseMillis : Nat
  echoGuardMillis : Nat
  dictionaryIds : List String
  deriving ToJson

/-- External premise (`url::Url::parse` with `http`/`https` scheme) evaluated
on the concrete URL strings exercised by this family. -/
private def fixtureUrlValid (url : String) : Bool :=
  url.startsWith "http://" || url.startsWith "https://"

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
    speechOptionKeys := i.speechOptionKeys
    turn :=
      { pauseMillis := i.pauseMillis
        quickPauseMillis := i.quickPauseMillis
        echoGuardMillis := i.echoGuardMillis }
    dictionaryIds := i.dictionaryIds }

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
    speechOptionKeys := ["stream", "instruct"]
    pauseMillis := defaultTurn.pauseMillis
    quickPauseMillis := defaultTurn.quickPauseMillis
    echoGuardMillis := defaultTurn.echoGuardMillis
    dictionaryIds := ["gents-voice", "fred-voice"] }

def validationCases : List ValidationInput :=
  [ base "valid_full"
  , { base "valid_boundary_low" with
      agentDid := none
      sampleRate := minSampleRate
      pauseMillis := minPauseMillis
      quickPauseMillis := minQuickPauseMillis
      echoGuardMillis := 0
      dictionaryIds := [] }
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
  , { base "valid_no_speech_options" with speechOptionKeys := [] }
  , { base "reserved_speech_option_model" with speechOptionKeys := ["stream", "model"] }
  , { base "reserved_speech_option_input" with speechOptionKeys := ["input"] }
  , { base "reserved_speech_option_voice" with speechOptionKeys := ["voice"] }
  , { base "reserved_speech_option_response_format" with speechOptionKeys := ["response_format"] }
  , { base "reserved_speech_options_reported_once" with speechOptionKeys := ["model", "voice"] }
  , { base "reserved_speech_option_is_case_sensitive" with speechOptionKeys := ["Model", " voice"] }
  , { base "pause_below_min" with pauseMillis := 199, quickPauseMillis := 150 }
  , { base "pause_above_max" with pauseMillis := 5001 }
  , { base "quick_pause_below_min" with quickPauseMillis := 99 }
  , { base "quick_pause_above_pause" with pauseMillis := 700, quickPauseMillis := 701 }
  , { base "echo_guard_above_max" with echoGuardMillis := 2001 }
  , { base "blank_dictionary_id" with dictionaryIds := ["gents-voice", " "] }
  , { base "unicode_whitespace_blank_dictionary_id" with dictionaryIds := ["gents-voice", "\u00a0"] }
  , { base "duplicate_dictionary_id_exact" with dictionaryIds := ["gents-voice", "gents-voice"] }
  , { base "duplicate_dictionary_id_whitespace" with dictionaryIds := ["gents-voice", "\u00a0gents-voice "] }
  , { base "blank_dictionary_ids_do_not_duplicate" with dictionaryIds := ["", " "] }
  , { base "multiple_violations_reported_together" with
      language := ""
      sampleRate := 123
      speechOptionKeys := ["response_format"]
      echoGuardMillis := 9000
      dictionaryIds := ["a", "a", ""] }
  ]

@[conformance_family]
def validation : Conformance.Family ValidationInput (List Violation) where
  inputs := validationCases
  model := fun i => violations (toFacts i)

end Conformance.VoiceProfile
