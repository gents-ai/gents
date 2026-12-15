import Proofs.Documents.SourceWorkspace

/-!
# Building a source workspace

One build attempt compiles a snapshot of a workspace, checks what it built and
runs the workspace's cases against it. This module owns where each step runs,
what verdict the steps add up to, and the checks particular to a lens module
and a page bundle.

External premise: the build attempt's directory is private to it. When the
compile step ends the runtime seals its output: it renames the output out of
every root a child can write and only then hashes it, so a process of the
compiler's group that outlives the step changes nothing the hash covers. The
checks and the cases read the sealed bytes, the receipt names their hash, and
an install hands the same bytes to the target's owner. The interleaving of
two attempts, a late writer and two installers is
`tla/SourceWorkspaceInstall.tla`.
-/

namespace Pack.SourceBuild

open SourceWorkspace (Kind)

/-- What is built. A JS/TS plugin is compiled in process via `oxc` and
Afterburner's embedded QuickJS-in-WASM engine; a native plugin is compiled by a
host toolchain; a lens is a prebuilt preset or a WebAssembly module its author
supplies as text or binary; a page is bundled in process; a view has no code. -/
inductive Target where
  | pluginScript
  | pluginNative
  | lensPreset
  | lensModule
  | page
  | view
  deriving DecidableEq, Repr

def kindOf : Target → Kind
  | .pluginScript => .plugin
  | .pluginNative => .plugin
  | .lensPreset => .lens
  | .lensModule => .lens
  | .page => .page
  | .view => .view

/-- Normalizes a plugin workspace's declared language (ASCII whitespace trimmed
and lowercased) and maps it to its build target. JS/TS plugins compile in
process via `oxc` and Afterburner's embedded QuickJS-in-WASM engine; every
other language compiles through a host toolchain child. -/
def pluginTargetOf (language : String) : Target :=
  match language.trim.toLower with
  | "js" | "javascript" | "ts" | "typescript" => .pluginScript
  | _ => .pluginNative

theorem pluginTargetOf_is_always_plugin (language : String) :
    kindOf (pluginTargetOf language) = .plugin := by
  unfold pluginTargetOf
  split <;> rfl

inductive Step where
  | compile
  | checks
  | cases
  deriving DecidableEq, Repr

inductive Place where
  | runtime
  | hostCompilerChild
  deriving DecidableEq, Repr

/-- Whether building the target runs a program other than Gents on the host.
Native plugin languages (rust, go, c, cpp, python, ruby) are compiled by a host
toolchain through the plugin compiler. Decision: a language is admitted here
only together with the files its toolchain obeys in
`SourceWorkspace.obeyedNames`, so no authored file steers a host program.
JS/TS plugins are compiled in process via `oxc` into Afterburner's embedded
QuickJS-in-WASM engine, a lens module is assembled from WebAssembly text by
Gents in process, and pages are bundled in process, so no host program runs for
any of them. -/
def hostCompiler : Target → Bool
  | .pluginScript => false
  | .pluginNative => true
  | .lensPreset => false
  | .lensModule => false
  | .page => false
  | .view => false

/-- Where one build step runs. Decision: the sandboxed child exists only to
confine a host compiler. Checks and cases run in the runtime, on the stored
artifact, so the program that produced an artifact never reports on it and
the runtime computes the verdict itself; a case that needs a database or the
plugin executor reaches it through a trait the tool layer defines and the
root implements. -/
def place (target : Target) : Step → Place
  | .compile => if hostCompiler target then .hostCompilerChild else .runtime
  | .checks => .runtime
  | .cases => .runtime

/-- The pack authority grant gates running a host program, and nothing else. -/
def packAuthorityRequired (target : Target) : Bool :=
  decide (place target .compile = .hostCompilerChild)

theorem the_child_only_compiles (target : Target) (step : Step)
    (child : place target step = .hostCompilerChild) :
    step = .compile ∧ hostCompiler target = true := by
  cases target <;> cases step <;> simp_all [place, hostCompiler]

/-- The child never reports on what it built: no target runs a check or a
case outside the runtime. -/
theorem nothing_but_a_compile_leaves_the_runtime (target : Target) (step : Step)
    (reports : step ≠ .compile) : place target step = .runtime := by
  cases step <;> simp_all [place]

