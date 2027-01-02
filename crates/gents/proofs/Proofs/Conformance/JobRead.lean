import Proofs.ToolCalls.PluginJob.Adoption
import Proofs.Conformance.Family

namespace Conformance.JobRead

open Lean PluginJob

private def stateName : JobState → String
  | .running => "running"
  | .paused => "paused"
  | .awaitingUser => "awaiting_user"
  | .completed => "completed"
  | .failed => "failed"
  | .cancelled => "cancelled"
  | .timedOut => "timed_out"

structure SelectorInput where
  address : Option String
  rowDocId : Option String
  deriving ToJson

structure SelectorOutput where
  kind : String
  sessionId : Option String := none
  toolCallId : Option String := none
  rowDocId : Option String := none
  deriving ToJson

private def selectorOutput : Except ReadSelectorError ReadSelector → SelectorOutput
  | .ok (.address session tool) =>
      { kind := "address", sessionId := some session, toolCallId := some tool }
  | .ok (.row row) => { kind := "row", rowDocId := some row }
  | .error .invalidAddress => { kind := "invalid_address" }
  | .error .invalidSelector => { kind := "invalid_selector" }

@[conformance_family]
def selectors : Conformance.Family SelectorInput SelectorOutput where
  inputs :=
    ([none, some "", some "sess:call", some "sess:a:call", some "no-separator"] : List (Option String)).flatMap fun address =>
      ([none, some "", some "row-id"] : List (Option String)).map fun rowDocId =>
        { address, rowDocId }
  model := fun i => selectorOutput (selectRead i.address i.rowDocId)

structure FilterInput where
  states : Option (List String)
  deriving ToJson

private def parseState : String → JobState
  | "running" => .running
  | "paused" => .paused
  | "awaiting_user" => .awaitingUser
  | "completed" => .completed
  | "failed" => .failed
  | "cancelled" => .cancelled
  | _ => .timedOut

@[conformance_family]
def filters : Conformance.Family FilterInput (List String) where
  inputs :=
    ([none, some [], some [.paused], some [.running, .completed]] : List (Option (List JobState))).map fun states =>
      { states := states.map (List.map stateName) }
  model := fun i => (readStates (i.states.map (List.map parseState))).map stateName

end Conformance.JobRead
