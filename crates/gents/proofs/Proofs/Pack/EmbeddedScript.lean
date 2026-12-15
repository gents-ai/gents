/-! # Admission of a plugin that runs in the host's embedded script engine

A plugin artifact either carries a WASM module the Afterburner runner
executes, or names the host's embedded script engine as its runtime target
and carries a script bundle. A plugin is admitted only when every bound it
would run under is one its dispatch path enforces.

External premise: Afterburner's embedded script engine takes a call's
arguments, a fuel ceiling, a memory ceiling and a wall-clock budget, and
offers a script no filesystem, no environment and no WASM host import. So a
grant of either authority, or a declared host import, is one that engine
cannot hold the script to (`enforced`). -/

namespace Pack.EmbeddedScript

/-- The filesystem authority a plugin holds once its declaration is narrowed
to its caller's ceiling. A grant naming no root is `none`. -/
inductive FsGrant where
  | none
  | readOnly
  | readWrite
  deriving DecidableEq, Repr

/-- What a dispatch path can be asked to bound. -/
inductive Bound where
  | arguments
  | fuel
  | memory
  | wallClock
  | readOnlyFs
  | readWriteFs
  | environment
  deriving DecidableEq, Repr

/-- The bounds the embedded script engine enforces. -/
def enforced : Bound → Bool
  | .arguments | .fuel | .memory | .wallClock => true
  | .readOnlyFs | .readWriteFs | .environment => false

/-- The bounds a plugin's narrowed authority needs beyond the four every call
runs under. -/
def needed (fs : FsGrant) (env : Bool) : List Bound :=
  [.arguments, .fuel, .memory, .wallClock]
    ++ (match fs with
        | .none => []
        | .readOnly => [.readOnlyFs]
        | .readWrite => [.readWriteFs])
    ++ (if env then [.environment] else [])

/-- A plugin targeting the embedded script engine is admitted when it
declares no WASM host import, the engine enforces every bound its authority
needs, and its network grant is one the host's HTTP seam serves. -/
def admit (hostImports : Bool) (fs : FsGrant) (env netServable : Bool) : Bool :=
  !hostImports && (needed fs env).all enforced && netServable

/-- An admitted script holds no filesystem and no environment authority and
reaches the host through no import. -/
theorem admit_exact (hostImports : Bool) (fs : FsGrant) (env netServable : Bool) :
    admit hostImports fs env netServable = true ↔
      hostImports = false ∧ fs = .none ∧ env = false ∧ netServable = true := by
  cases hostImports <;> cases fs <;> cases env <;> cases netServable <;> decide

/-- No authority the engine cannot enforce is ever admitted, whatever else
the plugin declares. -/
theorem admitted_needs_only_enforced
    (hostImports : Bool) (fs : FsGrant) (env netServable : Bool)
    (admitted : admit hostImports fs env netServable = true) :
    ∀ bound ∈ needed fs env, enforced bound = true := by
  have all : (needed fs env).all enforced = true := by
    cases hostImports <;> cases fs <;> cases env <;> cases netServable <;>
      first | exact absurd admitted (by decide) | decide
  exact List.all_eq_true.mp all

end Pack.EmbeddedScript
