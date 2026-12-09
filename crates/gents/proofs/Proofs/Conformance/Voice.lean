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
    , ⟨0, 0, false⟩ ]
  model := fun r => restPending r.spoken r.bound r.more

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
    , reply "YES" ]
  model := fun r => understand r.text r.yes r.no r.fillers

end Voice.Contracts
