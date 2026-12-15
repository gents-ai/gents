import Lean.Data.Json
import Mathlib.Data.List.Sort
import Mathlib.Data.List.Dedup
import Mathlib.Data.Prod.Lex
import Mathlib.Data.String.Basic
import Proofs.Store.TransactionFence

/-!
# Source workspaces

A source workspace is a header (its kind, its `spec` and its labels) and a
tree of files. This module owns what a workspace's digest covers and the
bytes it is computed over, which tags, paths, trees and sizes a workspace
admits, and what orders a workspace's writers.

External premise: SHA-256 is collision-free over `digestPreimage` and over a
file's content, so two workspaces have one `source_digest` exactly when their
digest inputs are equal, and two files have one content hash exactly when
their content is equal.
-/

namespace SourceWorkspace

inductive Kind where
  | plugin
  | lens
  | page
  | view
  deriving DecidableEq, Repr

def Kind.name : Kind → String
  | .plugin => "plugin"
  | .lens => "lens"
  | .page => "page"
  | .view => "view"

structure FileEntry where
  path : String
  hash : String
  deriving DecidableEq, Repr

/-- A header as stored. `spec` is the JSON text of the kind's manifest, in
whatever key order and spacing the store returns it. -/
structure Header where
  kind : Kind
  spec : String
  tags : List String
  displayName : String
  description : String
  deriving DecidableEq, Repr

def minInteger : Int := -9223372036854775808

def maxInteger : Int := 18446744073709551615

/-- The spelling of a number that has one: an integer from `minInteger` to
`maxInteger`, in decimal digits after its sign.

External premise (serde_json, which decodes a spec on every route into and
out of the store): a number literal written as an integer of the signed or
unsigned 64-bit range is read as that integer and written back in the same
digits. A literal with a fraction or an exponent, a negative zero and an
integer outside that range are read as binary floating point, whose spelling
is not the literal's.

Decision: only the first kind has a canonical spelling, so a digest never
depends on how a floating-point value happened to be printed. `1.0`, `1e2`
and `-0` are refused though their values are integers: the spelling is
decided on the literal (`integerLiteral`), not on the value. -/
def canonicalNumber (number : Lean.JsonNumber) : Option String :=
  if number.exponent == 0 && decide (minInteger ≤ number.mantissa) &&
      decide (number.mantissa ≤ maxInteger) then
    some (toString number.mantissa)
  else none

/-- The canonical form of a stored spec: the JSON object with its keys in
code-point order at every depth and no insignificant whitespace. A spec that
is not a JSON object has none, and no digest.

Decision: the digest covers the spec as stored, not as decoded. Key order and
spacing are not part of a JSON value and never change the digest; a default
spelled out is another value and another digest. No decoder stands between
the stored document and what a receipt attests, so a decoder's default can
change without changing what an existing receipt names.

A string is spelled as `Lean.Json.compress` spells it: a quotation mark, a
backslash, a line feed and a carriage return by their two-character escapes,
every other character below U+0020 as `\u` and four lowercase hexadecimal
digits, and every other character as itself. A number is spelled as
`canonicalNumber` spells it, and a spec holding a number without that
spelling has no canonical form. -/
partial def canonicalJson : Lean.Json → Option String
  | .obj fields => do
    let rendered ← fields.fold (fun rendered key value => do
      let rendered ← rendered
      let value ← canonicalJson value
      pure (rendered ++ [(Lean.Json.str key).compress ++ ":" ++ value])) (some [])
    pure ("{" ++ ",".intercalate rendered ++ "}")
  | .arr elements => do
    let rendered ← elements.toList.mapM canonicalJson
    pure ("[" ++ ",".intercalate rendered ++ "]")
  | .num number => canonicalNumber number
  | scalar => some scalar.compress

/-- Reading a JSON text for its number literals: outside every string, a run
that begins with `-` or a digit and continues through the characters a number
is written with. -/
structure LiteralScan where
  inString : Bool := false
  escaped : Bool := false
  literal : Option String := none
  found : List String := []

def LiteralScan.step (scan : LiteralScan) (c : Char) : LiteralScan :=
  if scan.inString then
    if scan.escaped then { scan with escaped := false }
    else if c == '\\' then { scan with escaped := true }
    else if c == '"' then { scan with inString := false }
    else scan
  else match scan.literal with
    | some literal =>
      if c.isDigit || c == '.' || c == 'e' || c == 'E' || c == '+' || c == '-' then
        { scan with literal := some (literal.push c) }
      else { scan with literal := none, found := literal :: scan.found, inString := c == '"' }
    | none =>
      if c == '"' then { scan with inString := true }
      else if c.isDigit || c == '-' then { scan with literal := some (String.singleton c) }
      else scan

/-- The number literals of a JSON text, as they are written. -/
def numberLiterals (text : String) : List String :=
  let scan := text.foldl LiteralScan.step {}
  (match scan.literal with
    | some literal => literal :: scan.found
    | none => scan.found).reverse

/-- Whether a number literal is written as an integer: digits after an
optional sign, with no fraction and no exponent, and not a negative zero. -/
def integerLiteral (literal : String) : Bool :=
  literal != "-0" && literal.all fun c => c.isDigit || c == '-'

def canonicalSpec (text : String) : Option String :=
  match Lean.Json.parse text with
  | .ok (.obj fields) =>
    if (numberLiterals text).all integerLiteral then canonicalJson (.obj fields) else none
  | _ => none

/-- What the digest is computed over. `spec` is the canonical form; a lens's
`arguments` and `inverse` are part of it, so they are part of what was built
and tested. -/
structure DigestInput where
  kind : Kind
  spec : String
  files : List (String × String)
  deriving DecidableEq, Repr

/-- The order of the digest's file list: by path, then by content hash. -/
def entryLE (a b : String × String) : Prop := toLex a ≤ toLex b

instance : DecidableRel entryLE := fun a b => inferInstanceAs (Decidable (toLex a ≤ toLex b))

instance : IsTotal (String × String) entryLE := ⟨fun a b => le_total (toLex a) (toLex b)⟩

instance : IsTrans (String × String) entryLE := ⟨fun _ _ _ => le_trans⟩

instance : IsAntisymm (String × String) entryLE :=
  ⟨fun _ _ forward backward => toLex_inj.mp (le_antisymm forward backward)⟩

def entries (files : List FileEntry) : List (String × String) :=
  files.map fun file => (file.path, file.hash)

/-- Decision: the digest covers the kind, the canonical spec and each file's
path and content hash in canonical order. Tags, the display name, the
description and every timestamp are absent, so relabelling a workspace never
invalidates its build. -/
def digestInput (header : Header) (files : List FileEntry) : Option DigestInput :=
  (canonicalSpec header.spec).map fun spec =>
    { kind := header.kind, spec, files := (entries files).insertionSort entryLE }

