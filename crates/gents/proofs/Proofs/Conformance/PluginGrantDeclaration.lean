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

end Conformance.PluginGrantDeclaration
