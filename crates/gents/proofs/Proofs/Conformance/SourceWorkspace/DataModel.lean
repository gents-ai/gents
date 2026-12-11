import Proofs.Documents.SourceWorkspace
import Proofs.Store.Identity.SourceWorkspaceAccess
import Proofs.Conformance.Functions.Documents
import Proofs.Conformance.Functions.Store

/-! The hand-chosen families of the data-model and access slice and of the
managed-scratch registry. Every input carries the whole case on the wire: the
paths, the specs as stored, each file's content with its hash, and the ACP
state a case starts from. -/

namespace Conformance.SourceWorkspace

open Lean _root_.SourceWorkspace

deriving instance ToJson for TreeCheck, Content, Budget, FileFacts

structure PathInput where
  path : String
  deriving ToJson

/-- `SourceWorkspace.pathAdmitted` over the ASCII grammar and what a
Unicode-aware port would admit, the reserved roots, the obeyed names at any
segment and in every letter case, the role roots, and both size limits at
their edge. -/
@[conformance_family]
def pathAdmission : Family PathInput Bool where
  inputs := pathCases.map fun path => { path }
  model := fun input => pathAdmitted input.path

structure TreeInput where
  paths : List String
  deriving ToJson

/-- `SourceWorkspace.treeChecked`: the count of files found, then each path,
then every pair. A tree is refused whole when two of its paths are one name
spelled two ways at any segment or one is a directory of the other. -/
@[conformance_family]
def treeCheck : Family TreeInput TreeCheck where
  inputs := treeCases.map fun paths => { paths }
  model := fun input => treeChecked input.paths

structure TagsInput where
  tags : List String
  deriving ToJson

structure TagsOutput where
  admitted : Bool
  stored : List String
  deriving ToJson

/-- `SourceWorkspace.tagsAdmitted` and the stored form `canonicalTags`: each
single tag of the grammar, then whole sets around the limit. -/
@[conformance_family]
def tags : Family TagsInput TagsOutput where
  inputs := (tagCases.map fun tag => { tags := [tag] }) ++ tagSetCases.map fun tags => { tags }
  model := fun input =>
    { admitted := tagsAdmitted input.tags
      stored := if tagsAdmitted input.tags then canonicalTags input.tags else [] }

structure BudgetInput where
  files : List FileFacts
  deriving ToJson

/-- `SourceWorkspace.workspaceBudgetsAdmitted` over what a snapshot read of
each file, each limit at its edge and one past it. -/
@[conformance_family]
def budgets : Family BudgetInput Budget where
  inputs := budgetCases.map fun files => { files }
  model := fun input => workspaceBudgetsAdmitted input.files

structure SpecInput where
  spec : String
  deriving ToJson

/-- `SourceWorkspace.canonicalSpec` over JSON texts as a client writes them:
key order and spacing, what is no object, and every kind of number, at both
ends of the integer range and one past each. -/
@[conformance_family]
def canonicalSpecs : Family SpecInput (Option String) where
  inputs := (["{ \"b\": {\"z\": 1, \"a\": [true, null]},\n  \"a\": \"x\" }",
    "{\"language\":\"js\",\"entry\":\"src/main.js\"}", "[\"js\"]", "\"js\"", "7",
    "{\"language\":"] ++ numberCases).map fun spec => { spec }
  model := fun input => canonicalSpec input.spec

deriving instance ToJson for IndexRow

structure IndexInput where
  rows : List IndexRow
  deriving ToJson

structure IndexedFile where
  docId : String
  path : String
  deriving ToJson

structure IndexOutput where
  files : Option (List IndexedFile)
  deletable : List String
  deriving ToJson

/-- `SourceWorkspace.indexedFiles` and `deletableFiles` over the rows a store
returns: none, whole rows, a row without its path first, last and alone, and
a row without its document id. -/
@[conformance_family]
def fileIndex : Family IndexInput IndexOutput where
  inputs :=
    [[], [⟨some "a", some "src/a.js"⟩],
      [⟨some "a", some "src/a.js"⟩, ⟨some "b", some "assets/b.bin"⟩],
      [⟨some "a", some "src/a.js"⟩, ⟨some "b", none⟩],
      [⟨some "b", none⟩, ⟨some "a", some "src/a.js"⟩], [⟨some "b", none⟩],
      [⟨none, some "src/a.js"⟩, ⟨some "b", some "assets/b.bin"⟩]].map fun rows => { rows }
  model := fun input =>
    { files := (indexedFiles input.rows).map fun files =>
        files.map fun (docId, path) => { docId, path }
      deletable := deletableFiles input.rows }