/-- Pack authority is needed exactly by the target a host program builds:
a native plugin. A JS/TS script plugin, a preset, a lens module, a page and a
view need none. -/
theorem pack_authority_is_needed_exactly_by_a_host_build (target : Target) :
    packAuthorityRequired target = true ↔ target = .pluginNative := by
  cases target <;> decide

/-- Whether a build of this kind must pass at least one case to be verified.
Decision: a plugin, a lens and a view carry behaviour only a case exercises.
A page's verdict is its bundle, lint, import allowlist and size; its
behaviour is evidenced in the browser preview, which a build cannot run. -/
def casesRequired : Kind → Bool
  | .plugin => true
  | .lens => true
  | .view => true
  | .page => false

/-- How one case ended. -/
inductive CaseOutcome where
  | passed
  | failed
  | errored
  | timedOut
  deriving DecidableEq, Repr

inductive CaseSummary where
  | none
  | allPassed
  | someFailed
  | restricted
  deriving DecidableEq, Repr

/-- What the cases of one run add up to. `outcomes` holds one entry per case
that ran; `singleCaseOnly` is `options.case`, a run restricted to one named
case.

Decision: only `passed` passes, so a case that errored or timed out fails the
build as a failed one does. A restricted run that met no failure is `restricted`
whatever it ran, because the cases it skipped are unknown. No case at all is
`none`, never `allPassed`: "every case passed" over an empty run is true and
says nothing. -/
def caseSummary (outcomes : List CaseOutcome) (singleCaseOnly : Bool) : CaseSummary :=
  if outcomes.any (· != .passed) then .someFailed
  else if singleCaseOnly then .restricted
  else if outcomes.isEmpty then .none
  else .allPassed

theorem all_passed_iff (outcomes : List CaseOutcome) (singleCaseOnly : Bool) :
    caseSummary outcomes singleCaseOnly = .allPassed ↔
      singleCaseOnly = false ∧ outcomes ≠ [] ∧ ∀ outcome ∈ outcomes, outcome = .passed := by
  unfold caseSummary
  by_cases failed : outcomes.any (· != .passed) = true
  · simp only [failed, ↓reduceIte, reduceCtorEq, false_iff, not_and]
    intro _ _ every
    obtain ⟨outcome, member, differs⟩ := List.any_eq_true.mp failed
    simp [every outcome member] at differs
  · have notFailed : outcomes.any (· != .passed) = false := by simpa using failed
    have every : ∀ outcome ∈ outcomes, outcome = .passed := by
      intro outcome member
      by_contra differs
      exact failed (List.any_eq_true.mpr ⟨outcome, member, by simpa using differs⟩)
    simp only [notFailed, Bool.false_eq_true, ↓reduceIte]
    cases singleCaseOnly <;> cases outcomes <;> simp_all
    assumption

theorem an_empty_run_is_no_cases : caseSummary [] false = .none := rfl

/-- A case that did not pass fails the run, whether it failed, errored or
timed out, and whether or not the run was restricted. -/
theorem a_case_that_did_not_pass_fails_the_run (outcomes : List CaseOutcome)
    (singleCaseOnly : Bool) (outcome : CaseOutcome) (member : outcome ∈ outcomes)
    (differs : outcome ≠ .passed) : caseSummary outcomes singleCaseOnly = .someFailed := by
  have failed : outcomes.any (· != .passed) = true :=
    List.any_eq_true.mpr ⟨outcome, member, by simpa using differs⟩
  simp [caseSummary, failed]

/-- One row of a receipt's `checks`. An advisory row is reported and decides
nothing. -/
structure Check where
  advisory : Bool
  passed : Bool
  deriving DecidableEq, Repr

/-- Decision: a build passes its checks when every row that is not advisory
passed. A missing data grant is the advisory row of a plugin. -/
def checksOk (checks : List Check) : Bool :=
  checks.all fun check => check.advisory || check.passed

theorem a_failed_required_check_fails_the_build (checks : List Check) (check : Check)
    (member : check ∈ checks) (required : check.advisory = false) (failed : check.passed = false) :
    checksOk checks = false := by
  simp only [checksOk, List.all_eq_false]
  exact ⟨check, member, by simp [required, failed]⟩

theorem an_advisory_check_decides_nothing (checks : List Check) (passed : Bool) :
    checksOk (⟨true, passed⟩ :: checks) = checksOk checks := by
  simp [checksOk]

