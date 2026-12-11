import Proofs.Documents.SourceWorkspace
import Proofs.Store.Identity.SourceWorkspaceAccess
import Proofs.Conformance.Functions.Documents
import Proofs.Conformance.Functions.Store

/-! The hand-chosen families of the data-model and access slice. Every input
carries the whole case on the wire: the paths, the specs as stored, each
file's content with its hash, and the ACP state a case starts from. -/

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
    [true, true, true, true, true, true, true, true, false, false, false, false,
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

/-- One relationship. Its subject is an actor (`actor`) or a document
(`subjectResource` and `subjectId`). -/
structure RelationCase where
  resource : String
  id : String
  relation : String
  actor : Option String
  subjectResource : Option String
  subjectId : Option String
  deriving ToJson

structure StateCase where
  objects : List ObjectCase
  relations : List RelationCase
  deriving ToJson

def stateCase (state : State) : StateCase :=
  { objects := state.objects.map fun object => ⟨object.resource, object.id, object.owner⟩
    relations := state.relations.filterMap fun relation =>
      match relation.subject with
      | .actor did => some ⟨relation.resource, relation.id, relation.relation, some did, none, none⟩
      | .object resource id =>
        some ⟨relation.resource, relation.id, relation.relation, none, some resource, some id⟩
      | _ => none }

def StateCase.state (state : StateCase) : State :=
  { objects := state.objects.map fun object => ⟨object.resource, object.id, object.owner⟩
    relations := state.relations.filterMap fun relation =>
      match relation.actor, relation.subjectResource, relation.subjectId with
      | some did, _, _ => some ⟨relation.resource, relation.id, relation.relation, .actor did⟩
      | none, some resource, some id =>
        some ⟨relation.resource, relation.id, relation.relation, .object resource id⟩
      | _, _, _ => none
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
document is filed under. `bypass` is whether the actor's request holds the
`bypass-dac` read, as the hosting Node's own key does. -/
structure Input where
  name : String
  state : StateCase
  event : Event
  workspace : String
  files : List String
  revoked : String
  actor : String
  bypass : Bool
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

/-- What the operation observes: a read and a create answer the bypass before
the policy; an update and a delete are the named permission on a document
that still exists. -/
def observed (input : Input) : Bool :=
  let home := homeAfter input
  match input.operation with
  | .read => reads input.bypass home input.actor input.resource input.id
  | .create => creates input.bypass home input.actor input.resource input.id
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
    bypass := actor == "runtime", operation, resource, id }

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
delete permissions over `sourcePolicy`, as operations observe them: the
single writing principal, the readers, the Node-parented receipt gate, the
hosting Node's key answering its bypass, and all of it after the workspace's
delete and after a reader's revocation, each performed by the production
operation. -/
@[conformance_family]
def access : Family Input Bool where
  inputs := accessCases
  model := observed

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
