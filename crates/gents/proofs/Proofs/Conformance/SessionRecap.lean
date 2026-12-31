import Proofs.Session.AgentSession
import Proofs.Conformance.Functions.Session
import Proofs.Conformance.Family

namespace Conformance.SessionRecap
open Lean AgentSession

private def states : List RequestState :=
  [.pending, .claimed, .processing, .completed, .failed, .superseded, .dead, .interrupted]

structure Input where
  state : RequestState
  doc : Nat
  request : Nat
  visibleReply : Bool
  previous : Option Nat
  deriving ToJson

structure Output where
  need : String
  recap : Option Nat
  deriving ToJson

def before (i : Input) : Observation :=
  { activity := 3
    preview := some "Question"
    latest := some ⟨1, 2, i.state⟩
    replyPreview := if i.visibleReply then some "Reply" else none
    recap := i.previous.map (⟨·⟩) }

def needName : RecapNeed → String
  | .needed => "needed"
  | .noVisibleReply => "no_visible_reply"
  | .superseded => "superseded"

/-- Whether a turn earns a recap, and what a recap written for it leaves on the session. -/
@[conformance_family]
def observation : Family Input Output where
  inputs :=
    states.flatMap fun state =>
      [1, 9].flatMap fun doc =>
        [2, 9].flatMap fun request =>
          [true, false].flatMap fun visibleReply =>
            [none, some 7].map fun previous => { state, doc, request, visibleReply, previous }
  model := fun i =>
    { need := needName (recapNeed (before i) i.doc i.request)
      recap := (observeRecap (before i) i.doc ⟨i.request⟩).recap.map (·.requestId) }

end Conformance.SessionRecap