inductive Verdict where
  | compileFailed
  | checksFailed
  | noCases
  | casesFailed
  | restricted
  | verified
  deriving DecidableEq, Repr

/-- The verdict of one build attempt, computed by the runtime from what it
observed. A target with no compile step counts as compiled. Decision: a run
restricted to one case is `restricted`, which no install admits, so reading one
case's output never produces an installable build. -/
def verdict (compiled checksOk casesRequired : Bool) (cases : CaseSummary) : Verdict :=
  if !compiled then .compileFailed
  else if !checksOk then .checksFailed
  else match cases with
    | .someFailed => .casesFailed
    | .restricted => .restricted
    | .allPassed => .verified
    | .none => if casesRequired then .noCases else .verified

theorem verified_iff (compiled checksOk casesRequired : Bool) (cases : CaseSummary) :
    verdict compiled checksOk casesRequired cases = .verified ↔
      compiled = true ∧ checksOk = true ∧
        (cases = .allPassed ∨ (cases = .none ∧ casesRequired = false)) := by
  cases compiled <;> cases checksOk <;> cases casesRequired <;> cases cases <;> decide

theorem a_failed_case_is_never_verified (compiled checksOk casesRequired : Bool) :
    verdict compiled checksOk casesRequired .someFailed ≠ .verified := by
  cases compiled <;> cases checksOk <;> cases casesRequired <;> decide

theorem required_cases_cannot_be_absent (compiled checksOk : Bool) :
    verdict compiled checksOk true .none ≠ .verified := by
  cases compiled <;> cases checksOk <;> decide

/-- Only a page is verified without a case, and only when it compiled and
passed its checks. -/
theorem only_a_page_is_verified_without_a_case (kind : Kind) (compiled checksOk : Bool) :
    verdict compiled checksOk (casesRequired kind) .none = .verified ↔
      kind = .page ∧ compiled = true ∧ checksOk = true := by
  cases kind <;> cases compiled <;> cases checksOk <;> decide

/-- A run restricted to one case is never verified, whatever it compiled,
checked and ran. -/
theorem a_single_case_run_is_never_verified (compiled casesRequired : Bool) (checks : List Check)
    (outcomes : List CaseOutcome) :
    verdict compiled (checksOk checks) casesRequired (caseSummary outcomes true) ≠ .verified := by
  intro verified
  rcases ((verified_iff ..).mp verified).2.2 with all | ⟨none, _⟩
  · simpa using ((all_passed_iff outcomes true).mp all).1
  · unfold caseSummary at none
    split at none <;> simp at none

/-- The whole rule, from what the runtime observed: a build is verified
exactly when it compiled, every required check passed, the run was not
restricted, every case that ran passed, and a case ran or the kind requires
none. -/
theorem verified_from_what_ran_iff (kind : Kind) (compiled singleCaseOnly : Bool)
    (checks : List Check) (outcomes : List CaseOutcome) :
    verdict compiled (checksOk checks) (casesRequired kind)
        (caseSummary outcomes singleCaseOnly) = .verified ↔
      compiled = true ∧ checksOk checks = true ∧ singleCaseOnly = false ∧
        (∀ outcome ∈ outcomes, outcome = .passed) ∧ (outcomes ≠ [] ∨ kind = .page) := by
  rw [verified_iff]
  constructor
  · rintro ⟨isCompiled, checked, all | ⟨none, notRequired⟩⟩
    · obtain ⟨whole, nonempty, every⟩ := (all_passed_iff outcomes singleCaseOnly).mp all
      exact ⟨isCompiled, checked, whole, every, Or.inl nonempty⟩
    · have page : kind = .page := by cases kind <;> simp_all [casesRequired]
      unfold caseSummary at none
      split at none
      · simp at none
      split at none
      · simp at none
      split at none
      · next notFailed notSingle empty =>
        have isEmpty : outcomes = [] := by simpa using empty
        subst isEmpty
        exact ⟨isCompiled, checked, by simpa using notSingle, by simp, Or.inr page⟩
      · simp at none
  · rintro ⟨isCompiled, checked, whole, every, nonempty | page⟩
    · exact ⟨isCompiled, checked,
        Or.inl ((all_passed_iff outcomes singleCaseOnly).mpr ⟨whole, nonempty, every⟩)⟩
    · by_cases empty : outcomes = []
      · subst empty
        subst whole
        exact ⟨isCompiled, checked, Or.inr ⟨rfl, by simp [page, casesRequired]⟩⟩
      · exact ⟨isCompiled, checked,
          Or.inl ((all_passed_iff outcomes singleCaseOnly).mpr ⟨whole, empty, every⟩)⟩

