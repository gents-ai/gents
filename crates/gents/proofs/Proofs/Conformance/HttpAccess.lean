import Proofs.Runtime.RuntimeReconcile.HttpAccess
import Proofs.Conformance.Family

namespace Conformance.HttpAccess

open Lean RuntimeReconcile.HttpAccess

private def surfaceName : Surface → String
  | .bootstrap => "bootstrap"
  | .operator => "operator"
  | .snapshot => "snapshot"

private def parseSurface : String → Surface
  | "bootstrap" => .bootstrap
  | "operator" => .operator
  | _ => .snapshot

private def identityName : Identity → String
  | .anonymous => "anonymous"
  | .other => "other"
  | .operator => "operator"
  | .admin => "admin"

private def parseIdentity : String → Identity
  | "anonymous" => .anonymous
  | "other" => .other
  | "operator" => .operator
  | _ => .admin

private def decisionName : Decision → String
  | .misdirected => "misdirected"
  | .unauthorized => "unauthorized"
  | .forbidden => "forbidden"
  | .bootstrap => "bootstrap"
  | .operator => "operator"

structure AccessInput where
  authorityMatches : Bool
  surface : String
  identity : String
  deriving ToJson

@[conformance_family]
def decision : Conformance.Family AccessInput String where
  inputs :=
    [false, true].flatMap fun authorityMatches =>
      [Surface.bootstrap, .operator, .snapshot].flatMap fun surface =>
        [Identity.anonymous, .other, .operator, .admin].map fun identity =>
          {
            authorityMatches
            surface := surfaceName surface
            identity := identityName identity
          }
  model := fun i =>
    decisionName (decide i.authorityMatches (parseSurface i.surface) (parseIdentity i.identity))

@[conformance_family]
def readPrincipal : Conformance.Family AccessInput (Option String) where
  inputs :=
    [false, true].flatMap fun authorityMatches =>
      [Surface.bootstrap, .snapshot].flatMap fun surface =>
        [Identity.anonymous, .other, .operator, .admin].map fun identity =>
          {
            authorityMatches
            surface := surfaceName surface
            identity := identityName identity
          }
  model := fun i =>
    (readsAs i.authorityMatches (parseSurface i.surface) (parseIdentity i.identity)).map identityName

end Conformance.HttpAccess
