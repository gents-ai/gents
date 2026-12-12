import Proofs.Clients.Voice
import Proofs.Conformance.Family

namespace Voice

deriving instance Lean.ToJson for Playback, Run, Pause, Ending, Phase, Event, Action, Transition, Answer

attribute [conformance_function] userSpeaks turnEnds step

end Voice

namespace Voice.Contracts

structure Reply where
  text : String
  yes : List String
  no : List String
  fillers : List String
  deriving Lean.ToJson

private def yes : List String :=
  ["yes", "yeah", "yep", "sure", "go ahead", "do it", "allow", "approve", "sounds good"]
private def no : List String := ["no", "nope", "don't", "do not", "not", "wait", "stop", "cancel"]
private def fillers : List String := ["okay", "ok", "please", "and", "um", "go", "it", "now", "thanks", "thank you"]

private def reply (text : String) : Reply := { text, yes, no, fillers }

private def jaYes : List String := ["はい", "いいよ", "お願い"]
private def jaNo : List String := ["いいえ", "だめ", "やめて"]
private def jaFillers : List String := ["うん", "お願いします"]
private def jaReply (text : String) : Reply :=
  { text, yes := jaYes, no := jaNo, fillers := jaFillers }

@[conformance_family]
def answers : Conformance.Family Reply Answer where
  inputs :=
    [ reply "Yes, go ahead."
    , reply "yeah sure, do it please"
    , reply "Okay, yes."
    , reply "Go ahead now. Thank you!"
    , reply "No, don't."
    , reply "Yes, but wait."
    , reply "Don’t do it."
    , reply "do not"
    , reply "Okay."
    , reply "Sure thing."
    , reply "I said yes"
    , reply "What's seven times"
    , reply ""
    , reply "  ...  "
    , reply "YES"
    , reply "¡Yes!"
    , jaReply "はい。"
    , jaReply "はい！"
    , jaReply "はい、お願いします。"
    , jaReply "いいえ。"
    , jaReply "いいえ！"
    , jaReply "はい…いいえ？"
    , jaReply "「はい」"
    , jaReply "はい\u3000お願いします．" ]
  model := fun r => understand r.text r.yes r.no r.fillers

@[conformance_family]
def endings : Conformance.Family String Ending where
  inputs :=
    (trailingWords.map fun word => s!"Check the logs {word}.") ++
    [ ""
    , "   "
    , "\u00a0\u2003"
    , "I'm going to."
    , "I’m going to."
    , "Yeah, maybe who can do that, or maybe..."
    , "Wait…"
    , "So I was thinking,"
    , "Hold on-"
    , "It took me a minute —"
    , "and the"
    , "Check the logs and."
    , "Still talking without punctuation"
    , "Yeah, let's time them both."
    , "What is two plus two?"
    , "Go for it!"
    , "I think so."
    , "  Done.  " ]
  model := endingOf

end Voice.Contracts