end Pack.SourceBuild

namespace Pack.LensBuild

/-- The lens presets Gents ships: its own modules, prebuilt and pinned by
digest. -/
inductive Preset where
  | copy
  | setDefault
  | rename
  | remove
  | filter
  deriving DecidableEq, Repr

inductive Use where
  | migration
  | view
  deriving DecidableEq, Repr

/-- External premise (defradb.rs schema migration): a migration maps each
document to exactly one document. Decision: `filter` drops documents, so it
serves a view and never a migration; every other preset maps one document to
one. -/
def presetAdmitsUse : Preset → Use → Bool
  | .filter, .migration => false
  | _, _ => true

theorem every_preset_serves_a_view (preset : Preset) : presetAdmitsUse preset .view = true := by
  cases preset <;> rfl

theorem only_filter_is_refused_for_a_migration (preset : Preset) :
    presetAdmitsUse preset .migration = false ↔ preset = .filter := by
  cases preset <;> decide

inductive ValType where
  | i32
  | i64
  | f32
  | f64
  | v128
  | funcref
  | externref
  deriving DecidableEq, Repr

/-- What a module imports or exports under a name. -/
inductive ExternKind where
  | function
  | memory
  | global
  | table
  deriving DecidableEq, Repr

/-- One import. `params` and `results` are the signature of a function and
empty for any other kind. -/
structure Import where
  module : String
  name : String
  kind : ExternKind
  params : List ValType
  results : List ValType
  deriving DecidableEq, Repr

/-- One export, read as `Import` is. -/
structure Export where
  name : String
  kind : ExternKind
  params : List ValType
  results : List ValType
  deriving DecidableEq, Repr

/-- What the inspector reads from a module: its import and export sections,
how many memories and tables it defines, whether it names a start function,
and the largest initial size among its defined memories (in 64 KiB pages)
and tables (in elements), each zero when it defines none.
External premise (the WebAssembly binary format): export names are unique
within a module, so a name has at most one export. -/
structure Module where
  imports : List Import
  exports : List Export
  memories : Nat
  tables : Nat
  start : Bool
  initialPages : Nat
  initialElements : Nat
  deriving DecidableEq, Repr

/-- The largest initial memory a module may define, in 64 KiB pages: 16 MiB.
External premise (defradb.rs lens sandbox): the restrictive sandbox bounds
each instance's memory at 64 MiB while it runs, and instantiation reserves
the initial memory before the first document. Decision: a module whose
initial memory alone would take a quarter of that limit is refused at build,
so the room a lens grows into is the documents', not its declaration's. -/
def maxInitialPages : Nat := 256

/-- The largest initial table a module may define, in elements.
External premise (defradb.rs lens sandbox, wasmtime `StoreLimits`): the
pinned limiter bounds memory and the count of tables, not their elements, so
neither instantiation nor `table.grow` is bounded by the host. Decision: the
build refuses an initial table above this, which a lens's indirect calls
never need; bounding growth is the host's. -/
def maxInitialElements : Nat := 10000

/-- What the workspace's `spec` and cases ask of the module: `inverse` when the
spec sets it or a case round-trips, `set_param` when the spec has arguments. -/
structure Needs where
  inverse : Bool
  setParam : Bool
  deriving DecidableEq, Repr

inductive Abi where
  | admitted
  | foreignImport
  | startFunction
  | manyMemories
  | manyTables
  | largeMemory
  | largeTable
  | missingMemory
  | missingExport
  | wrongExportKind
  | wrongSignature
  | missingInverse
  | missingSetParam
  deriving DecidableEq, Repr

def lensNext (item : Import) : Bool :=
  item.module == "lens" && item.name == "next" && item.kind == .function &&
    item.params == [] && item.results == [.i32]

inductive Found where
  | missing
  | wrongKind
  | wrongSignature
  | ok
  deriving DecidableEq, Repr