/-- The bytes the digest is the SHA-256 of: the canonical JSON of
`{"files": [{"hash", "path"}…], "kind", "spec"}`, the files in `entryLE`
order. JSON delimits every field, so no two inputs share a preimage by
framing. `source_digest` is `sha256:` and the lowercase hex of the hash. -/
def digestPreimage (input : DigestInput) : String :=
  "{\"files\":[" ++
    ",".intercalate (input.files.map fun entry =>
      "{\"hash\":" ++ (Lean.Json.str entry.2).compress ++
        ",\"path\":" ++ (Lean.Json.str entry.1).compress ++ "}") ++
    "],\"kind\":\"" ++ input.kind.name ++ "\",\"spec\":" ++ input.spec ++ "}"

theorem retagging_preserves_the_digest (header : Header) (files : List FileEntry)
    (tags : List String) :
    digestInput { header with tags := tags } files = digestInput header files := rfl

theorem renaming_preserves_the_digest (header : Header) (files : List FileEntry)
    (displayName description : String) :
    digestInput { header with displayName := displayName, description := description } files =
      digestInput header files := rfl

/-- The order in which the files are read does not matter. -/
theorem file_order_does_not_matter (header : Header) (files permuted : List FileEntry)
    (perm : files.Perm permuted) : digestInput header files = digestInput header permuted := by
  have sorted : (entries files).insertionSort entryLE = (entries permuted).insertionSort entryLE :=
    List.eq_of_perm_of_sorted
      (((List.perm_insertionSort entryLE _).trans (perm.map _)).trans
        (List.perm_insertionSort entryLE _).symm)
      (List.sorted_insertionSort entryLE _) (List.sorted_insertionSort entryLE _)
  simp [digestInput, sorted]