theorem file_index_cases :
    fileIndex.inputs.map (fun input =>
      let output := fileIndex.model input
      (output.files.isSome, output.deletable)) =
    [(true, []), (true, ["a"]), (true, ["a", "b"]), (false, ["a", "b"]), (false, ["b", "a"]),
     (false, ["b"]), (false, ["b"])] := by native_decide

/-- One writer of a workspace that holds the files `a` and `b`. -/
inductive Writer where
  | putNew
  | removeA
  | editA
  | editB
  | grantReader
  | revokeReader
  | deleteWorkspace
  deriving DecidableEq, Repr, ToJson

structure FenceInput where
  later : Writer
  earlier : Writer
  deriving ToJson

/-- What a writer reads and writes, over the header `0` and the files `1` and
`2`; `fresh` is the document and path of the file a put creates. -/
def Writer.footprint (fresh : Nat) : Writer → TransactionFence.Footprint
  | .putNew => put 0 fresh fresh [1, 2]
  | .removeA => removeFile 0 1
  | .editA => edit 0 1
  | .editB => edit 0 2
  | .grantReader => changeReaders 0
  | .revokeReader => changeReaders 0
  | .deleteWorkspace => _root_.SourceWorkspace.deleteWorkspace 0 [1, 2]

/-- `SourceWorkspace.put`, `removeFile`, `edit`, `changeReaders` and
`deleteWorkspace` under `TransactionFence.fencedAgainst`: whether `later`,
which began first, runs again because `earlier` committed beside it. Two
edits of different files commit side by side, and so does a change of the
readers beside an edit; a put runs again over an edit of a file it found;
every change of the files or the readers is ordered against every other and
against the workspace's delete. -/
@[conformance_family]
def writerFence : Family FenceInput Bool where
  inputs :=
    [⟨.editA, .editB⟩, ⟨.editB, .editA⟩, ⟨.editA, .editA⟩, ⟨.editA, .putNew⟩, ⟨.putNew, .editA⟩,
      ⟨.editA, .removeA⟩, ⟨.editB, .removeA⟩, ⟨.removeA, .editB⟩, ⟨.putNew, .putNew⟩,
      ⟨.putNew, .removeA⟩, ⟨.removeA, .putNew⟩, ⟨.grantReader, .deleteWorkspace⟩,
      ⟨.deleteWorkspace, .grantReader⟩, ⟨.revokeReader, .deleteWorkspace⟩,
      ⟨.deleteWorkspace, .revokeReader⟩, ⟨.grantReader, .putNew⟩, ⟨.putNew, .grantReader⟩,
      ⟨.grantReader, .editA⟩, ⟨.editA, .grantReader⟩, ⟨.grantReader, .grantReader⟩,
      ⟨.deleteWorkspace, .editA⟩, ⟨.editA, .deleteWorkspace⟩, ⟨.deleteWorkspace, .putNew⟩,
      ⟨.putNew, .deleteWorkspace⟩]
  model := fun input =>
    TransactionFence.fencedAgainst (input.later.footprint 3) (input.earlier.footprint 4)

theorem writer_fence_cases :
    writerFence.inputs.map writerFence.model =
    [false, false, true, true, true,
     true, true, false, true,
     true, true, true,
     true, true,
     true, true, true,
     false, true, true,
     true, true, true,
     true] := by native_decide

/-- One file of a digest case: its content, and the content hash production
computes for it (`sha256:` and the lowercase hex of the SHA-256 of `text`). -/
structure FileCase where
  path : String
  text : String
  hash : String
  deriving ToJson

/-- A workspace as stored. `spec` is the JSON text of the header's `spec`
field, written as a client might have written it. -/
structure Tree where
  kind : Kind
  spec : String
  tags : List String
  displayName : String
  description : String
  files : List FileCase
  deriving ToJson

structure DigestInput where
  name : String
  left : Tree
  right : Tree
  deriving ToJson

/-- Whether the two workspaces have one digest, and the bytes each digest is
the SHA-256 of (absent when the spec has no canonical form). -/
structure DigestOutput where
  same : Bool
  left : Option String
  right : Option String
  deriving ToJson