/-- What the module exports under `name`, against the kind and signature the
host expects there. An export of another kind is `wrongKind`, never
`missing`: the name is taken. -/
def find (module : Module) (name : String) (kind : ExternKind) (params results : List ValType) :
    Found :=
  match module.exports.find? fun item => item.name == name with
  | none => .missing
  | some item =>
    if item.kind != kind then .wrongKind
    else if item.params == params && item.results == results then .ok
    else .wrongSignature

def memory (module : Module) : Found := find module "memory" .memory [] []
def alloc (module : Module) : Found := find module "alloc" .function [.i32] [.i32]
def transform (module : Module) : Found := find module "transform" .function [] [.i32]
def inverse (module : Module) : Found := find module "inverse" .function [] [.i32]
def setParam (module : Module) : Found := find module "set_param" .function [.i32] [.i32]

/-- The five names the host reads, as this module exports them. -/
def hostExports (module : Module) : List Found :=
  [memory module, alloc module, transform module, inverse module, setParam module]

/-- What the module holds before the host reads a document.

External premise (WebAssembly, the wasmtime instance the host makes per
call): a start function runs at instantiation, before the host reads a
document, and instantiation reserves every defined memory and table at its
initial size.

Decision: a start function, more than one memory or table, and an initial
memory or table above `maxInitialPages` or `maxInitialElements` are refused,
in that order, so what one instance holds before its first document is
bounded at build. -/
def shapeAdmitted (module : Module) : Abi :=
  if module.start then .startFunction
  else if 1 < module.memories then .manyMemories
  else if 1 < module.tables then .manyTables
  else if maxInitialPages < module.initialPages then .largeMemory
  else if maxInitialElements < module.initialElements then .largeTable
  else .admitted

/-- Whether the module exports what the host calls.

External premise (defradb.rs lens host): the host reads the exported
`memory`, and calls `alloc: (i32) -> i32`, `transform: () -> i32`,
`inverse: () -> i32` when a migration runs backwards, and
`set_param: (i32) -> i32` when the lens has arguments.

Decision: an export under one of the host's five names is refused when it is
of another kind or another signature, even when this workspace would not call
it: a memory exported as `inverse` is a mistake, not an absent inverse.
Exports under any other name (a `__heap_base` global) are ignored. The
refusals are ordered: a host name of the wrong kind, a missing memory or
required function, a wrong signature, then what this workspace needs. -/
def exportsAdmitted (module : Module) (needs : Needs) : Abi :=
  if (hostExports module).contains .wrongKind then .wrongExportKind
  else if memory module != .ok then .missingMemory
  else if alloc module == .missing || transform module == .missing then .missingExport
  else if (hostExports module).contains .wrongSignature then .wrongSignature
  else if needs.inverse && inverse module != .ok then .missingInverse
  else if needs.setParam && setParam module != .ok then .missingSetParam
  else .admitted

/-- Whether DefraDB's lens host can run the module.

External premise (defradb.rs lens host): the host supplies one import, the
function `lens.next: () -> i32`.

Decision: any other import, of any kind, is refused, so a module that expects
WASI, a host function or an imported memory is refused at build and not at
the first document. The refusals are ordered: imports, then the module's
structure (`shapeAdmitted`), then its exports (`exportsAdmitted`). -/
def abiAdmitted (module : Module) (needs : Needs) : Abi :=
  if !module.imports.all lensNext then .foreignImport
  else if shapeAdmitted module != .admitted then shapeAdmitted module
  else exportsAdmitted module needs

private theorem admitted_parts (module : Module) (needs : Needs)
    (admitted : abiAdmitted module needs = .admitted) :
    module.imports.all lensNext = true ∧ shapeAdmitted module = .admitted ∧
      exportsAdmitted module needs = .admitted := by
  unfold abiAdmitted at admitted
  by_cases foreign : module.imports.all lensNext = true
  · by_cases shaped : shapeAdmitted module = .admitted
    · simp [foreign, shaped] at admitted
      exact ⟨foreign, shaped, admitted⟩
    · simp [foreign, shaped] at admitted
  · simp [foreign] at admitted

theorem a_foreign_import_is_refused (module : Module) (needs : Needs)
    (foreign : module.imports.all lensNext = false) :
    abiAdmitted module needs = .foreignImport := by
  simp [abiAdmitted, foreign]

