import Proofs.Runtime.RuntimeReconcile.MetricsScrapeAccess
import Proofs.Conformance.Family

namespace Conformance.MetricsScrapeAccess

open Lean RuntimeReconcile.MetricsScrapeAccess

private def bindName : Bind → String
  | .loopback => "loopback"
  | .interface => "interface"
  | .unspecified => "unspecified"

private def parseBind : String → Bind
  | "loopback" => .loopback
  | "interface" => .interface
  | _ => .unspecified

private def decisionName : Decision → String
  | .misdirected => "misdirected"
  | .unauthorized => "unauthorized"
  | .metrics => "metrics"

structure BindInput where
  bind : String
  tokenConfigured : Bool
  deriving ToJson

@[conformance_family]
def binds : Conformance.Family BindInput Bool where
  inputs :=
    [Bind.loopback, .interface, .unspecified].flatMap fun bind =>
      [false, true].map fun tokenConfigured =>
        { bind := bindName bind, tokenConfigured }
  model := fun i => bindAllowed (parseBind i.bind) i.tokenConfigured

structure RequestInput where
  authorityMatches : Bool
  tokenConfigured : Bool
  tokenPresented : Bool
  deriving ToJson

@[conformance_family]
def requests : Conformance.Family RequestInput String where
  inputs :=
    [false, true].flatMap fun authorityMatches =>
      [false, true].flatMap fun tokenConfigured =>
        [false, true].map fun tokenPresented =>
          { authorityMatches, tokenConfigured, tokenPresented }
  model := fun i => decisionName (decide i.authorityMatches i.tokenConfigured i.tokenPresented)

end Conformance.MetricsScrapeAccess
