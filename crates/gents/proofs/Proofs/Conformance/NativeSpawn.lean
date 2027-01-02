import Proofs.Session.NativeSpawn
import Proofs.Conformance.Family

/-! Generated native spawn cases: every platform and first/retry outcome pair,
with the attempted paths and caller result derived by `NativeSpawn.run`. -/

namespace Conformance.NativeSpawn
open Lean _root_.NativeSpawn

private def platformName : Platform → String
  | .macos => "macos"
  | .other => "other"

private def parsePlatform : String → Platform
  | "macos" => .macos
  | _ => .other

private def outcomeName : Outcome → String
  | .ok => "ok"
  | .err .badDescriptor => "ebadf"
  | .err .other => "other"

private def parseOutcome : String → Outcome
  | "ok" => .ok
  | "ebadf" => .err .badDescriptor
  | _ => .err .other

private def pathName : SpawnPath → String
  | .posixSpawn => "posix_spawn"
  | .forkExec => "fork_exec"

private def outcomes : List Outcome := [.ok, .err .badDescriptor, .err .other]

structure SpawnInput where
  platform : String
  first : String
  retry : String
  deriving ToJson

structure SpawnOutput where
  paths : List String
  result : String
  deriving ToJson

@[conformance_family]
def spawn : Conformance.Family SpawnInput SpawnOutput where
  inputs :=
    [Platform.macos, .other].flatMap fun platform =>
      outcomes.flatMap fun first =>
        outcomes.map fun retry =>
          {
            platform := platformName platform
            first := outcomeName first
            retry := outcomeName retry
          }
  model := fun i =>
    let (paths, result) := run (parsePlatform i.platform) (parseOutcome i.first) (parseOutcome i.retry)
    { paths := paths.map pathName, result := outcomeName result }

end Conformance.NativeSpawn