/-- A name the module exports is never read as absent. -/
theorem an_exported_name_is_never_missing (module : Module) (item : Export)
    (kind : ExternKind) (params results : List ValType) (member : item ∈ module.exports) :
    find module item.name kind params results ≠ .missing := by
  unfold find
  split
  · next absent =>
    have differs := List.find?_eq_none.mp absent item member
    simp at differs
  · split_ifs <;> simp

private theorem found_or_absent (found : Found) (kind : found ≠ .wrongKind)
    (signature : found ≠ .wrongSignature) : found = .ok ∨ found = .missing := by
  cases found <;> simp_all

/-- What an admitted module holds before its first document is bounded: no
start function, at most one memory and one table, each within its cap. -/
theorem an_admitted_module_is_bounded (module : Module) (needs : Needs)
    (admitted : abiAdmitted module needs = .admitted) :
    module.start = false ∧ module.memories ≤ 1 ∧ module.tables ≤ 1 ∧
      module.initialPages ≤ maxInitialPages ∧ module.initialElements ≤ maxInitialElements := by
  have shaped := (admitted_parts module needs admitted).2.1
  unfold shapeAdmitted at shaped
  split_ifs at shaped with started memories tables pages elements
  exact ⟨by simpa using started, Nat.not_lt.mp memories, Nat.not_lt.mp tables,
    Nat.not_lt.mp pages, Nat.not_lt.mp elements⟩

theorem an_admitted_module_meets_the_host (module : Module) (needs : Needs)
    (admitted : abiAdmitted module needs = .admitted) :
    module.imports.all lensNext = true ∧ memory module = .ok ∧ alloc module = .ok ∧
      transform module = .ok ∧
      (inverse module = .ok ∨ inverse module = .missing) ∧
      (setParam module = .ok ∨ setParam module = .missing) ∧
      (needs.inverse = true → inverse module = .ok) ∧
      (needs.setParam = true → setParam module = .ok) := by
  obtain ⟨foreign, -, exported⟩ := admitted_parts module needs admitted
  unfold exportsAdmitted at exported
  split_ifs at exported with mistyped noMemory missing mismatched noInverse noSetParam
  have kinds : ∀ found ∈ hostExports module, found ≠ .wrongKind := fun found member wrong =>
    mistyped (by simpa [wrong] using member)
  have signatures : ∀ found ∈ hostExports module, found ≠ .wrongSignature :=
    fun found member wrong => mismatched (by simpa [wrong] using member)
  have either : ∀ found ∈ hostExports module, found = .ok ∨ found = .missing :=
    fun found member => found_or_absent found (kinds found member) (signatures found member)
  have allocFound := either (alloc module) (by simp [hostExports])
  have transformFound := either (transform module) (by simp [hostExports])
  have inverseFound := either (inverse module) (by simp [hostExports])
  have setParamFound := either (setParam module) (by simp [hostExports])
  simp only [Bool.or_eq_true, beq_iff_eq, not_or] at missing
  refine ⟨foreign, by simpa using noMemory, allocFound.resolve_right missing.1,
    transformFound.resolve_right missing.2, inverseFound, setParamFound, fun needed => ?_,
    fun needed => ?_⟩
  · simpa [needed] using noInverse
  · simpa [needed] using noSetParam

/-- The refusal the review found missing: a host name exported as another
kind is refused whether or not this workspace needs it. -/
theorem a_host_name_of_another_kind_is_refused (module : Module) (needs : Needs)
    (imports : module.imports.all lensNext = true) (shaped : shapeAdmitted module = .admitted)
    (mistyped : .wrongKind ∈ hostExports module) :
    abiAdmitted module needs = .wrongExportKind := by
  simp [abiAdmitted, exportsAdmitted, imports, shaped, mistyped]

/-- A start function is refused before anything about the exports: it would
run at instantiation, before the host reads a document. -/
theorem a_start_function_is_refused (module : Module) (needs : Needs)
    (imports : module.imports.all lensNext = true) (started : module.start = true) :
    abiAdmitted module needs = .startFunction := by
  simp [abiAdmitted, shapeAdmitted, imports, started]

/-- A migration case is admitted when every input document, run alone,
produced exactly one output document that kept its concrete `_docID`.