def mainJs : FileCase :=
  ⟨"src/main.js", "export default function run(input) { return { n: input.n * 2 }; }\n",
      "sha256:d6b34c62c911145f8a5634e58159e482854baa217c7fed4e12ef0b2483d4a70d"⟩

def mainJsTripled : FileCase :=
  ⟨"src/main.js", "export default function run(input) { return { n: input.n * 3 }; }\n",
      "sha256:7635374123f84d511c61100ae02858dbafae580781d4c187f7ed30d824d72b7a"⟩

def caseJson : FileCase :=
  ⟨"tests/a.json", "{\"input\":{\"n\":2},\"expect\":{\"n\":4}}\n",
      "sha256:3e51d31a41a992b03b54bc8ba2bac0c644fe4f8da9c4416f96b7eebda2d6a1f3"⟩

def utilJs : FileCase :=
  ⟨"src/util.js", "export const twice = (n) => n * 2;\n",
      "sha256:737c671de099c97a1bfbac7dae769739563625ebf2148571e25d7ead280797de"⟩

def pageJs : FileCase :=
  ⟨"page.js", "export default function Page() { return null; }\n",
      "sha256:0ff32b8a64b37143162074511b4a488ab7caa54732adf5760d9f025b5625f2a7"⟩

def pluginSpec : String :=
  "{\"language\":\"js\",\"entry\":\"src/main.js\",\"description\":\"Doubles n.\",\"input_schema\":{\"type\":\"object\",\"properties\":{\"n\":{\"type\":\"number\"}},\"required\":[\"n\"]}}"

def plugin : Tree :=
  { kind := .plugin, spec := pluginSpec, tags := ["ui"], displayName := "Double",
    description := "", files := [mainJs, caseJson] }

def pageTree : Tree :=
  { kind := .page, spec := "{\"entry\":\"page.js\",\"display_name\":\"Notes\"}", tags := [],
    displayName := "Notes", description := "", files := [pageJs] }

def lensSpec : String :=
  "{\"mode\":\"preset\",\"preset\":\"rename\",\"arguments\":{\"from\":\"a\",\"to\":\"b\"},\"inverse\":false,\"use\":\"view\"}"

def lens : Tree :=
  { kind := .lens, spec := lensSpec, tags := [], displayName := "Rename", description := "",
    files := [caseJson] }

def preimage (tree : Tree) : Option String :=
  (digestInput
    { kind := tree.kind, spec := tree.spec, tags := tree.tags, displayName := tree.displayName,
      description := tree.description }
    (tree.files.map fun file => ⟨file.path, file.hash⟩)).map digestPreimage

