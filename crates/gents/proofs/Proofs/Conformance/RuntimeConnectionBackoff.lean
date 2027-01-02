import Proofs.Clients.ClientShell.ObservationOrdering
import Proofs.Conformance.Family

/-! Executes the reconnect schedule: for each origin and event whether it
reconnects, and for each consecutive reconnect count and connected duration the
count a reconnect is scheduled with (`reconnectAttempt`) and its delay
(`reconnectDelayMs`), and the count a reconnect the user asked for starts from
(`retryNowCount`). -/
namespace Conformance.RuntimeConnectionBackoff
open Lean _root_.RuntimeConnectionObservation

private def eventName : Event → String
  | .sourceStarted => "sourceStarted"
  | .subscriptionsReady => "subscriptionsReady"
  | .snapshotSucceeded => "snapshotSucceeded"
  | .transportFailed => "transportFailed"
  | .refused => "refused"
  | .renewed => "renewed"
  | .endpointMissing => "endpointMissing"

private def parseEvent : String → Event
  | "sourceStarted" => .sourceStarted
  | "subscriptionsReady" => .subscriptionsReady
  | "snapshotSucceeded" => .snapshotSucceeded
  | "transportFailed" => .transportFailed
  | "refused" => .refused
  | "renewed" => .renewed
  | _ => .endpointMissing

private def originName : Origin → String
  | .source => "source"
  | .snapshot => "snapshot"

private def parseOrigin : String → Origin
  | "source" => .source
  | _ => .snapshot

structure ReconnectInput where
  origin : String
  event : String
  deriving ToJson

@[conformance_family]
def reconnectsCases : Conformance.Family ReconnectInput Bool where
  inputs :=
    let events : List Event := [.sourceStarted, .subscriptionsReady, .snapshotSucceeded,
      .transportFailed, .refused, .renewed, .endpointMissing]
    [Origin.source, .snapshot].flatMap fun origin =>
      events.map fun event => { origin := originName origin, event := eventName event }
  model := fun i => reconnects (parseOrigin i.origin) (parseEvent i.event)

structure ScheduleInput where
  attempts : Nat
  connectedMs : Option Nat
  deriving ToJson

structure ScheduleOutput where
  attempt : Nat
  delayMs : Nat
  deriving ToJson

@[conformance_family]
def scheduleCases : Conformance.Family ScheduleInput ScheduleOutput where
  inputs :=
    let counts : List Nat := [0, 1, 2, 3, 4, 5, 6, 7, 10, 11, 12, 31, 32, 63, 64, 100]
    let connected : List (Option Nat) :=
      [none, some 0, some 250, some 29999, some 30000, some 30001, some 600000]
    counts.flatMap fun attempts =>
      connected.map fun connectedMs => { attempts, connectedMs }
  model := fun i =>
    let attempt := reconnectAttempt i.attempts i.connectedMs
    { attempt, delayMs := reconnectDelayMs attempt }

structure ConstantsOutput where
  stableMs : Nat
  retryNowCount : Nat
  deriving ToJson

@[conformance_family]
def constants : Conformance.Family Bool ConstantsOutput where
  inputs := [true]
  model := fun _ => { stableMs := reconnectStableMs, retryNowCount := retryNowCount }

end Conformance.RuntimeConnectionBackoff