External premise (defradb.rs schema migration): DefraDB runs a migration over
one document at a time, each call a fresh instance, and keys the output by
the input's `_docID`. Decision: so a migration case runs each input document
as a stream of its own; `sameCount` is that every such run yielded exactly
one document, and `sameDocIds` that each kept the `_docID` it was given. An
input with no `_docID` is given a distinct concrete one, which the output
must carry back unchanged; a missing, changed or null `_docID` is not kept. -/
def migrationCaseAdmitted (sameCount sameDocIds : Bool) : Bool := sameCount && sameDocIds

/-- How one lens case ended. Decision: a case of a lens built for a migration
fails when any document, run alone as DefraDB runs it, was dropped, doubled
or re-keyed, even when the outputs are what the case expects; a view runs
the case's documents as one stream and only its output is compared. -/
def caseOutcome (use : Use) (matchesExpected sameCount sameDocIds : Bool) :
    Pack.SourceBuild.CaseOutcome :=
  if !matchesExpected then .failed
  else if use == .migration && !migrationCaseAdmitted sameCount sameDocIds then .failed
  else .passed

theorem a_migration_case_keeps_every_document (matchesExpected sameCount sameDocIds : Bool) :
    caseOutcome .migration matchesExpected sameCount sameDocIds = .passed ↔
      matchesExpected = true ∧ sameCount = true ∧ sameDocIds = true := by
  cases matchesExpected <;> cases sameCount <;> cases sameDocIds <;> decide

theorem a_view_case_only_matches (matchesExpected sameCount sameDocIds : Bool) :
    caseOutcome .view matchesExpected sameCount sameDocIds = .passed ↔ matchesExpected = true := by
  cases matchesExpected <;> cases sameCount <;> cases sameDocIds <;> decide

/-- The presets that move a member: `rename` writes the source member under the
destination key and drops the source, `copy` writes it there and keeps it. -/
inductive Move where
  | rename
  | copy
  deriving DecidableEq, Repr

/-- The two members of one document a move reads, by value; every other
member passes through as it is. -/
structure Members where
  source : Option Nat
  destination : Option Nat
  deriving DecidableEq, Repr

/-- A move run forward over one document: `none` is the lens refusing it (the
module traps), `some` the document it yields.

Decision: a document that already has the destination is refused, because
writing over that member loses a value no inverse gives back; a document
without the source passes unchanged. -/
def moveForward (move : Move) (doc : Members) : Option Members :=
  if doc.destination.isSome then none
  else match move, doc.source with
    | _, none => some doc
    | .rename, some value => some ⟨none, some value⟩
    | .copy, some value => some ⟨some value, some value⟩

/-- A move's inverse over one document. Decision: rename's inverse renames
back and refuses a document that already has the source, for the reason
forward refuses one with the destination; copy's inverse removes the
destination. -/
def moveInverse (move : Move) (doc : Members) : Option Members :=
  match move with
  | .rename => if doc.source.isSome then none else some ⟨doc.destination, none⟩
  | .copy => some ⟨doc.source, none⟩

/-- A move preset's module over one document, forward or inverse. -/
def moveRun (move : Move) (inverse : Bool) (doc : Members) : Option Members :=
  if inverse then moveInverse move doc else moveForward move doc

/-- The inverse each move ships is genuine: it gives back every document
forward does not refuse. -/
theorem a_move_round_trips (move : Move) (doc after : Members)
    (moved : moveForward move doc = some after) : moveInverse move after = some doc := by
  obtain ⟨source, destination⟩ := doc
  cases destination with
  | some _ => simp [moveForward] at moved
  | none =>
    cases move <;> cases source <;> simp [moveForward] at moved <;> subst moved <;>
      simp [moveInverse]

/-- Forward never drops a destination member: a document that has one is
refused, not overwritten. -/
theorem a_move_never_drops_a_destination (move : Move) (doc : Members)
    (present : doc.destination.isSome = true) : moveForward move doc = none := by
  simp [moveForward, present]

/-- Forward never loses the source's value: what it yields carries it under
the destination, or is the document unchanged when there is no source. -/
theorem a_move_keeps_the_source_value (move : Move) (doc after : Members)
    (moved : moveForward move doc = some after) :
    after.destination = doc.source ∧ (move = .copy → after.source = doc.source) := by
  obtain ⟨source, destination⟩ := doc
  cases destination with
  | some _ => simp [moveForward] at moved
  | none =>
    cases move <;> cases source <;> simp [moveForward] at moved <;> subst moved <;> simp

