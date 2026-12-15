import Proofs.Clients.Voice
import Proofs.Conformance.Family

namespace Voice

deriving instance Lean.ToJson for Playback, Run, Pause, Ending, Phase, Event, Action, Transition,
  Answer, Ask, Outcome

attribute [conformance_function] userSpeaks turnEnds step answered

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

structure Rest where
  spoken : Nat
  bound : Nat
  more : Bool
  deriving Lean.ToJson

/-- A chunk offers the rest only with more to say and its bound reached. -/
@[conformance_family]
def rest : Conformance.Family Rest Bool where
  inputs :=
    [ ⟨0, 300, true⟩
    , ⟨0, 300, false⟩
    , ⟨299, 300, true⟩
    , ⟨300, 300, true⟩
    , ⟨301, 300, true⟩
    , ⟨2_000, 300, true⟩
    , ⟨300, 0, true⟩
    , ⟨0, 0, false⟩
    , ⟨0, 1, true⟩ ]
  model := fun r => restPending r.spoken r.bound r.more

structure Phrases where
  yes : List String
  no : List String
  rest : List String
  deriving Lean.ToJson

/-- A word in two lists is refused; distinct words and a shared filler are not. -/
@[conformance_family]
def phraseOverlaps : Conformance.Family Phrases Bool where
  inputs :=
    [ ⟨["yes"], ["no"], ["the rest"]⟩
    , ⟨["yes"], ["yes"], ["the rest"]⟩
    , ⟨["yes"], ["no"], ["yes"]⟩
    , ⟨["yes"], ["the rest"], ["the rest"]⟩
    , ⟨["Yes!", "go ahead"], ["yes"], []⟩
    , ⟨[], [], []⟩
    , ⟨["sounds good"], ["no"], ["more", "more"]⟩
    , ⟨["go on"], ["no"], ["go  on"]⟩
    , ⟨["..."], ["!!!"], []⟩
    , ⟨[""], [""], []⟩
    , ⟨["no problem"], ["no"], []⟩
    , ⟨["no"], ["no problem"], []⟩
    , ⟨["go ahead"], [], ["go ahead"]⟩
    , ⟨["why not"], ["not"], []⟩
    , ⟨["not"], ["why not"], []⟩
    , ⟨["no go ahead"], ["go"], []⟩ ]
  model := fun p => overlaps p.yes p.no p.rest

structure RestReply where
  text : String
  yes : List String
  no : List String
  fillers : List String
  rest : List String
  deriving Lean.ToJson

/-- A rest phrase asks for the kept sentences at the rest offer only, unless a
`no` phrase also appears. -/
@[conformance_family]
def askedRests : Conformance.Family RestReply Answer where
  inputs :=
    [ ⟨"the rest", yes, no, fillers, ["the rest", "go on", "continue"]⟩
    , ⟨"continue.", yes, no, fillers, ["the rest", "go on", "continue"]⟩
    , ⟨"read the rest please", yes, no, fillers, ["the rest", "go on", "continue"]⟩
    , ⟨"yes", yes, no, fillers, ["the rest", "go on", "continue"]⟩
    , ⟨"no", yes, no, fillers, ["the rest", "go on", "continue"]⟩
    , ⟨"", yes, no, fillers, ["the rest", "go on", "continue"]⟩
    , ⟨"what is two plus two", yes, no, fillers, ["the rest", "go on", "continue"]⟩
    , ⟨"Yes, the rest.", yes, no, fillers, ["the rest", "go on", "continue"]⟩
    , ⟨"go on", yes, no, fillers, ["go on"]⟩
    , ⟨"stop the rest", ["yes"], ["no", "stop"], [], ["rest"]⟩
    , ⟨"stop the rest", yes, no, fillers, ["the rest", "go on"]⟩ ]
  model := fun r => asked .rest r.text r.yes r.no r.fillers r.rest

/-- At an approval a rest phrase is no answer at all, so it asks the question
again instead of approving the call. -/
@[conformance_family]
def askedApprovals : Conformance.Family RestReply Answer where
  inputs :=
    [ ⟨"the rest", yes, no, fillers, ["the rest", "go on", "continue"]⟩
    , ⟨"go on", yes, no, fillers, ["the rest", "go on", "continue"]⟩
    , ⟨"continue", yes, no, fillers, ["the rest", "go on", "continue"]⟩
    , ⟨"yes", yes, no, fillers, ["the rest", "go on", "continue"]⟩
    , ⟨"no", yes, no, fillers, ["the rest", "go on", "continue"]⟩
    , ⟨"go on, do it", yes, no, fillers, ["the rest", "go on", "continue"]⟩
    , ⟨"", yes, no, fillers, ["the rest", "go on", "continue"]⟩
    , ⟨"Yes, the rest.", yes, no, fillers, ["the rest", "go on", "continue"]⟩
    , ⟨"go on", yes, no, fillers, []⟩
    , ⟨"sure", yes, no, fillers, []⟩ ]
  model := fun r => asked .approval r.text r.yes r.no r.fillers r.rest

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