/-- Workspaces with one digest input are of one kind, have one canonical spec
and hold the same files: the same paths with the same content. A changed
kind, a changed spec value, and an added, removed or edited file each change
the input. -/
theorem equal_digest_inputs_agree (header other : Header) (files others : List FileEntry)
    (input : DigestInput) (left : digestInput header files = some input)
    (right : digestInput other others = some input) :
    header.kind = other.kind ∧ canonicalSpec header.spec = canonicalSpec other.spec ∧
      (entries files).Perm (entries others) := by
  simp only [digestInput, Option.map_eq_some'] at left right
  obtain ⟨spec, specLeft, left⟩ := left
  obtain ⟨otherSpec, specRight, right⟩ := right
  have same := left.trans right.symm
  have sorted : (entries files).insertionSort entryLE = (entries others).insertionSort entryLE :=
    congrArg DigestInput.files same
  refine ⟨congrArg DigestInput.kind same, ?_, ?_⟩
  · rw [specLeft, specRight]
    exact congrArg some (congrArg DigestInput.spec same)
  · exact ((List.perm_insertionSort entryLE _).symm.trans (sorted ▸ List.Perm.refl _)).trans
      (List.perm_insertionSort entryLE _)

/-- A spec that is not a JSON object gives no digest. -/
theorem a_spec_without_a_canonical_form_has_no_digest (header : Header) (files : List FileEntry)
    (malformed : canonicalSpec header.spec = none) : digestInput header files = none := by
  simp [digestInput, malformed]

/-- The canonical form over the differences a store or a client introduces:
key order and spacing at any depth vanish, a spelled-out default and a
changed value do not, and only an object is a spec. -/
theorem canonical_spec_cases :
    canonicalSpec "{ \"b\": {\"z\": 1, \"a\": [true, null]},\n  \"a\": \"x\" }" =
      some "{\"a\":\"x\",\"b\":{\"a\":[true,null],\"z\":1}}" ∧
    canonicalSpec "{\"language\":\"js\",\"entry\":\"src/main.js\"}" =
      canonicalSpec "{\"entry\":\"src/main.js\",\"language\":\"js\"}" ∧
    canonicalSpec "{\"language\":\"js\"}" ≠
      canonicalSpec "{\"language\":\"js\",\"entry\":\"src/main.js\"}" ∧
    canonicalSpec "{\"language\":\"js\"}" ≠ canonicalSpec "{\"language\":\"ts\"}" ∧
    canonicalSpec "[\"js\"]" = none ∧ canonicalSpec "\"js\"" = none ∧
    canonicalSpec "{\"language\":" = none := by native_decide

/-- Specs that differ only in their numbers: every integer of the signed and
unsigned 64-bit ranges has its spelling, and a fraction, an exponent, a
negative zero and an integer past either range have none. A number inside a
string is text. -/
def numberCases : List String :=
  ["{\"n\":0}", "{\"n\":-12}", "{\"n\": 7 }", "{\"n\":18446744073709551615}",
    "{\"n\":18446744073709551616}", "{\"n\":9223372036854775808}",
    "{\"n\":-9223372036854775808}", "{\"n\":-9223372036854775809}",
    "{\"n\":1.5}", "{\"n\":1.0}", "{\"n\":-0.5}", "{\"n\":1e2}", "{\"n\":1E2}", "{\"n\":1e-2}",
    "{\"n\":12e+1}", "{\"n\":-0}", "{\"a\":[1,{\"b\":2.5}]}", "{\"a\":[1,{\"b\":2}]}",
    "{\"e\":\"1e2 -0 1.5\",\"n\":3}", "{\"e\":\"\\\"1.5\",\"n\":true}"]

theorem number_cases :
    numberCases.map canonicalSpec =
    [some "{\"n\":0}", some "{\"n\":-12}", some "{\"n\":7}", some "{\"n\":18446744073709551615}",
     none, some "{\"n\":9223372036854775808}",
     some "{\"n\":-9223372036854775808}", none,
     none, none, none, none, none, none,
     none, none, none, some "{\"a\":[1,{\"b\":2}]}",
     some "{\"e\":\"1e2 -0 1.5\",\"n\":3}", some "{\"e\":\"\\\"1.5\",\"n\":true}"] := by
  native_decide

theorem digest_preimage_case :
    (digestInput ⟨.plugin, "{\"language\":\"js\", \"entry\":\"src/main.js\"}", ["ui"], "Notes", ""⟩
      [⟨"tests/a.json", "sha256:b"⟩, ⟨"src/main.js", "sha256:a"⟩]).map digestPreimage =
    some ("{\"files\":[{\"hash\":\"sha256:a\",\"path\":\"src/main.js\"}," ++
      "{\"hash\":\"sha256:b\",\"path\":\"tests/a.json\"}],\"kind\":\"plugin\"," ++
      "\"spec\":{\"entry\":\"src/main.js\",\"language\":\"js\"}}") := by native_decide

/-! ## Tags -/

def tagChar (c : Char) : Bool := c.isLower || c.isDigit || c == '.' || c == '_' || c == '-'

def tagPart (part : String) : Bool :=
  match part.toList with
  | [] => false
  | first :: rest => (first.isLower || first.isDigit) && rest.all tagChar

/-- A tag is lowercase, `[a-z0-9][a-z0-9._-]*`, with at most one `:` between a
namespace and a value, and at most 64 bytes. -/
def tagAdmitted (tag : String) : Bool :=
  decide (tag.utf8ByteSize ≤ 64) &&
    match tag.splitOn ":" with
    | [value] => tagPart value
    | [scope, value] => tagPart scope && tagPart value
    | _ => false

/-- The stored form of a tag set: each tag once, in order, so one set always
produces the same header bytes. -/
def canonicalTags (tags : List String) : List String :=
  tags.dedup.insertionSort (· ≤ ·)

def maxTags : Nat := 16

def tagsAdmitted (tags : List String) : Bool :=
  tags.all tagAdmitted && decide ((canonicalTags tags).length ≤ maxTags)

theorem canonical_tags_hold_each_tag_once (tags : List String) :
    (canonicalTags tags).Nodup ∧ ∀ tag, tag ∈ canonicalTags tags ↔ tag ∈ tags := by
  have perm := List.perm_insertionSort (· ≤ ·) tags.dedup
  exact ⟨perm.nodup_iff.mpr (List.nodup_dedup tags),
    fun tag => (perm.mem_iff).trans List.mem_dedup⟩

theorem canonical_tags_are_idempotent (tags : List String) :
    canonicalTags (canonicalTags tags) = canonicalTags tags := by
  have once := (canonical_tags_hold_each_tag_once tags).1.dedup
  unfold canonicalTags at once ⊢
  rw [once]
  exact (List.sorted_insertionSort (· ≤ ·) _).insertionSort_eq

/-- Two tag lists naming the same tags, in any order and with any repeats,
are stored identically. -/
theorem canonical_tags_ignore_order_and_repeats (tags others : List String)
    (same : ∀ tag, tag ∈ tags ↔ tag ∈ others) : canonicalTags tags = canonicalTags others := by
  have perm : tags.dedup.Perm others.dedup :=
    (List.perm_ext_iff_of_nodup (List.nodup_dedup _) (List.nodup_dedup _)).mpr fun tag => by
      simp [List.mem_dedup, same tag]
  exact List.eq_of_perm_of_sorted
    (((List.perm_insertionSort (· ≤ ·) _).trans perm).trans (List.perm_insertionSort (· ≤ ·) _).symm)
    (List.sorted_insertionSort (· ≤ ·) _) (List.sorted_insertionSort (· ≤ ·) _)

/-- The grammar is ASCII: a letter or digit of another script is refused, as
are a control character and a backslash. The byte limit is at 64. -/
def tagCases : List String :=
  ["migration", "pack:foo", "task:billing-import", "v1.2_x", "9lives",
    "", "Migration", "pack:", ":foo", "a:b:c", "-lead", "pack:Foo", "white space",
    "ñandu", "pack:ñ", "٣abc", "a\nb", "a\\b", "a\x00b", "aB",
    String.mk (List.replicate 64 'a'), String.mk (List.replicate 65 'a'),
    "pack:" ++ String.mk (List.replicate 59 'a'), "pack:" ++ String.mk (List.replicate 60 'a')]

theorem tag_grammar_cases :
    tagCases.map tagAdmitted =
    [true, true, true, true, true,
     false, false, false, false, false, false, false, false,
     false, false, false, false, false, false, false,
     true, false, true, false] := by native_decide

def tagSetCases : List (List String) :=
  [[], ["ui", "migration", "ui", "pack:foo"], ["pack:foo", "ui", "migration"], ["ui", "Bad"],
    (List.range 16).map fun n => s!"t{n}", (List.range 17).map fun n => s!"t{n}",
    ((List.range 16).map fun n => s!"t{n}") ++ ["t0", "t1"]]

theorem tag_set_cases :
    (tagSetCases.map fun tags => (tagsAdmitted tags, (canonicalTags tags).length)) =
    [(true, 0), (true, 3), (true, 3), (false, 2), (true, 16), (false, 17), (true, 16)] := by
  native_decide

theorem canonical_tag_cases :
    canonicalTags ["ui", "migration", "ui", "pack:foo"] = ["migration", "pack:foo", "ui"] := by
  native_decide

/-! ## Paths -/

def segmentChar (c : Char) : Bool := c.isAlphanum || c == '.' || c == '_' || c == '-'

def segmentAdmitted (segment : String) : Bool :=
  !segment.isEmpty && segment.all segmentChar && segment != "." && segment != ".."

/-- First segments the build's own layout uses. -/
def reservedRoots : List String := ["target", "vendor", ".cargo"]

/-- Names the build writes itself or a host toolchain obeys wherever it finds
them: a Rust build script, the manifests that could name one, a
procedural-macro crate or a path dependency, the toolchain selectors a
rustup-proxied cargo reads, a Go module's files, the plugin compiler's own
manifests and the package manifests of the scripting languages.

Decision: the list holds every manifest file obeyed by host-compiled toolchains
(`Pack.SourceBuild.hostCompiler`) as well as the package manifests of in-process
scripting languages (`package.json`, `tsconfig.json`), and any new language
whose toolchain obeys an authored file is admitted only together with that
file's name here. -/
def obeyedNames : List String :=
  ["build.rs", "cargo.toml", "cargo.lock", "rust-toolchain", "rust-toolchain.toml",
    "go.mod", "go.sum", "go.work", "go.work.sum", "afb.toml", "manifold.json",
    "package.json", "tsconfig.json", "pyproject.toml"]

/-- First segments that give a file its role. -/
def roleRoots : List String := ["tests", "assets"]

def maxSegments : Nat := 16

def maxPathBytes : Nat := 255

/-- Decision: a reserved root is refused as a first segment and an obeyed
name as any segment, a directory included, each in any letter case: the build
writes those itself and a host compiler would run or obey an authored one,
and a directory of that name stands where the build's file must. A role root
is spelled exactly and holds files: a bare `tests` or `assets` is no case and
no asset, and `Tests/x` would be a case on one volume and source on
another. -/
def segmentsAdmitted (segments : List String) : Bool :=
  let root := segments.headD ""
  !segments.isEmpty && decide (segments.length ≤ maxSegments) && segments.all segmentAdmitted &&
    !reservedRoots.contains root.toLower &&
    segments.all (fun segment => !obeyedNames.contains segment.toLower) &&
    (!roleRoots.contains root.toLower || (roleRoots.contains root && decide (1 < segments.length)))

/-- A path is relative, `/`-separated, of at most 16 segments and 255 bytes;
each segment is ASCII `[A-Za-z0-9._-]+` and neither `.` nor `..`. -/
def pathAdmitted (path : String) : Bool :=
  decide (path.utf8ByteSize ≤ maxPathBytes) && segmentsAdmitted (path.splitOn "/")

/-- Two paths, by segment, that cannot both be materialized the same way on
every volume: one is the other or a directory of it, or they part at a
segment that is one name spelled two ways.

Decision: a name has one spelling in a tree, a directory's included.
`src/Lib/a.rs` beside `src/lib/b.rs` is one directory on a case-insensitive
volume and two on another, so one digest would build two trees. -/
def collideSegments : List String → List String → Bool
  | [], _ => true
  | _, [] => true
  | x :: xs, y :: ys => x.toLower == y.toLower && (x != y || collideSegments xs ys)

def collide (a b : String) : Bool := collideSegments (a.splitOn "/") (b.splitOn "/")

def collisionFree : List String → Bool
  | [] => true
  | path :: rest => rest.all (fun other => !collide path other) && collisionFree rest

/-- The pair a refused tree names: the first path, in the order given, that
collides with a later one, and that later one. -/
def firstCollision : List String → Option (String × String)
  | [] => none
  | path :: rest =>
    match rest.find? (collide path) with
    | some other => some (path, other)
    | none => firstCollision rest

def maxFiles : Nat := 256

inductive TreeCheck where
  | admitted
  | tooManyFiles
  | pathRefused
  | collision
  deriving DecidableEq, Repr

/-- The whole tree is checked before any file is materialized: the number of
files physically in the workspace, then each path, then every pair. -/
def treeChecked (paths : List String) : TreeCheck :=
  if maxFiles < paths.length then .tooManyFiles
  else if !paths.all pathAdmitted then .pathRefused
  else if !collisionFree paths then .collision
  else .admitted

def treeAdmitted (paths : List String) : Bool := decide (treeChecked paths = .admitted)

theorem collide_segments_symmetric :
    ∀ a b : List String, collideSegments a b = collideSegments b a
  | [], [] => rfl
  | [], _ :: _ => rfl
  | _ :: _, [] => rfl
  | x :: xs, y :: ys => by
      simp only [collideSegments]
      rw [collide_segments_symmetric xs ys, BEq.comm (a := x.toLower), bne_comm (a := x)]

theorem collide_symmetric (a b : String) : collide a b = collide b a :=
  collide_segments_symmetric _ _

theorem a_path_collides_with_itself (path : String) : collide path path = true := by
  unfold collide
  induction path.splitOn "/" with
  | nil => rfl
  | cons segment rest step => simp [collideSegments, step]

theorem collision_free_iff_pairwise (paths : List String) :
    collisionFree paths = true ↔ paths.Pairwise fun a b => collide a b = false := by
  induction paths with
  | nil => simp [collisionFree]
  | cons path rest step =>
    simp only [collisionFree, Bool.and_eq_true, List.all_eq_true, Bool.not_eq_true',
      List.pairwise_cons, step]

/-- The order in which the paths are read does not matter. -/
theorem collision_free_ignores_order (paths permuted : List String) (perm : paths.Perm permuted) :
    collisionFree paths = collisionFree permuted := by
  rw [Bool.eq_iff_iff, collision_free_iff_pairwise, collision_free_iff_pairwise]
  exact perm.pairwise_iff fun apart => by rw [collide_symmetric]; exact apart

theorem tree_check_ignores_order (paths permuted : List String) (perm : paths.Perm permuted) :
    treeChecked paths = treeChecked permuted := by
  have every : paths.all pathAdmitted = permuted.all pathAdmitted := by
    rw [Bool.eq_iff_iff, List.all_eq_true, List.all_eq_true]
    exact ⟨fun all path member => all path (perm.mem_iff.mpr member),
      fun all path member => all path (perm.mem_iff.mp member)⟩
  simp only [treeChecked, perm.length_eq, every, collision_free_ignores_order paths permuted perm]

theorem tree_admitted_iff (paths : List String) :
    treeAdmitted paths = true ↔
      paths.length ≤ maxFiles ∧ (∀ path ∈ paths, pathAdmitted path = true) ∧
        paths.Pairwise fun a b => collide a b = false := by
  rw [← collision_free_iff_pairwise, ← List.all_eq_true]
  unfold treeAdmitted treeChecked
  split_ifs with many refused collides <;> simp_all

theorem collision_free_paths_are_distinct (paths : List String)
    (free : collisionFree paths = true) : paths.Nodup := by
  rw [collision_free_iff_pairwise] at free
  exact free.imp fun apart same => by
    subst same
    rw [a_path_collides_with_itself] at apart
    exact Bool.noConfusion apart

/-- A tree with a collision names a pair that collides, both of them in the
tree; a tree without one names none. -/
theorem first_collision_names_a_colliding_pair :
    ∀ (paths : List String) (a b : String), firstCollision paths = some (a, b) →
      a ∈ paths ∧ b ∈ paths ∧ collide a b = true
  | [], _, _, found => by simp [firstCollision] at found
  | path :: rest, a, b, found => by
      unfold firstCollision at found
      cases later : rest.find? (collide path) with
      | some other =>
        rw [later] at found
        obtain ⟨rfl, rfl⟩ := Prod.mk.inj (Option.some.inj found)
        exact ⟨List.mem_cons_self _ _, List.mem_cons_of_mem _ (List.mem_of_find?_eq_some later),
          List.find?_some later⟩
      | none =>
        rw [later] at found
        have named := first_collision_names_a_colliding_pair rest a b found
        exact ⟨List.mem_cons_of_mem _ named.1, List.mem_cons_of_mem _ named.2.1, named.2.2⟩

theorem no_pair_is_named_iff_collision_free :
    ∀ paths : List String, firstCollision paths = none ↔ collisionFree paths = true
  | [] => by simp [firstCollision, collisionFree]
  | path :: rest => by
      unfold firstCollision collisionFree
      cases later : rest.find? (collide path) with
      | some other =>
        have collides := List.find?_some later
        have member := List.mem_of_find?_eq_some later
        simp only [reduceCtorEq, Bool.and_eq_true, List.all_eq_true, Bool.not_eq_true', false_iff,
          not_and]
        intro apart
        rw [apart other member] at collides
        exact Bool.noConfusion collides
      | none =>
        have apart : ∀ other ∈ rest, collide path other = false := fun other member => by
          simpa using List.find?_eq_none.mp later other member
        simp only [Bool.and_eq_true, List.all_eq_true, Bool.not_eq_true']
        rw [no_pair_is_named_iff_collision_free rest]
        exact ⟨fun free => ⟨apart, free⟩, fun free => free.2⟩

theorem the_builds_names_are_lowercase :
    (reservedRoots ++ obeyedNames).all (fun name => name.toLower == name) = true := by
  native_decide

/-- An admitted path stands in the way of nothing the build writes at the
root of the tree, as a file or as a directory, on any volume. -/
theorem an_admitted_path_collides_with_nothing_the_build_writes (segments : List String)
    (admitted : segmentsAdmitted segments = true) (name : String)
    (written : name ∈ reservedRoots ++ obeyedNames) :
    collideSegments segments [name] = false := by
  have lower : name.toLower = name := by
    simpa using List.all_eq_true.mp the_builds_names_are_lowercase name written
  cases segments with
  | nil => simp [segmentsAdmitted] at admitted
  | cons root rest =>
    simp only [segmentsAdmitted, List.headD_cons, List.all_cons, Bool.and_eq_true,
      Bool.not_eq_true'] at admitted
    obtain ⟨⟨⟨_, reserved⟩, obeyed, _⟩, _⟩ := admitted
    have apart : (root.toLower == name.toLower) = false := by
      rw [lower]
      by_contra same
      have equal : root.toLower = name := by simpa using same
      rcases List.mem_append.mp written with inRoots | inObeyed
      · rw [equal] at reserved
        simp [inRoots] at reserved
      · rw [equal] at obeyed
        simp [inObeyed] at obeyed
    simp [collideSegments, apart]

def pathCases : List String :=
  ["src/main.js", "tests/two.json", "assets/logo.png", "page.css", "src/a-b_c.d/x",
    "", "/x", "x/", "a//b", "../x", "src/./x", "src/has space.js", "src/naïve.js",
    "target/x", "Target/x", "vendor/x", ".cargo/config.toml", "target",
    "build.rs", "src/build.rs", "sub/Build.RS", "Cargo.toml", "dep/cargo.toml", "Cargo.lock",
    "a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p", "a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/q",
    "src/" ++ String.mk (List.replicate 251 'a'), "src/" ++ String.mk (List.replicate 252 'a'),
    "a/../b", "src\\main.js", "src/a\nb", "src/a\x00b", "src/٣.js",
    "rust-toolchain", "rust-toolchain.toml", "sub/Rust-Toolchain.TOML",
    "Cargo.toml/x", "build.rs/x", "go.mod", "afb.toml",
    "tests", "assets", "Tests/a.json", "ASSETS/x.png",
    "src/tests", "src/target/x", "src/vendor.js"]

theorem path_grammar_cases :
    pathCases.map pathAdmitted =
    [true, true, true, true, true,
     false, false, false, false, false, false, false, false,
     false, false, false, false, false,
     false, false, false, false, false, false,
     true, false,
     true, false,
     false, false, false, false, false,
     false, false, false,
     false, false, false, false,
     false, false, false, false,
     true, true, true] := by native_decide

def treeCases : List (List String) :=
  [["src/main.js", "src/util.js", "tests/a.json"],
    ["src/lib.rs", "src/lib/x.rs"],
    ["src/Main.js", "src/main.js"],
    ["src/lib", "src/lib/x.rs"],
    ["src/LIB/x.rs", "src/lib"],
    ["src/main.js", "src/main.js"],
    ["src/main.js", "target/x"],
    [],
    ["src/Lib/a.rs", "src/lib/b.rs"],
    ["src/A/mod.rs", "src/a/helper.rs"],
    ["src/lib/a.rs", "src/lib/b.rs"],
    ["Src/a.js", "src/b.js"],
    (List.range 256).map fun n => s!"src/f{n}.js",
    (List.range 257).map fun n => s!"src/f{n}.js",
    "target/x" :: (List.range 256).map fun n => s!"src/f{n}.js",
    ["target/x", "src/A", "src/a"]]

theorem tree_cases :
    treeCases.map treeChecked =
    [.admitted, .admitted, .collision, .collision, .collision, .collision, .pathRefused, .admitted,
     .collision, .collision, .admitted, .collision,
     .admitted, .tooManyFiles, .tooManyFiles, .pathRefused] := by
  native_decide

theorem first_collision_case :
    firstCollision ["src/main.js", "src/Lib/a.rs", "tests/a.json", "src/lib/b.rs"] =
      some ("src/Lib/a.rs", "src/lib/b.rs") := by native_decide

inductive Role where
  | source
  | case
  | asset
  deriving DecidableEq, Repr

/-- A file's role is read from its path and never stored. -/
def roleOf (path : String) : Role :=
  match (path.splitOn "/").headD "" with
  | "tests" => .case
  | "assets" => .asset
  | _ => .source

theorem role_cases :
    (["tests/two.json", "assets/logo.png", "src/main.js", "src/tests/x.js", "page.js"].map roleOf) =
    [.case, .asset, .source, .source, .source] := by native_decide

inductive Content where
  | text
  | blob
  | invalid
  deriving DecidableEq, Repr

/-- The SDL cannot require exactly one of `text` and `blob`, so the snapshot
does: a file holding both or neither is refused. -/
def contentOf (hasText hasBlob : Bool) : Content :=
  match hasText, hasBlob with
  | true, false => .text
  | false, true => .blob
  | _, _ => .invalid

theorem exactly_one_content_is_admitted (hasText hasBlob : Bool) :
    contentOf hasText hasBlob ≠ .invalid ↔ hasText ≠ hasBlob := by
  cases hasText <;> cases hasBlob <;> decide

/-! ## Budgets -/

/-- Decision: an asset is a blob and every other file is text, so a blob is
never compiled.

External premise: a User-signed write carries only last-writer-wins fields.
Decision: `text` is one, and a put replaces a file's content whole; two puts
of one file are ordered by the store (`edit`), never merged. -/
def contentForRole : Role → Content
  | .asset => .blob
  | .source => .text
  | .case => .text

/-- What the snapshot read of one file. `bytes` is the size of its content as
read. -/
structure FileFacts where
  path : String
  content : Content
  bytes : Nat
  deriving DecidableEq, Repr

def maxTextBytes : Nat := 1048576

def maxBlobBytes : Nat := 262144

def maxWorkspaceBytes : Nat := 8388608

def maxCases : Nat := 64

def maxCaseBytes : Nat := 262144

inductive Budget where
  | admitted
  | tooManyFiles
  | invalidContent
  | roleContent
  | textTooLarge
  | blobTooLarge
  | workspaceTooLarge
  | tooManyCases
  | casesTooLarge
  deriving DecidableEq, Repr

def caseFiles (files : List FileFacts) : List FileFacts :=
  files.filter fun file => decide (roleOf file.path = .case)

def totalBytes (files : List FileFacts) : Nat := (files.map (·.bytes)).sum

/-- Whether a workspace is within its budgets, and the first it exceeds:
256 files, exactly one content per file and the content its role takes, 1 MiB
per text file, 256 KiB per blob, 8 MiB in all, 64 cases and 256 KiB of case
JSON.

Decision: this is decided over the files a snapshot physically read, and
that decision is the authoritative one. A write checks its own file's content
and size, and a put checks the header's count (`putAdmitted`); the sums are
not fenced at a write (`edits_of_different_files_are_not_ordered`,
`a_raw_create_is_neither_fenced_nor_counted`), so a workspace can pass every
write and exceed a sum, and the build that snapshots it refuses and names the
budget. -/
def workspaceBudgetsAdmitted (files : List FileFacts) : Budget :=
  if maxFiles < files.length then .tooManyFiles
  else if files.any (fun file => decide (file.content = .invalid)) then .invalidContent
  else if files.any (fun file => decide (file.content ≠ contentForRole (roleOf file.path))) then
    .roleContent
  else if files.any (fun file => decide (file.content = .text ∧ maxTextBytes < file.bytes)) then
    .textTooLarge
  else if files.any (fun file => decide (file.content = .blob ∧ maxBlobBytes < file.bytes)) then
    .blobTooLarge
  else if maxWorkspaceBytes < totalBytes files then .workspaceTooLarge
  else if maxCases < (caseFiles files).length then .tooManyCases
  else if maxCaseBytes < totalBytes (caseFiles files) then .casesTooLarge
  else .admitted

theorem an_admitted_workspace_is_within_every_budget (files : List FileFacts)
    (admitted : workspaceBudgetsAdmitted files = .admitted) :
    files.length ≤ maxFiles ∧
    (∀ file ∈ files, file.content = contentForRole (roleOf file.path) ∧
      file.bytes ≤ (if file.content = .text then maxTextBytes else maxBlobBytes)) ∧
    totalBytes files ≤ maxWorkspaceBytes ∧
    (caseFiles files).length ≤ maxCases ∧ totalBytes (caseFiles files) ≤ maxCaseBytes := by
  unfold workspaceBudgetsAdmitted at admitted
  split_ifs at admitted with many invalid role text blob total cases caseBytes
  simp only [Bool.not_eq_true, List.any_eq_false, decide_eq_true_eq, not_and, not_lt,
    Decidable.not_not] at invalid role text blob
  refine ⟨by omega, fun file member => ⟨role file member, ?_⟩, by omega, by omega, by omega⟩
  have shaped := role file member
  split_ifs with isText
  · exact text file member isText
  · refine blob file member ?_
    cases roleCase : roleOf file.path <;> simp_all [contentForRole]

/-- A snapshot stops reading at the first budget the files it has read
already exceed: more files than the limit refuse the tree before any is read,
and files that together pass the byte budget refuse the workspace whatever
the rest hold. -/
theorem more_files_than_the_limit_refuse_the_tree (paths : List String)
    (over : maxFiles < paths.length) : treeChecked paths = .tooManyFiles := by
  simp [treeChecked, over]

private theorem sum_of_both (left right : List Nat) :
    (left ++ right).sum = left.sum + right.sum := by
  induction left with
  | nil => simp
  | cons head tail step =>
    simp only [List.cons_append, List.sum_cons, step]
    omega

theorem files_over_the_byte_budget_refuse_the_workspace (read rest : List FileFacts)
    (over : maxWorkspaceBytes < totalBytes read) :
    workspaceBudgetsAdmitted (read ++ rest) ≠ .admitted := by
  intro admitted
  have within := (an_admitted_workspace_is_within_every_budget _ admitted).2.2.1
  simp only [totalBytes, List.map_append, sum_of_both] at within over
  omega

/-- One row of a workspace's file index as the store returned it. A row
written outside the workspace's operations may lack its path: the SDL admits
a file without one. -/
structure IndexRow where
  docId : Option String
  path : Option String
  deriving DecidableEq, Repr

/-- The files a snapshot found. Decision: a row without its document id or
its path refuses the snapshot whole, and is never skipped: a file the digest
did not cover would be a file the build never saw. -/
def indexedFiles : List IndexRow → Option (List (String × String))
  | [] => some []
  | row :: rest =>
    match row.docId, row.path, indexedFiles rest with
    | some docId, some path, some files => some ((docId, path) :: files)
    | _, _, _ => none

/-- The documents the workspace's delete removes: every row by its document
id, whatever its path, so a workspace holding a damaged file is still
deleted by its owner. -/
def deletableFiles (rows : List IndexRow) : List String := rows.filterMap (·.docId)

theorem a_row_without_a_path_refuses_the_snapshot :
    ∀ (rows : List IndexRow) (row : IndexRow), row ∈ rows → row.path = none →
      indexedFiles rows = none
  | [], _, member, _ => by simp at member
  | head :: rest, row, member, missing => by
      rcases List.mem_cons.mp member with same | later
      · subst same
        unfold indexedFiles
        split <;> simp_all
      · have refused := a_row_without_a_path_refuses_the_snapshot rest row later missing
        unfold indexedFiles
        split <;> simp_all

theorem a_snapshot_covers_every_row :
    ∀ (rows : List IndexRow) (files : List (String × String)), indexedFiles rows = some files →
      files.length = rows.length
  | [], files, found => by
      simp only [indexedFiles, Option.some.injEq] at found
      simp [← found]
  | head :: rest, files, found => by
      unfold indexedFiles at found
      split at found
      · rename_i docId path found_rest known
        simp only [Option.some.injEq] at found
        have covered := a_snapshot_covers_every_row rest _ known
        simp [← found, covered]
      · simp at found

theorem a_row_without_a_path_is_still_deleted (rows : List IndexRow) (row : IndexRow)
    (docId : String) (member : row ∈ rows) (identified : row.docId = some docId) :
    docId ∈ deletableFiles rows := by
  simp only [deletableFiles, List.mem_filterMap]
  exact ⟨row, member, identified⟩

private theorem sum_ignores_order {sizes permuted : List Nat} (perm : sizes.Perm permuted) :
    sizes.sum = permuted.sum := by
  induction perm with
  | nil => rfl
  | cons _ _ step => simp [step]
  | swap => simp only [List.sum_cons]; omega
  | trans _ _ first second => exact first.trans second

/-- The order in which the files are read does not matter. -/
theorem budgets_ignore_order (files permuted : List FileFacts) (perm : files.Perm permuted) :
    workspaceBudgetsAdmitted files = workspaceBudgetsAdmitted permuted := by
  have any : ∀ check : FileFacts → Bool, files.any check = permuted.any check := fun check => by
    rw [Bool.eq_iff_iff, List.any_eq_true, List.any_eq_true]
    exact ⟨fun ⟨file, member, holds⟩ => ⟨file, perm.mem_iff.mp member, holds⟩,
      fun ⟨file, member, holds⟩ => ⟨file, perm.mem_iff.mpr member, holds⟩⟩
  have cases : (caseFiles files).Perm (caseFiles permuted) := perm.filter _
  simp only [workspaceBudgetsAdmitted, any, perm.length_eq, totalBytes,
    sum_ignores_order (perm.map (·.bytes)), cases.length_eq,
    sum_ignores_order (cases.map (·.bytes))]

private def sized (count bytes : Nat) (pathOf : Nat → String) (content : Content) :
    List FileFacts :=
  (List.range count).map fun n => ⟨pathOf n, content, bytes⟩

def budgetCases : List (List FileFacts) :=
  [ [⟨"src/main.js", .text, 10⟩, ⟨"tests/a.json", .text, 20⟩, ⟨"assets/logo.png", .blob, 30⟩]
  , []
  , [⟨"src/main.js", .invalid, 0⟩]
  , [⟨"src/logo.png", .blob, 10⟩]
  , [⟨"assets/readme.txt", .text, 10⟩]
  , [⟨"tests/a.json", .blob, 10⟩]
  , [⟨"src/main.js", .text, 1048576⟩]
  , [⟨"src/main.js", .text, 1048577⟩]
  , [⟨"assets/a.bin", .blob, 262144⟩]
  , [⟨"assets/a.bin", .blob, 262145⟩]
  , sized 8 1048576 (fun n => s!"src/f{n}.js") .text
  , ⟨"src/one.js", .text, 1⟩ :: sized 8 1048576 (fun n => s!"src/f{n}.js") .text
  , sized 64 1 (fun n => s!"tests/c{n}.json") .text
  , sized 65 1 (fun n => s!"tests/c{n}.json") .text
  , sized 2 131072 (fun n => s!"tests/c{n}.json") .text
  , ⟨"tests/one.json", .text, 1⟩ :: sized 2 131072 (fun n => s!"tests/c{n}.json") .text
  , sized 256 1 (fun n => s!"src/f{n}.js") .text
  , sized 257 1 (fun n => s!"src/f{n}.js") .text ]

theorem budget_cases :
    budgetCases.map workspaceBudgetsAdmitted =
    [.admitted, .admitted, .invalidContent, .roleContent, .roleContent, .roleContent,
     .admitted, .textTooLarge, .admitted, .blobTooLarge,
     .admitted, .workspaceTooLarge, .admitted, .tooManyCases, .admitted, .casesTooLarge,
     .admitted, .tooManyFiles] := by native_decide

/-! ## Writers

What orders a workspace's writers against each other and against a reader
that decides on the whole workspace. The unique `(workspace, path)` index
orders two creates of one path only. Decision: every workspace operation that
changes which files a workspace has (a put of a new path, a delete of a file,
the workspace's own delete) writes the header in the same transaction
(`membership_rev`, `file_count`), and so does every grant and withdrawal of
its `reader` (`membership_rev`). An edit of an existing file finds it by its path and
writes that file alone. The header holds no list of its files: a
decision over the whole tree (the build's snapshot, an install's publication)
finds the workspace's files by its index, then reads the header and each file
it found by document id.

External premise: ACP gates a file's create on its parent and asks nothing of
the header, and a file replicated from a peer is merged as it arrives. A file
can therefore enter a workspace without a header write, and no transaction
here can prevent it. What that costs is stated, not hidden:
`a_raw_create_is_neither_fenced_nor_counted`.
-/

open TransactionFence

/-- Creating a file: the header's membership revision and count, the new
file, and its `(workspace, path)` unique value. `found` is the workspace's
files, whose paths the put checks the new one against.

External premise (the pinned DefraDB; evidenced by the replay of
`Conformance.SourceWorkspace.writerFence` on a real home): the store answers
an equality filter on a file's workspace from the `(workspace, path)` index
and validates each file it returned as a read by document id. A put therefore
runs again over an edit of a file it found
(`a_put_runs_again_over_an_edit_of_a_file_it_found`). -/
def put (header file : Doc) (path : UniqueValue) (found : List Doc) : Footprint :=
  { Footprint.empty with
    pointReads := header :: found, writes := [header, file], uniqueInserts := [path] }

/-- Deleting a file, found by its whole `(workspace, path)` key. -/
def removeFile (header file : Doc) : Footprint :=
  { Footprint.empty with pointReads := [header, file], writes := [header, file], deletes := [file] }

/-- Editing an existing file's content changes no membership: it reads the
header, to refuse a workspace that is gone, finds the file by its whole
`(workspace, path)` key and writes the file alone. -/
def edit (header file : Doc) : Footprint :=
  { Footprint.empty with pointReads := [header, file], writes := [file] }

/-- Granting or withdrawing a `reader` of the workspace.

External premise: a relationship is no document, so the store validates
nothing about one at a commit, and the workspace's delete lists the readers
it withdraws with a read its transaction's snapshot does not hold.

Decision: the change reads the header and writes it in its own transaction,
so it is ordered against the workspace's delete in both orders
(`a_delete_misses_no_reader_change`): a grant that commits first aborts the
delete, which lists the readers again; a grant that commits second aborts,
runs again and finds no workspace. -/
def changeReaders (header : Doc) : Footprint :=
  { Footprint.empty with pointReads := [header], writes := [header] }

def deleteWorkspace (header : Doc) (files : List Doc) : Footprint :=
  { Footprint.empty with
    pointReads := header :: files, writes := header :: files, deletes := header :: files }

/-- The build's snapshot, and the reads of the transaction that publishes an
install: the header and every file it found, each by document id. -/
def wholeTreeRead (header : Doc) (files : List Doc) : Footprint :=
  { Footprint.empty with pointReads := header :: files }

/-- A create that counted the workspace's files with a filtered read and
wrote only the new file. -/
def uncountedPut (file : Doc) (path : UniqueValue) (counted : List Doc) : Footprint :=
  (arrival file [path]).read (.filtered counted)

/-- A file that enters a workspace outside its operations: created directly
by an actor the create gate admits, or replicated from a peer. It writes only
itself. -/
def rawCreate (file : Doc) (path : UniqueValue) : Footprint := arrival file [path]

/-- Two operations that each change one workspace's membership are ordered,
whichever commits first: the second aborts and runs again over the first. -/
theorem membership_changes_of_one_workspace_are_ordered (header first second : Doc)
    (firstPath secondPath : UniqueValue) (firstFound secondFound : List Doc) :
    fencedAgainst (put header first firstPath firstFound)
      (put header second secondPath secondFound) = true ∧
    fencedAgainst (put header first firstPath firstFound) (removeFile header second) = true ∧
    fencedAgainst (removeFile header second) (put header first firstPath firstFound) = true := by
  simp [fencedAgainst, conflicts, put, removeFile, Footprint.empty]

/-- Without the header write, two creates of different paths both commit,
each having counted the workspace below its limit. -/
theorem uncounted_puts_are_not_ordered (first second : Doc) (firstPath secondPath : UniqueValue)
    (counted : List Doc) (files : first ≠ second) (paths : firstPath ≠ secondPath) :
    fencedAgainst (uncountedPut first firstPath counted) (uncountedPut second secondPath counted) =
      false := by
  simp [fencedAgainst, conflicts, uncountedPut, arrival, Footprint.read, Footprint.empty, files,
    paths]

/-- A delete of the workspace cannot miss a file put beside it, and the put
cannot miss the delete. -/
theorem a_delete_misses_no_put (header file : Doc) (files found : List Doc)
    (path : UniqueValue) :
    fencedAgainst (deleteWorkspace header files) (put header file path found) = true ∧
    fencedAgainst (put header file path found) (deleteWorkspace header files) = true := by
  simp [fencedAgainst, conflicts, put, deleteWorkspace, Footprint.empty]

/-- No reader is granted beside the workspace's delete: whichever commits
second aborts and runs again over the other. -/
theorem a_delete_misses_no_reader_change (header : Doc) (files : List Doc) :
    fencedAgainst (deleteWorkspace header files) (changeReaders header) = true ∧
    fencedAgainst (changeReaders header) (deleteWorkspace header files) = true := by
  simp [fencedAgainst, conflicts, changeReaders, deleteWorkspace, Footprint.empty]

/-- Exactly what voids a read of the whole tree: a concurrent write to the
header or to a file it read, and nothing else. -/
theorem a_whole_tree_read_is_voided_exactly_by_a_write_to_what_it_read (header : Doc)
    (files : List Doc) (writer : Footprint) :
    fencedAgainst (wholeTreeRead header files) writer = true ↔
      ∃ doc ∈ header :: files, doc ∈ writer.writes := by
  simp [fencedAgainst, conflicts, wholeTreeRead, Footprint.empty]

/-- So a read of the whole tree is voided by every workspace operation: a
put, a file's delete, the workspace's delete, and an edit or a direct delete
of any file it read. The snapshot the build digests, and the digest an
install publishes against, name one committed state of the header and of the
files found. -/
theorem a_whole_tree_read_misses_no_workspace_operation (header file : Doc)
    (files found : List Doc) (path : UniqueValue) :
    fencedAgainst (wholeTreeRead header files) (put header file path found) = true ∧
    fencedAgainst (wholeTreeRead header files) (removeFile header file) = true ∧
    fencedAgainst (wholeTreeRead header files) (deleteWorkspace header files) = true ∧
    (file ∈ files → fencedAgainst (wholeTreeRead header files) (edit header file) = true) := by
  simp [fencedAgainst, conflicts, wholeTreeRead, put, removeFile, deleteWorkspace, edit,
    Footprint.empty]
  exact fun member => Or.inr member

/-- What the fence does not cover. A file that enters outside the workspace's
operations aborts neither a read of the whole tree nor a put, and neither
aborts it: both orders commit, the reader having read what it would have read
had the file arrived just after it, and the header's count is one short.

Decision: an install is current against the files its transaction found. A
file that arrives beside it is ordered after it; the next snapshot finds it,
its digest differs, and the receipt that was installed is then stale. The
header's `file_count` is what a put checks and is not the number of files:
the snapshot counts the files it found (`treeChecked`). -/
theorem a_raw_create_is_neither_fenced_nor_counted (header file other : Doc) (files : List Doc)
    (path otherPath : UniqueValue) (fresh : file ∉ header :: files) (distinct : file ≠ other)
    (paths : path ≠ otherPath) :
    fencedAgainst (wholeTreeRead header files) (rawCreate file path) = false ∧
    fencedAgainst (rawCreate file path) (wholeTreeRead header files) = false ∧
    fencedAgainst (put header other otherPath files) (rawCreate file path) = false ∧
    fencedAgainst (rawCreate file path) (put header other otherPath files) = false := by
  have notHeader : header ≠ file := fun same => fresh (same ▸ List.mem_cons_self _ _)
  have notRead : file ∉ files := fun member => fresh (List.mem_cons_of_mem _ member)
  simp [fencedAgainst, conflicts, wholeTreeRead, rawCreate, arrival, put, Footprint.empty,
    notHeader, notRead, distinct, Ne.symm distinct, paths, Ne.symm paths]
  exact ⟨fun doc member same => notRead (same ▸ member), fun same => notHeader same.symm⟩

/-- Two edits of different files are not ordered, so neither sees the other's
size: a sum over the workspace's files is decided where they are all read.
Neither writes the header, so neither waits on the other there. -/
theorem edits_of_different_files_are_not_ordered (header first second : Doc)
    (different : first ≠ second) (firstFile : header ≠ first) (secondFile : header ≠ second) :
    fencedAgainst (edit header first) (edit header second) = false ∧
    fencedAgainst (edit header second) (edit header first) = false := by
  simp [fencedAgainst, conflicts, edit, Footprint.empty, different, Ne.symm different, firstFile,
    secondFile]

/-- An edit is voided by a change of the workspace's membership: it runs
again over a put, a delete or a grant that committed beside it. A grant does
not run again over it, and neither does a put that did not find its file. -/
theorem an_edit_follows_membership_and_orders_none (header file other : Doc) (path : UniqueValue)
    (found : List Doc) (isFile : header ≠ file) (distinct : other ≠ file)
    (unseen : file ∉ found) :
    fencedAgainst (edit header file) (put header other path found) = true ∧
    fencedAgainst (edit header file) (changeReaders header) = true ∧
    fencedAgainst (put header other path found) (edit header file) = false ∧
    fencedAgainst (changeReaders header) (edit header file) = false := by
  simp [fencedAgainst, conflicts, edit, put, changeReaders, Footprint.empty, isFile, distinct]
  exact fun doc member same => unseen (same ▸ member)

/-- A put read every file of the workspace to check its path against theirs,
so it runs again over an edit of any of them. -/
theorem a_put_runs_again_over_an_edit_of_a_file_it_found (header file other : Doc)
    (path : UniqueValue) (found : List Doc) (member : file ∈ found) :
    fencedAgainst (put header other path found) (edit header file) = true := by
  simp [fencedAgainst, conflicts, edit, put, Footprint.empty, member]

/-- A put is admitted while the header's file count is below the limit. -/
def putAdmitted (fileCount limit : Nat) : Bool := decide (fileCount < limit)

/-- The header's file count after puts that run one after another. -/
def countAfter (limit : Nat) : Nat → Nat → Nat
  | count, 0 => count
  | count, puts + 1 => countAfter limit (if putAdmitted count limit then count + 1 else count) puts

/-- Ordered puts never take the header's count past its limit, however many
are attempted. -/
theorem ordered_puts_never_exceed_the_limit (limit : Nat) :
    ∀ puts count : Nat, count ≤ limit → countAfter limit count puts ≤ limit
  | 0, _, within => within
  | puts + 1, count, within => by
      unfold countAfter
      apply ordered_puts_never_exceed_the_limit limit puts
      by_cases below : count < limit <;> simp [putAdmitted, below] <;> omega

end SourceWorkspace