/-- The required check rows of a lens build: the ABI, and for a preset that it
serves the use its `spec` names. Rust source has no preset to refuse. -/
def checks (abi : Abi) (preset : Option Preset) (use : Use) : List Pack.SourceBuild.Check :=
  [⟨false, decide (abi = .admitted)⟩,
    ⟨false, match preset with
      | none => true
      | some preset => presetAdmitsUse preset use⟩]

/-- A `filter` preset is never verified for a migration, whatever its cases
did; a module the host cannot run is never verified. -/
theorem a_lens_is_verified_only_when_the_host_runs_it_for_its_use (abi : Abi)
    (preset : Option Preset) (use : Use) (compiled casesRequired : Bool)
    (summary : Pack.SourceBuild.CaseSummary)
    (verified : Pack.SourceBuild.verdict compiled
      (Pack.SourceBuild.checksOk (checks abi preset use)) casesRequired summary = .verified) :
    abi = .admitted ∧ ∀ named, preset = some named → presetAdmitsUse named use = true := by
  have passed := ((Pack.SourceBuild.verified_iff ..).mp verified).2.1
  simp only [Pack.SourceBuild.checksOk, checks, List.all_cons, List.all_nil, Bool.false_or,
    Bool.and_true, Bool.and_eq_true, decide_eq_true_eq] at passed
  refine ⟨passed.1, fun named isPreset => ?_⟩
  subst isPreset
  exact passed.2

end Pack.LensBuild

namespace Pack.PageBuild

inductive Bundle where
  | admitted
  | emptyModule
  | moduleTooLarge
  | cssTooLarge
  | foreignImport
  | lintFailed
  deriving DecidableEq, Repr

/-- External premise (`gents-documents` `MAX_PAGE_SOURCE_BYTES`,
`PageDocument::validate`): a page document stores at most 1 MiB of module and,
separately, at most 1 MiB of stylesheet, and its module is not blank. -/
def maxPageSourceBytes : Nat := 1048576

/-- Whether the one module the bundler produced may be a `Page`: what the
page's own document admits (a module that is not blank, and a module and a
stylesheet each within the limit), importing only the SDK specifiers the
frame resolves, and clean under the page lint. Decision: the build refuses
what the page owner would refuse, so a verified bundle is one the install can
write. -/
def bundleAdmitted (moduleBlank : Bool) (moduleBytes cssBytes : Nat)
    (importsAllowed lintClean : Bool) : Bundle :=
  if moduleBlank then .emptyModule
  else if moduleBytes > maxPageSourceBytes then .moduleTooLarge
  else if cssBytes > maxPageSourceBytes then .cssTooLarge
  else if !importsAllowed then .foreignImport
  else if !lintClean then .lintFailed
  else .admitted

theorem admitted_iff (moduleBlank : Bool) (moduleBytes cssBytes : Nat)
    (importsAllowed lintClean : Bool) :
    bundleAdmitted moduleBlank moduleBytes cssBytes importsAllowed lintClean = .admitted ↔
      moduleBlank = false ∧ moduleBytes ≤ maxPageSourceBytes ∧ cssBytes ≤ maxPageSourceBytes ∧
        importsAllowed = true ∧ lintClean = true := by
  unfold bundleAdmitted
  cases moduleBlank <;> cases importsAllowed <;> cases lintClean <;>
    by_cases module : moduleBytes > maxPageSourceBytes <;>
    by_cases css : cssBytes > maxPageSourceBytes <;> simp [module, css]
  all_goals omega

/-- The module and the stylesheet are limited apart: a stylesheet at the limit
beside a module at the limit is admitted, and either one byte over is not. -/
theorem each_part_has_its_own_limit :
    [bundleAdmitted false maxPageSourceBytes maxPageSourceBytes true true,
      bundleAdmitted false (maxPageSourceBytes + 1) 0 true true,
      bundleAdmitted false 0 (maxPageSourceBytes + 1) true true,
      bundleAdmitted true 0 0 true true] =
    [.admitted, .moduleTooLarge, .cssTooLarge, .emptyModule] := by decide

end Pack.PageBuild