def digestCases : List DigestInput :=
  [ { name := "identical", left := plugin, right := plugin }
  , { name := "retagged", left := plugin, right := { plugin with tags := ["migration", "ui"] } }
  , { name := "renamed", left := plugin, right := { plugin with displayName := "Other" } }
  , { name := "redescribed", left := plugin, right := { plugin with description := "notes" } }
  , { name := "files_reordered", left := plugin,
      right := { plugin with files := plugin.files.reverse } }
  , { name := "spec_keys_reordered", left := plugin,
      right := { plugin with spec :=
        "{\"input_schema\":{\"type\":\"object\",\"properties\":{\"n\":{\"type\":\"number\"}},\"required\":[\"n\"]},\"description\":\"Doubles n.\",\"entry\":\"src/main.js\",\"language\":\"js\"}" } }
  , { name := "spec_nested_keys_reordered", left := plugin,
      right := { plugin with spec :=
        "{\"language\":\"js\",\"entry\":\"src/main.js\",\"description\":\"Doubles n.\",\"input_schema\":{\"required\":[\"n\"],\"properties\":{\"n\":{\"type\":\"number\"}},\"type\":\"object\"}}" } }
  , { name := "spec_whitespace", left := plugin,
      right := { plugin with spec :=
        "{\n  \"language\": \"js\",\n  \"entry\": \"src/main.js\",\n  \"description\": \"Doubles n.\",\n  \"input_schema\": { \"type\": \"object\", \"properties\": { \"n\": { \"type\": \"number\" } }, \"required\": [ \"n\" ] }\n}" } }
  , { name := "spec_default_spelled_out",
      left := { plugin with spec :=
        "{\"language\":\"js\",\"description\":\"Doubles n.\",\"input_schema\":{\"type\":\"object\",\"properties\":{\"n\":{\"type\":\"number\"}},\"required\":[\"n\"]}}" },
      right := plugin }
  , { name := "spec_value_changed", left := plugin,
      right := { plugin with spec :=
        "{\"language\":\"js\",\"entry\":\"src/main.js\",\"description\":\"Triples n.\",\"input_schema\":{\"type\":\"object\",\"properties\":{\"n\":{\"type\":\"number\"}},\"required\":[\"n\"]}}" } }
  , { name := "spec_array_reordered",
      left := { plugin with spec :=
        "{\"language\":\"js\",\"entry\":\"src/main.js\",\"description\":\"Doubles n.\",\"input_schema\":{\"type\":\"object\",\"properties\":{\"n\":{\"type\":\"number\"}},\"required\":[\"n\",\"m\"]}}" },
      right := { plugin with spec :=
        "{\"language\":\"js\",\"entry\":\"src/main.js\",\"description\":\"Doubles n.\",\"input_schema\":{\"type\":\"object\",\"properties\":{\"n\":{\"type\":\"number\"}},\"required\":[\"m\",\"n\"]}}" } }
  , { name := "spec_not_an_object", left := { plugin with spec := "[\"js\"]" }, right := plugin }
  , { name := "spec_fractional_number",
      left := { plugin with spec := "{\"language\":\"js\",\"scale\":1.5}" },
      right := { plugin with spec := "{\"language\":\"js\",\"scale\":1.5}" } }
  , { name := "spec_string_escapes",
      left := { plugin with spec :=
        "{\"language\":\"js\",\"description\":\"a\\tb\\\"c\\\\d\\be\\ff\\ng\\rh\\u0001i\\u007fj é\\u00e9 😀\",\"n\":-12}" },
      right := { plugin with spec :=
        "{ \"n\": -12, \"description\": \"a\\u0009b\\u0022c\\u005cd\\u0008e\\u000cf\\u000ag\\u000dh\\u0001i\u007fj \\u00e9é 😀\", \"language\": \"js\" }" } }
  , { name := "content_changed", left := plugin,
      right := { plugin with files := [mainJsTripled, caseJson] } }
  , { name := "path_changed", left := plugin,
      right := { plugin with files := [{ mainJs with path := "src/index.js" }, caseJson] } }
  , { name := "contents_swapped", left := plugin,
      right := { plugin with files :=
        [{ caseJson with path := "src/main.js" }, { mainJs with path := "tests/a.json" }] } }
  , { name := "file_added", left := plugin,
      right := { plugin with files := plugin.files ++ [utilJs] } }
  , { name := "file_removed", left := plugin, right := { plugin with files := [mainJs] } }
  , { name := "another_kind", left := plugin, right := pageTree }
  , { name := "lens_identical", left := lens, right := lens }
  , { name := "lens_arguments_changed", left := lens,
      right := { lens with spec :=
        "{\"mode\":\"preset\",\"preset\":\"rename\",\"arguments\":{\"from\":\"a\",\"to\":\"c\"},\"inverse\":false,\"use\":\"view\"}" } }
  , { name := "lens_inverse_changed", left := lens,
      right := { lens with spec :=
        "{\"mode\":\"preset\",\"preset\":\"rename\",\"arguments\":{\"from\":\"a\",\"to\":\"b\"},\"inverse\":true,\"use\":\"view\"}" } } ]

/-- `SourceWorkspace.digestInput` and `digestPreimage` through the header and
files a workspace stores. The consumer writes each workspace, asks production
for its digest, and holds it to the model twice: the two digests are equal
exactly when `same`, and each is the SHA-256 of the model's bytes, so two
implementations cannot agree with every pair and disagree on every digest. -/
@[conformance_family]
def sameDigest : Family DigestInput DigestOutput where
  inputs := digestCases
  model := fun input =>
    let left := preimage input.left
    let right := preimage input.right
    { same := left.isSome && left == right, left, right }

theorem digest_cases :
    digestCases.map (fun input => (sameDigest.model input).same) =
    [true, true, true, true, true, true, true, true, false, false, false, false, false, true,
     false, false, false, false, false, false, true, false, false] := by native_decide

