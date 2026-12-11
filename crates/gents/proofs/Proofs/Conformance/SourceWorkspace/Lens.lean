import Proofs.Pack.SourceBuild
import Proofs.Conformance.Functions.Pack

/-! The hand-chosen family of the lens slice: the module shapes the ABI
inspector meets. -/

namespace Conformance.LensAbi

open Pack.LensBuild

deriving instance Lean.ToJson for ValType, ExternKind, Import, Export, Module, Needs, Abi

structure Input where
  name : String
  module : Module
  needs : Needs
  deriving Lean.ToJson

def memory : Export := ⟨"memory", .memory, [], []⟩
def alloc : Export := ⟨"alloc", .function, [.i32], [.i32]⟩
def transform : Export := ⟨"transform", .function, [], [.i32]⟩
def inverse : Export := ⟨"inverse", .function, [], [.i32]⟩
def setParam : Export := ⟨"set_param", .function, [.i32], [.i32]⟩
def next : Import := ⟨"lens", "next", .function, [], [.i32]⟩
def forward : Module := ⟨[next], [memory, alloc, transform]⟩
def whole : Module := ⟨[next], [memory, alloc, transform, inverse, setParam]⟩
def plain : Needs := ⟨false, false⟩

def cases : List Input :=
  [ { name := "forward_only", module := forward, needs := plain }
  , { name := "no_imports", module := ⟨[], forward.exports⟩, needs := plain }
  , { name := "whole_needs_both", module := whole, needs := ⟨true, true⟩ }
  , { name := "rust_cdylib_globals_ignored",
      module := ⟨[next], forward.exports ++
        [⟨"__heap_base", .global, [], []⟩, ⟨"__data_end", .global, [], []⟩]⟩, needs := plain }
  , { name := "wasi_import",
      module := ⟨[next, ⟨"wasi_snapshot_preview1", "fd_write", .function,
        [.i32, .i32, .i32, .i32], [.i32]⟩], whole.exports⟩, needs := plain }
  , { name := "next_wrong_signature",
      module := ⟨[⟨"lens", "next", .function, [.i32], [.i32]⟩], whole.exports⟩, needs := plain }
  , { name := "imported_memory",
      module := ⟨[next, ⟨"env", "memory", .memory, [], []⟩], whole.exports⟩, needs := plain }
  , { name := "next_imported_as_a_global",
      module := ⟨[⟨"lens", "next", .global, [], []⟩], whole.exports⟩, needs := plain }
  , { name := "no_memory", module := ⟨[next], [alloc, transform]⟩, needs := plain }
  , { name := "memory_is_a_function",
      module := ⟨[next], [⟨"memory", .function, [], []⟩, alloc, transform]⟩, needs := plain }
  , { name := "memory_exported_as_inverse",
      module := ⟨[next], [memory, alloc, transform, ⟨"inverse", .memory, [], []⟩]⟩,
      needs := plain }
  , { name := "table_exported_as_set_param",
      module := ⟨[next], [memory, alloc, transform, ⟨"set_param", .table, [], []⟩]⟩,
      needs := ⟨false, true⟩ }
  , { name := "no_alloc", module := ⟨[next], [memory, transform]⟩, needs := plain }
  , { name := "no_transform", module := ⟨[next], [memory, alloc]⟩, needs := plain }
  , { name := "alloc_i64",
      module := ⟨[next], [memory, ⟨"alloc", .function, [.i64], [.i32]⟩, transform]⟩,
      needs := plain }
  , { name := "transform_returns_nothing",
      module := ⟨[next], [memory, alloc, ⟨"transform", .function, [], []⟩]⟩, needs := plain }
  , { name := "transform_returns_a_reference",
      module := ⟨[next], [memory, alloc, ⟨"transform", .function, [], [.externref]⟩]⟩,
      needs := plain }
  , { name := "unused_inverse_wrong_signature",
      module := ⟨[next], [memory, alloc, transform, ⟨"inverse", .function, [.i32], [.i32]⟩]⟩,
      needs := plain }
  , { name := "inverse_needed_and_missing", module := forward, needs := ⟨true, false⟩ }
  , { name := "set_param_needed_and_missing", module := forward, needs := ⟨false, true⟩ }
  , { name := "both_needed_inverse_reported_first", module := forward, needs := ⟨true, true⟩ } ]

/-- `Pack.LensBuild.abiAdmitted` over module shapes the inspector meets: the
host's ABI, a foreign import of any kind, a missing export, a host name
exported as another kind, a mistyped export, and each need the workspace's
spec adds. -/
@[conformance_family]
def admission : Family Input Abi where
  inputs := cases
  model := fun input => abiAdmitted input.module input.needs

theorem admission_cases :
    cases.map (fun input => abiAdmitted input.module input.needs) =
    [.admitted, .admitted, .admitted, .admitted, .foreignImport, .foreignImport, .foreignImport,
     .foreignImport, .missingMemory, .wrongExportKind, .wrongExportKind, .wrongExportKind,
     .missingExport, .missingExport, .wrongSignature, .wrongSignature, .wrongSignature,
     .wrongSignature, .missingInverse, .missingSetParam, .missingInverse] := by native_decide

end Conformance.LensAbi
