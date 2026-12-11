import Proofs.Pack.SourceBuild
import Proofs.Conformance.Functions.Pack

/-! The hand-chosen families of the lens slice: the module shapes the ABI
inspector meets, and the documents a move preset runs over. -/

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

/-- A module with these sections that defines one memory of one page when it
exports a memory, one table of one element when it exports a table, and no
start function. -/
def shaped (imports : List Import) (exports : List Export) : Module :=
  let memories := if exports.any (·.kind == .memory) then 1 else 0
  let tables := if exports.any (·.kind == .table) then 1 else 0
  { imports, exports, memories, tables, start := false, initialPages := memories,
    initialElements := tables }

def forward : Module := shaped [next] [memory, alloc, transform]
def whole : Module := shaped [next] [memory, alloc, transform, inverse, setParam]
def wasi : Import := ⟨"wasi_snapshot_preview1", "fd_write", .function, [.i32, .i32, .i32, .i32],
  [.i32]⟩
def plain : Needs := ⟨false, false⟩

def cases : List Input :=
  [ { name := "forward_only", module := forward, needs := plain }
  , { name := "no_imports", module := shaped [] forward.exports, needs := plain }
  , { name := "whole_needs_both", module := whole, needs := ⟨true, true⟩ }
  , { name := "rust_cdylib_globals_ignored",
      module := shaped [next] (forward.exports ++
        [⟨"__heap_base", .global, [], []⟩, ⟨"__data_end", .global, [], []⟩]), needs := plain }
  , { name := "memory_at_the_cap",
      module := { forward with initialPages := maxInitialPages }, needs := plain }
  , { name := "table_at_the_cap",
      module := { forward with tables := 1, initialElements := maxInitialElements },
      needs := plain }
  , { name := "wasi_import", module := shaped [next, wasi] whole.exports, needs := plain }
  , { name := "next_wrong_signature",
      module := shaped [⟨"lens", "next", .function, [.i32], [.i32]⟩] whole.exports,
      needs := plain }
  , { name := "imported_memory",
      module := shaped [next, ⟨"env", "memory", .memory, [], []⟩] whole.exports, needs := plain }
  , { name := "next_imported_as_a_global",
      module := shaped [⟨"lens", "next", .global, [], []⟩] whole.exports, needs := plain }
  , { name := "foreign_import_before_start",
      module := { shaped [next, wasi] whole.exports with start := true }, needs := plain }
  , { name := "start_function", module := { forward with start := true }, needs := plain }
  , { name := "start_before_no_memory",
      module := { shaped [next] [alloc, transform] with start := true }, needs := plain }
  , { name := "two_memories", module := { forward with memories := 2 }, needs := plain }
  , { name := "two_tables",
      module := { forward with tables := 2, initialElements := 1 }, needs := plain }
  , { name := "memory_above_the_cap",
      module := { forward with initialPages := maxInitialPages + 1 }, needs := plain }
  , { name := "table_above_the_cap",
      module := { forward with tables := 1, initialElements := maxInitialElements + 1 },
      needs := plain }
  , { name := "no_memory", module := shaped [next] [alloc, transform], needs := plain }
  , { name := "memory_is_a_function",
      module := shaped [next] [⟨"memory", .function, [], []⟩, alloc, transform], needs := plain }
  , { name := "memory_exported_as_inverse",
      module := shaped [next] [memory, alloc, transform, ⟨"inverse", .memory, [], []⟩],
      needs := plain }
  , { name := "table_exported_as_set_param",
      module := shaped [next] [memory, alloc, transform, ⟨"set_param", .table, [], []⟩],
      needs := ⟨false, true⟩ }
  , { name := "no_alloc", module := shaped [next] [memory, transform], needs := plain }
  , { name := "no_transform", module := shaped [next] [memory, alloc], needs := plain }
  , { name := "alloc_i64",
      module := shaped [next] [memory, ⟨"alloc", .function, [.i64], [.i32]⟩, transform],
      needs := plain }
  , { name := "transform_returns_nothing",
      module := shaped [next] [memory, alloc, ⟨"transform", .function, [], []⟩], needs := plain }
  , { name := "transform_returns_a_reference",
      module := shaped [next] [memory, alloc, ⟨"transform", .function, [], [.externref]⟩],
      needs := plain }
  , { name := "unused_inverse_wrong_signature",
      module := shaped [next] [memory, alloc, transform, ⟨"inverse", .function, [.i32], [.i32]⟩],
      needs := plain }
  , { name := "inverse_needed_and_missing", module := forward, needs := ⟨true, false⟩ }
  , { name := "set_param_needed_and_missing", module := forward, needs := ⟨false, true⟩ }
  , { name := "both_needed_inverse_reported_first", module := forward, needs := ⟨true, true⟩ } ]

/-- `Pack.LensBuild.abiAdmitted` over module shapes the inspector meets: the
host's ABI, a foreign import of any kind, a start function, more than one
memory or table, an initial memory or table at and above its cap, a missing
export, a host name exported as another kind, a mistyped export, and each
need the workspace's spec adds. -/
@[conformance_family]
def admission : Family Input Abi where
  inputs := cases
  model := fun input => abiAdmitted input.module input.needs

theorem admission_cases :
    cases.map (fun input => abiAdmitted input.module input.needs) =
    [.admitted, .admitted, .admitted, .admitted, .admitted, .admitted, .foreignImport,
     .foreignImport, .foreignImport, .foreignImport, .foreignImport, .startFunction,
     .startFunction, .manyMemories, .manyTables, .largeMemory, .largeTable, .missingMemory,
     .wrongExportKind, .wrongExportKind, .wrongExportKind, .missingExport, .missingExport,
     .wrongSignature, .wrongSignature, .wrongSignature, .wrongSignature, .missingInverse,
     .missingSetParam, .missingInverse] := by native_decide

end Conformance.LensAbi

namespace Conformance.LensMove

open Pack.LensBuild

deriving instance Lean.ToJson for Move, Members

structure Input where
  move : Move
  inverse : Bool
  doc : Members
  deriving Lean.ToJson

def values : List (Option Nat) := [none, some 1, some 2]

/-- `Pack.LensBuild.moveRun` over every move, direction and document whose
source and destination are each absent or one of two distinct values. -/
@[conformance_family]
def runs : Family Input (Option Members) where
  inputs := [Move.rename, .copy].flatMap fun move => [false, true].flatMap fun inverse =>
    values.flatMap fun source => values.map fun destination =>
      { move, inverse, doc := ⟨source, destination⟩ }
  model := fun input => moveRun input.move input.inverse input.doc

end Conformance.LensMove