end Conformance.SourceWorkspace

namespace Conformance.SourceWorkspaceAccess

open Lean Identity.Household Identity.SourceWorkspaceAccess

/-- One document ACP holds: its resource, its id and the actor that created
it. -/
structure ObjectCase where
  resource : String
  id : String
  owner : String
  deriving ToJson

/-- One relationship. Its subject is an actor (`actor`), a document
(`subjectResource` and `subjectId`) or the holders of a relation on a
document (those and `subjectRelation`). -/
structure RelationCase where
  resource : String
  id : String
  relation : String
  actor : Option String
  subjectResource : Option String
  subjectId : Option String
  subjectRelation : Option String
  deriving ToJson

structure StateCase where
  objects : List ObjectCase
  relations : List RelationCase
  deriving ToJson

def stateCase (state : State) : StateCase :=
  { objects := state.objects.map fun object => ⟨object.resource, object.id, object.owner⟩
    relations := state.relations.filterMap fun relation =>
      match relation.subject with
      | .actor did =>
        some ⟨relation.resource, relation.id, relation.relation, some did, none, none, none⟩
      | .object resource id =>
        some ⟨relation.resource, relation.id, relation.relation, none, some resource, some id, none⟩
      | .entitySet resource id held =>
        some ⟨relation.resource, relation.id, relation.relation, none, some resource, some id,
          some held⟩
      | .wildcard => none }

def StateCase.state (state : StateCase) : State :=
  { objects := state.objects.map fun object => ⟨object.resource, object.id, object.owner⟩
    relations := state.relations.filterMap fun relation =>
      match relation.actor, relation.subjectResource, relation.subjectId, relation.subjectRelation with
      | some did, _, _, _ => some ⟨relation.resource, relation.id, relation.relation, .actor did⟩
      | none, some resource, some id, none =>
        some ⟨relation.resource, relation.id, relation.relation, .object resource id⟩
      | none, some resource, some id, some held =>
        some ⟨relation.resource, relation.id, relation.relation, .entitySet resource id held⟩
      | _, _, _, _ => none
    enrolled := [] }

/-- What happens to the home before the question is asked, through the
production operation: nothing, the workspace owner's revocation of one
reader, or the workspace's delete on a local home. -/
inductive Event where
  | none
  | revokeReader
  | deleteWorkspace
  deriving DecidableEq, Repr, ToJson

inductive Operation where
  | read
  | create
  | update
  | delete
  deriving DecidableEq, Repr, ToJson

/-- One question. `id` is the document, or for a create the parent the new
document is filed under. No actor of the fixture holds the `bypass-dac` read,
the hosting Node's own key included. -/
structure Input where
  name : String
  state : StateCase
  event : Event
  workspace : String
  files : List String
  revoked : String
  actor : String
  operation : Operation
  resource : String
  id : String
  deriving ToJson

def homeAfter (input : Input) : Home :=
  match input.event with
  | .none => { acp := input.state.state }
  | .revokeReader => { acp := afterRevoke input.state.state input.workspace input.revoked }
  | .deleteWorkspace =>
    afterDelete .retains { acp := input.state.state } input.workspace input.files

/-- What the operation observes, by a request without the bypass: a read and
a create are the policy's answer about a document that still exists and about
the gate; an update and a delete are the named permission on a document that
still exists. -/
def observed (input : Input) : Bool :=
  let home := homeAfter input
  match input.operation with
  | .read => reads false home input.actor input.resource input.id
  | .create => creates false home input.actor input.resource input.id
  | .update =>
    home.live input.resource input.id &&
      holds home.acp input.actor input.resource input.id "update"
  | .delete =>
    home.live input.resource input.id &&
      holds home.acp input.actor input.resource input.id "delete"

def question (event : Event) (revoked actor : String) (operation : Operation)
    (resource id : String) : Input :=
  { name := s!"{(toJson event).compress}_{actor}_{(toJson operation).compress}_{resource}_{id}"
    state := stateCase fixture, event, workspace := "ws", files := ["file"], revoked, actor
    operation, resource, id }

