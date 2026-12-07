import Proofs.Pack.PluginGrantDeclaration
import Proofs.Conformance.Family

namespace Conformance.PluginGrantDeclaration

open Lean

deriving instance ToJson for Pack.PluginGrantDeclaration.NetKind

structure EntryInput where
  wildcard : Bool
  literal : Bool
  portVariable : Bool
  deriving ToJson

structure DeclarationInput where
  net : Pack.PluginGrantDeclaration.NetKind
  entries : List EntryInput
  httpTimeoutMs : Option Nat
  deriving ToJson

def entryShapes : List (List EntryInput) :=
  [ []
  , [{ wildcard := false, literal := false, portVariable := false }]
  , [{ wildcard := false, literal := true, portVariable := false }]
  , [{ wildcard := true, literal := false, portVariable := false }]
  , [{ wildcard := true, literal := true, portVariable := false }]
  , [{ wildcard := false, literal := false, portVariable := true }]
  , [{ wildcard := false, literal := true, portVariable := true }]
  , [{ wildcard := true, literal := false, portVariable := true }]
  , [{ wildcard := true, literal := true, portVariable := true }]
  , [ { wildcard := false, literal := false, portVariable := false }
    , { wildcard := true, literal := true, portVariable := false } ]
  , [ { wildcard := false, literal := true, portVariable := true }
    , { wildcard := true, literal := false, portVariable := true } ] ]

@[conformance_family]
def accepted : Family DeclarationInput Bool where
  inputs := [Pack.PluginGrantDeclaration.NetKind.noNet, .anyHost, .hosts, .rawTcp].flatMap
    fun net => entryShapes.flatMap fun entries =>
      [none, some 0, some 1, some 300].map fun timeout =>
        { net, entries, httpTimeoutMs := timeout }
  model := fun i => Pack.PluginGrantDeclaration.servable
    { net := i.net
      entries := i.entries.map (fun e =>
        (⟨e.wildcard, e.literal, e.portVariable⟩ : Pack.PluginGrantDeclaration.Entry))
      httpTimeoutMs := i.httpTimeoutMs }

inductive FsMode
  | none
  | readOnly
  | readWrite
  deriving ToJson

structure FsShape where
  mode : FsMode
  roots : List Nat
  deriving ToJson

private def toFsAccess (s : FsShape) : Pack.PluginGrantDeclaration.FsAccess :=
  match s.mode with
  | .none => .none
  | .readOnly => .readOnly s.roots
  | .readWrite => .readWrite s.roots

private def fromFsAccess : Pack.PluginGrantDeclaration.FsAccess → FsShape
  | .none => { mode := .none, roots := [] }
  | .readOnly roots => { mode := .readOnly, roots }
  | .readWrite roots => { mode := .readWrite, roots }

structure FsNarrowInput where
  declared : FsShape
  ceiling : FsShape
  deriving ToJson

structure FsNarrowOutput where
  narrowed : FsShape
  within : Bool
  declaredServable : Bool
  deriving ToJson

def fsShapes : List FsShape :=
  [ { mode := .none, roots := [] }
  , { mode := .readOnly, roots := [] }
  , { mode := .readOnly, roots := [0] }
  , { mode := .readOnly, roots := [1] }
  , { mode := .readOnly, roots := [0, 1] }
  , { mode := .readWrite, roots := [] }
  , { mode := .readWrite, roots := [0] }
  , { mode := .readWrite, roots := [1] }
  , { mode := .readWrite, roots := [0, 1] } ]

@[conformance_family]
def fsNarrowing : Family FsNarrowInput FsNarrowOutput where
  inputs := fsShapes.flatMap fun declared =>
    fsShapes.map fun ceiling => { declared, ceiling }
  model := fun i =>
    let d := toFsAccess i.declared
    let c := toFsAccess i.ceiling
    { narrowed := fromFsAccess (Pack.PluginGrantDeclaration.narrowFs d c)
      within := Pack.PluginGrantDeclaration.fsWithin d c
      declaredServable := Pack.PluginGrantDeclaration.fsServable d }

end Conformance.PluginGrantDeclaration