def accessCases : List Input :=
  (["author", "admin", "user", "peer", "runtime", "stranger"].flatMap fun actor =>
    [question .none "" actor .create "source_files" "ws",
      question .none "" actor .read "source_files" "file",
      question .none "" actor .update "source_files" "file",
      question .none "" actor .delete "source_files" "file",
      question .none "" actor .read "source_workspaces" "ws",
      question .none "" actor .update "source_workspaces" "ws",
      question .none "" actor .delete "source_workspaces" "ws"]) ++
  (["runtime", "user", "admin", "author", "peer", "other_runtime", "stranger"].flatMap fun actor =>
    [question .none "" actor .create "source_receipts" "node",
      question .none "" actor .read "source_receipts" "attested",
      question .none "" actor .update "source_receipts" "attested",
      question .none "" actor .delete "source_receipts" "attested",
      question .deleteWorkspace "" actor .create "source_receipts" "node",
      question .deleteWorkspace "" actor .read "source_receipts" "attested",
      question .deleteWorkspace "" actor .read "source_workspaces" "ws",
      question .deleteWorkspace "" actor .read "source_files" "file"]) ++
  (["peer", "admin", "author"].flatMap fun actor =>
    [question .revokeReader "peer" actor .read "source_workspaces" "ws",
      question .revokeReader "peer" actor .read "source_files" "file",
      question .revokeReader "peer" actor .read "source_receipts" "attested"]) ++
  [question .revokeReader "admin" "admin" .read "source_workspaces" "ws",
    question .revokeReader "admin" "admin" .read "source_receipts" "attested"]

/-- `Identity.SourceWorkspaceAccess.reads`, `creates` and the named update and
delete permissions over `Household.policy`, as operations observe them: the
single writing principal, the readers, the Node-parented receipt gate, the
hosting Node's key answering the policy, and all of it after the workspace's
delete and after a reader's revocation, each performed by the production
operation. -/
@[conformance_family]
def access : Family Input Bool where
  inputs := accessCases
  model := observed

structure DeleteInput where
  name : String
  state : StateCase
  workspace : String
  files : List String
  actor : String
  deriving ToJson

/-- What the delete answered, whether the workspace is still there, and which
of the fixture's actors read the receipt `attested` afterwards. -/
structure DeleteOutput where
  result : DeleteResult
  live : Bool
  receiptReaders : List String
  deriving ToJson

def deleteCases : List DeleteInput :=
  ["author", "user", "admin", "peer", "runtime", "stranger"].map fun actor =>
    ⟨s!"{actor}_deletes", stateCase fixture, "ws", ["file"], actor⟩

/-- `Identity.SourceWorkspaceAccess.workspaceDelete` and `afterDelete`: the
workspace's delete performed by each actor of the fixture through the
production operation, the Node's owner and a Node administrator who do not
own the workspace included. A delete that is not performed changes nothing;
one that is leaves no reader on the receipt. -/
@[conformance_family]
def workspaceDeletion : Family DeleteInput DeleteOutput where
  inputs := deleteCases
  model := fun input =>
    let state := input.state.state
    let result := workspaceDelete state input.actor input.workspace input.files
    let home : Home :=
      if result = .deleted then afterDelete .retains { acp := state } input.workspace input.files
      else { acp := state }
    { result
      live := home.live "source_workspaces" input.workspace
      receiptReaders := ["author", "user", "admin", "runtime", "peer", "stranger"].filter
        fun reader => reads false home reader "source_receipts" "attested" }

theorem delete_cases :
    deleteCases.map (fun input =>
      let output := workspaceDeletion.model input
      (output.result, output.live, output.receiptReaders.contains "peer")) =
    [(.deleted, false, false), (.deleted, false, false), (.deleted, false, false),
     (.refused, true, true), (.refused, true, true), (.notFound, true, true)] := by native_decide

inductive Route where
  | embedded
  | http
  deriving DecidableEq, Repr, ToJson

/-- One owner read: who is asked about (`node`), how (`route`, the endpoint's
`principal` and the `reader` named), whether that reader reads the document,
and the owner the store registered for it, absent when there is no such
document. -/
structure TrustInput where
  name : String
  node : String
  route : Route
  principal : String
  reader : String
  visible : Bool
  owner : Option String
  deriving ToJson

structure TrustOutput where
  read : OwnerRead
  attested : Bool
  deriving ToJson

def trustCases : List TrustInput :=
  [ ⟨"node_written", "runtime", .embedded, "user", "runtime", true, some "runtime"⟩
  , ⟨"owner_written", "runtime", .embedded, "user", "runtime", true, some "user"⟩
  , ⟨"other_node_written", "runtime", .embedded, "user", "runtime", true, some "other_runtime"⟩
  , ⟨"no_such_receipt", "runtime", .embedded, "user", "runtime", true, none⟩
  , ⟨"not_readable_by_the_reader", "runtime", .embedded, "user", "stranger", false,
      some "runtime"⟩
  , ⟨"other_node_reads_its_own", "other_runtime", .embedded, "other_user", "other_runtime", true,
      some "other_runtime"⟩
  , ⟨"http_user_names_the_node", "runtime", .http, "user", "runtime", true, some "runtime"⟩
  , ⟨"http_user_asks_as_itself", "runtime", .http, "user", "user", true, some "runtime"⟩
  , ⟨"http_user_owns_it", "runtime", .http, "user", "user", true, some "user"⟩ ]

/-- `Identity.SourceWorkspaceAccess.ownerObserved`, `ownerRead` and
`attestedByNode`: the embedded read as the Node tells its own receipt from
its owner's and another Node's, and a User-signed HTTP read establishes
nothing about the Node. -/
@[conformance_family]
def receiptTrust : Family TrustInput TrustOutput where
  inputs := trustCases
  model := fun input =>
    let query := match input.route with
      | .embedded => OwnerQuery.embeddedAs input.reader
      | .http => OwnerQuery.httpAs input.principal input.reader
    let read := ownerRead (ownerObserved query input.visible input.owner) input.node
    { read, attested := attestedByNode read }

theorem trust_cases :
    trustCases.map (fun input => (receiptTrust.model input).attested) =
    [true, false, false, false, false, true, false, false, false] := by native_decide

structure WriterInput where
  name : String
  state : StateCase
  workspace : String
  file : String
  deriving ToJson

def writerCases : List WriterInput :=
  [ ⟨"owner_created", stateCase fixture, "ws", "file"⟩
  , ⟨"administrator_created", stateCase administratorFileFixture, "ws", "admin_file"⟩
  , ⟨"former_administrator_created", stateCase formerAdministratorFixture, "ws", "admin_file"⟩
  , ⟨"owner_created_beside_it", stateCase formerAdministratorFixture, "ws", "file"⟩
  , ⟨"owner_not_read", stateCase formerAdministratorFixture, "ws", "unread"⟩
  , ⟨"deleted_and_created_again",
      stateCase (recreated formerAdministratorFixture "admin_file" "author"), "ws", "admin_file"⟩ ]

/-- `Identity.SourceWorkspaceAccess.fileWriterCurrent`: the snapshot builds a
file only while its owner, read as the Node, still updates the workspace. -/
@[conformance_family]
def fileWriterTrust : Family WriterInput Bool where
  inputs := writerCases
  model := fun input => fileWriterCurrent input.state.state input.file input.workspace

theorem writer_cases :
    writerCases.map fileWriterTrust.model = [true, true, false, true, false, true] := by
  native_decide

end Conformance.SourceWorkspaceAccess

namespace Conformance.Scratch

open Lean _root_.Scratch

structure SettleInput where
  raised : Nat
  settled : Nat
  seen : Nat
  staysDue : Bool
  deriving ToJson

structure SettleOutput where
  settled : Nat
  due : Bool
  deriving ToJson

/-- `Scratch.Request.settle`: a pass's last step on the request it read, over
a pass that decided and one that stays due, with nothing raised since its
read, with a request raised since, and after another pass settled more. -/
@[conformance_family]
def requestSettled : Family SettleInput SettleOutput where
  inputs :=
    [⟨1, 0, 1, false⟩, ⟨1, 0, 1, true⟩, ⟨2, 0, 1, false⟩, ⟨2, 0, 1, true⟩, ⟨3, 2, 1, false⟩,
      ⟨3, 3, 2, false⟩, ⟨3, 1, 3, false⟩, ⟨0, 0, 0, false⟩, ⟨5, 2, 2, true⟩]
  model := fun input =>
    let request := (Request.mk input.raised input.settled).settle input.seen input.staysDue
    { settled := request.settled, due := request.due }

theorem request_cases :
    requestSettled.inputs.map (fun input => (requestSettled.model input).due) =
    [false, true, true, true, true, false, false, false, true] := by native_decide

end Conformance.Scratch
