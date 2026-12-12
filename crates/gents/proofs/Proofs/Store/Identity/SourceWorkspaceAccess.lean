import Proofs.Store.Identity.Household

/-!
# Source workspace access

The access rules of the three source-workspace collections, stated over their
resources in the household policy (`Household.policy`).

`source_workspaces` is the authoring unit: its parent is the Node, its creator
owns it, and `reader` is the only relation that grants anything. Decision:
`reader` is managed by the workspace's owner and, through `reader_manager`,
by the Node's owner and administrators, so whoever the policy lets delete the
workspace can also withdraw its readers, which the delete must
(`deletesWorkspace`, `whoever_holds_delete_performs_the_delete`). The
workspace's creator writes `reader_manager` with the header. It is named by
no permission, and its holders already read the workspace through the Node
(`a_reader_manager_grants_no_permission`). Decision: a workspace has
one writing principal. `update` names no relation, so only the workspace's
owner and whoever updates the Node (its owner and administrators) change the
header or its files; there is no co-author relation to revoke, because a
co-author would natively own the files it created and keep them after its
grant was withdrawn (`a_coauthor_would_keep_the_files_it_created`).

`source_files` are the workspace's files. Their parent is the workspace, bound
through an `@immutable` relation field, and their create gate is
`parent->update`, so a file is filed under a workspace only by whoever may
write that workspace. A file's creator owns it. Decision: the build trusts a
file only while its owner still holds `update` on the workspace
(`fileWriterCurrent`), so an administrator removed from the Node no longer
contributes source through files they created earlier.

`source_receipts` are what a Node attests about a build, an install or a
retirement. Decision: their parent is the Node, not the workspace, and their
create gate is the Node's `attest`, so no workspace owner can withdraw the
Node's ability to attest and no deletion of the workspace can
(`the_receipt_gate_survives_its_workspace`; the gate through the workspace is
`a_workspace_parented_gate_can_be_withdrawn`). The workspace is named by the
unbound `workspace` relation, written in the receipt's transaction while the
workspace exists, and by the receipt's immutable `_workspaceID` always. A
receipt is read through the Node and through its workspace; `update` names no
relation and every field is immutable; delete is the Node's delete.

`attestor` on a Node names who attests for it: the Node's own key, granted by
the Node's owner when the Node is published. No relation manages it and only
`attest` names it, so it grants nothing else
(`an_attestor_grants_only_attest`). The Node's owner holds `attest` natively,
so the gate alone does not make a receipt the Node's: the installer trusts a
receipt only when its owner is this runtime's Node (`receiptAttestedBy`).

What this module states is the named document permission: what document ACP
answers for an actor whose request holds no `bypass-dac` read. That is every
actor of a home's source documents: a managed Agent's request denies itself
the bypass (`Household.readObserved`), and the Node's own key is not granted
it (`GrantSets.node_runtime_does_not_read_past_dac`). What an operation
observes also depends on whether the document still exists; `reads` and
`creates` state that, and what a request holding the bypass would observe.
-/

namespace Identity.SourceWorkspaceAccess

open Identity.Household

/-- The source resources of the household policy. -/
def sourceResourceNames : List String := ["source_workspaces", "source_files", "source_receipts"]

def holds (state : State) (actor resource id permission : String) : Bool :=
  allowedIn policy 5 state actor resource id permission

def createAllowed (state : State) (actor resource parentResource parentId : String) : Bool :=
  gatedCreateAllowed policy state actor resource parentResource parentId

/-- The resource a gated document's parent belongs to: the one type of the
relation its create gate reads. The SDL binds that relation to an `@immutable`
relation field, which must target the collection of this resource. -/
def gateParent (definitions : List ResourceDefinition) (resource : String) : Option String :=
  (definitions.find? (·.name == resource)).bind fun definition =>
    definition.create.bind fun (relation, _) =>
      (definition.relations.find? (·.name == relation)).bind fun bound =>
        match bound.types with
        | [parent] => some parent
        | _ => none

/-- A file is filed under a workspace and a receipt under a Node, by the
policy's own relation types. -/
theorem the_gates_name_their_parents :
    sourceResourceNames.map (gateParent policy) =
      [none, some "source_workspaces", some "nodes"] := by native_decide

/-- A create of a gated document under the parent it names. -/
def createUnder (state : State) (actor resource parentId : String) : Bool :=
  match gateParent policy resource with
  | some parentResource => createAllowed state actor resource parentResource parentId
  | none => true

/-- A Node owned by `user`, administered by `admin`, whose key `runtime` is its
`runtime_reader` and `attestor`. The Agent `author` created the workspace `ws`
and its file `file` and granted its `reader` to `peer` and to `admin`, who
also reads through the Node. `attested` is a receipt the Node wrote about
`ws`; `user_written` is one the Node's owner wrote; `foreign` is one another
Node's key wrote about the same workspace and that replicated here. -/
def fixture : State :=
  { objects := [⟨"nodes", "node", "user"⟩, ⟨"nodes", "other_node", "other_user"⟩,
      ⟨"source_workspaces", "ws", "author"⟩, ⟨"source_files", "file", "author"⟩,
      ⟨"source_receipts", "attested", "runtime"⟩,
      ⟨"source_receipts", "user_written", "user"⟩,
      ⟨"source_receipts", "foreign", "other_runtime"⟩],
    relations := [⟨"nodes", "node", "administrator", .actor "admin"⟩,
      ⟨"nodes", "node", "runtime_reader", .actor "runtime"⟩,
      ⟨"nodes", "node", "attestor", .actor "runtime"⟩,
      ⟨"nodes", "other_node", "attestor", .actor "other_runtime"⟩,
      ⟨"source_workspaces", "ws", "parent", .object "nodes" "node"⟩,
      ⟨"source_workspaces", "ws", "reader_manager", .entitySet "nodes" "node" "owner"⟩,
      ⟨"source_workspaces", "ws", "reader_manager", .entitySet "nodes" "node" "administrator"⟩,
      ⟨"source_workspaces", "ws", "reader", .actor "peer"⟩,
      ⟨"source_workspaces", "ws", "reader", .actor "admin"⟩,
      ⟨"source_files", "file", "parent", .object "source_workspaces" "ws"⟩,
      ⟨"source_receipts", "attested", "parent", .object "nodes" "node"⟩,
      ⟨"source_receipts", "attested", "workspace", .object "source_workspaces" "ws"⟩,
      ⟨"source_receipts", "user_written", "parent", .object "nodes" "node"⟩,
      ⟨"source_receipts", "user_written", "workspace", .object "source_workspaces" "ws"⟩,
      ⟨"source_receipts", "foreign", "parent", .object "nodes" "other_node"⟩,
      ⟨"source_receipts", "foreign", "workspace", .object "source_workspaces" "ws"⟩],
    enrolled := [] }

/-- How a document ACP provider treats the object of a deleted document.

External premise (the pinned defradb.rs, `write/autocommit/helpers.rs`
`archive_deleted_doc`): the local engine keeps a deleted document's ACP
object, its owner and its relationships, which go on deciding who reads the
history the node retains, and a later revocation still applies. A remote
provider that archives on delete (vera.rs) reads the object as missing
afterwards. Neither removes a relationship another document holds towards the
deleted one. -/
inductive DeleteSemantics where
  | retains
  | archives
  deriving DecidableEq, Repr

/-- A home's source documents: what document ACP holds, and which registered
documents no longer exist. Whether a document exists and whether ACP still
holds its object are different facts. -/
structure Home where
  acp : State
  gone : List (String × String) := []

def Home.live (home : Home) (resource id : String) : Bool :=
  !home.gone.contains (resource, id) &&
    home.acp.objects.any fun object => object.resource == resource && object.id == id

/-- The state after one actor's `reader` of a workspace is withdrawn. -/
def afterRevoke (state : State) (workspace actor : String) : State :=
  { state with
    relations := state.relations.filter fun relation =>
      !(relation.resource == "source_workspaces" && relation.id == workspace &&
        relation.relation == "reader" && relation.subject == .actor actor) }

/-- The home after the workspace's header and files are deleted and nothing
else is done: no relationship is withdrawn. -/
def afterBareDelete (semantics : DeleteSemantics) (home : Home) (workspace : String)
    (files : List String) : Home :=
  let documents := ("source_workspaces", workspace) :: files.map (("source_files", ·))
  { acp := match semantics with
      | .retains => home.acp
      | .archives =>
        { home.acp with
          objects := home.acp.objects.filter fun object =>
            !documents.contains (object.resource, object.id) }
    gone := documents ++ home.gone }

/-- The workspace's delete. Decision: the deleting transaction withdraws every
`reader` of the workspace before it deletes the header and the files, because
a local delete keeps the workspace's object and a reader left on it would go
on reading the workspace's receipts (`a_bare_delete_leaves_readers_reading`).
Every reader is withdrawn, one granted while the delete runs included: a
grant writes the header, so the delete's transaction is ordered against it
(`SourceWorkspace.a_delete_misses_no_reader_change`). -/
def afterDelete (semantics : DeleteSemantics) (home : Home) (workspace : String)
    (files : List String) : Home :=
  afterBareDelete semantics
    { home with
      acp := { home.acp with
        relations := home.acp.relations.filter fun relation =>
          !(relation.resource == "source_workspaces" && relation.id == workspace &&
            relation.relation == "reader") } }
    workspace files

def fixtureHome : Home := { acp := fixture }

/-- Whether `actor` grants and withdraws a `reader` of the workspace: its
owner, and whoever holds its `reader_manager` (`Household.mayManage`). -/
def managesReaders (state : State) (actor workspace : String) : Bool :=
  mayManage state actor ⟨"source_workspaces", workspace, "reader", .wildcard⟩

/-- Whether `actor` performs the workspace's delete (`afterDelete`): it
withdraws every `reader`, writes the header, and deletes the header and each
file. An actor that lacks any of these performs none of it: the delete is one
transaction. -/
def deletesWorkspace (state : State) (actor workspace : String) (files : List String) : Bool :=
  managesReaders state actor workspace &&
    holds state actor "source_workspaces" workspace "update" &&
    holds state actor "source_workspaces" workspace "delete" &&
    files.all fun file => holds state actor "source_files" file "delete"

/-- What the workspace's delete answers an actor. -/
inductive DeleteResult where
  | deleted
  | notFound
  | refused
  deriving DecidableEq, Repr

/-- Whether a delete confirmation presents the exact non-empty content-bound
digest of the workspace tree observed inside the deleting transaction. Decision:
an empty expected digest or any mismatch refuses the delete so a stale preview
or an unpreviewed delete never removes a changed workspace. -/
def deleteDigestAdmitted (expectedDigest currentDigest : String) : Bool :=
  expectedDigest != "" && expectedDigest == currentDigest

theorem deleteDigestAdmitted_iff (expectedDigest currentDigest : String) :
    deleteDigestAdmitted expectedDigest currentDigest = true ↔
      expectedDigest ≠ "" ∧ expectedDigest = currentDigest := by
  unfold deleteDigestAdmitted
  simp [Bool.and_eq_true]

/-- An actor that does not read the workspace is told there is none; one that
reads it and may not delete it is refused; nothing changes for either. -/
def workspaceDelete (state : State) (actor workspace : String) (files : List String) :
    DeleteResult :=
  if !holds state actor "source_workspaces" workspace "read" then .notFound
  else if deletesWorkspace state actor workspace files then .deleted
  else .refused

/-- The policy's `delete` and the delete operation name the same actors: the
workspace's owner and the Node's owner and administrators. A reader and the
Node's key read the workspace and are refused; a stranger finds none. -/
theorem whoever_holds_delete_performs_the_delete :
    (["author", "user", "admin", "peer", "runtime", "stranger"].map fun actor =>
      (holds fixture actor "source_workspaces" "ws" "delete",
       deletesWorkspace fixture actor "ws" ["file"],
       workspaceDelete fixture actor "ws" ["file"])) =
    [(true, true, .deleted), (true, true, .deleted), (true, true, .deleted),
     (false, false, .refused), (false, false, .refused), (false, false, .notFound)] := by
  native_decide

/-- The fixture whose workspace was created without `reader_manager`. -/
def unmanagedFixture : State :=
  { fixture with
    relations := fixture.relations.filter (·.relation != "reader_manager") }

/-- Why the workspace's creator writes `reader_manager`: without it the Node's
owner and administrators hold the policy's `delete` and cannot withdraw a
reader, so they could delete the header only by leaving its readers on the
receipts (`a_bare_delete_leaves_readers_reading`). -/
theorem without_reader_manager_only_the_owner_deletes :
    (["author", "user", "admin"].map fun actor =>
      (holds unmanagedFixture actor "source_workspaces" "ws" "delete",
       workspaceDelete unmanagedFixture actor "ws" ["file"])) =
    [(true, .deleted), (true, .refused), (true, .refused)] := by native_decide

/-- `reader_manager` is named by no permission and manages `reader` alone, and
whoever manages a workspace's readers already reads the workspace, its files
and its receipts. -/
theorem a_reader_manager_grants_no_permission :
    policy.all (fun resource =>
      resource.permissions.all (fun permission =>
        !(resource.name == "source_workspaces" &&
          permission.relations.contains "reader_manager")) &&
      resource.relations.all (fun relation =>
        !(resource.name == "source_workspaces" && relation.name == "reader_manager") ||
          relation.manages == ["reader"])) = true ∧
    (["author", "user", "admin", "peer", "runtime", "stranger"].all fun actor =>
      !managesReaders fixture actor "ws" ||
        (holds fixture actor "source_workspaces" "ws" "read" &&
          holds fixture actor "source_files" "file" "read" &&
          holds fixture actor "source_receipts" "attested" "read")) = true := by
  native_decide

/-- What a read observes: nothing of a document that no longer exists;
otherwise the bypass or the named permission (`Household.readObserved`). -/
def reads (bypass : Bool) (home : Home) (actor resource id : String) : Bool :=
  home.live resource id && readObserved bypass (holds home.acp actor resource id "read")

/-- What a create observes under the parent it names.

External premise (the pinned defradb.rs, `write/create/gate.rs` `create_gate`
and `write/autocommit/helpers.rs` `register_created_doc`): the local engine
skips the create gate of a request that holds the `bypass-dac` read; every
other request is decided by the gate. -/
def creates (bypass : Bool) (home : Home) (actor resource parentId : String) : Bool :=
  bypass || createUnder home.acp actor resource parentId

/-- Only the workspace's owner and whoever updates the Node write its files:
they pass the file create gate and update and delete a file. A reader, the
Node's key and a stranger do none of it. -/
theorem only_the_owner_and_node_administration_write_files :
    (["author", "user", "admin", "peer", "runtime", "stranger"].map fun actor =>
      (createUnder fixture actor "source_files" "ws",
       holds fixture actor "source_workspaces" "ws" "update",
       holds fixture actor "source_files" "file" "update",
       holds fixture actor "source_files" "file" "delete")) =
    [(true, true, true, true), (true, true, true, true), (true, true, true, true),
     (false, false, false, false), (false, false, false, false),
     (false, false, false, false)] := by native_decide

/-- Whoever reads the workspace reads its files and its receipts; a stranger
reads nothing. -/
theorem workspace_readers_read_its_files_and_receipts :
    (["author", "user", "admin", "runtime", "peer", "stranger"].map fun actor =>
      (holds fixture actor "source_workspaces" "ws" "read",
       holds fixture actor "source_files" "file" "read",
       holds fixture actor "source_receipts" "attested" "read")) =
    [(true, true, true), (true, true, true), (true, true, true), (true, true, true),
     (true, true, true), (false, false, false)] := by native_decide

/-- The receipt create gate is the Node's `attest`: the Node's key and the
Node's owner pass it. The workspace's owner, its reader, a Node administrator
and a stranger do not, and neither does another Node's key. -/
theorem only_the_attestor_and_the_node_owner_pass_the_receipt_gate :
    (["runtime", "user", "author", "peer", "admin", "other_runtime", "stranger"].map fun actor =>
      createUnder fixture actor "source_receipts" "node") =
    [true, true, false, false, false, false, false] := by native_decide

/-- The hosting Node's own key answers the policy on its node, like every
other actor: it reads a workspace's documents only through its
`runtime_reader`, and files nothing under a workspace. Decision: the Node
attests through `attestor` and reads through `runtime_reader`; it is not
granted the `bypass-dac` read (`GrantSets.node_runtime_does_not_read_past_dac`),
which alone would read a document it holds no read on and pass a gate it does
not hold. -/
theorem the_hosting_nodes_key_answers_the_policy :
    let unshared : Home := { acp := { fixture with
      relations := fixture.relations.filter (·.relation != "runtime_reader") } }
    (reads false fixtureHome "runtime" "source_files" "file",
     reads false unshared "runtime" "source_files" "file",
     creates false fixtureHome "runtime" "source_files" "ws",
     creates false fixtureHome "runtime" "source_receipts" "node",
     reads true unshared "runtime" "source_files" "file",
     creates true fixtureHome "runtime" "source_files" "ws") =
      (true, false, false, true, true, true) := by native_decide

/-- What a receipt's fields admit.

External premise (the `SourceReceipt` SDL and defradb.rs): a field marked
`@immutable` refuses every update that names it, whoever signs it, the
document's owner included. -/
structure ReceiptSchema where
  mutableFields : List String
  deriving DecidableEq, Repr

/-- Decision: every field of a receipt is `@immutable`. -/
def receiptSchema : ReceiptSchema := ⟨[]⟩

/-- Whether an update by `actor` changes a receipt: ACP lets it through and a
field takes it. -/
def changesReceipt (schema : ReceiptSchema) (state : State) (actor receipt : String) : Bool :=
  holds state actor "source_receipts" receipt "update" && !schema.mutableFields.isEmpty

/-- `update` names no relation, so document ACP lets exactly one actor update
a receipt: its owner, the Node's own key `runtime`. The Node's deleters delete
it; the workspace's owner and reader do neither. -/
theorem acp_lets_only_its_owner_update_a_receipt :
    (["runtime", "author", "peer", "admin", "user", "stranger"].map fun actor =>
      (holds fixture actor "source_receipts" "attested" "update",
       holds fixture actor "source_receipts" "attested" "delete")) =
    [(true, true), (false, false), (false, false), (false, true), (false, true),
     (false, false)] := by native_decide

/-- A receipt is changed by nobody, its owner included: every field is
immutable. The policy alone would not say so: with one mutable field the
Node's key rewrites what it attested. -/
theorem a_receipt_is_changed_by_nobody :
    (["runtime", "author", "peer", "admin", "user", "stranger"].all fun actor =>
      !changesReceipt receiptSchema fixture actor "attested") = true ∧
    changesReceipt ⟨["outcome"]⟩ fixture "runtime" "attested" = true := by native_decide

/-- After the workspace is deleted the Node's key still passes the receipt
gate, under either provider, so the retirement and an install that published
before the deletion are both attested. -/
theorem the_receipt_gate_survives_its_workspace :
    ([DeleteSemantics.retains, .archives].map fun semantics =>
      createUnder (afterDelete semantics fixtureHome "ws" ["file"]).acp "runtime"
        "source_receipts" "node") = [true, true] := by native_decide

/-- A receipt outlives its workspace: it still exists and the Node's readers
still read it, under either provider. The workspace and its file are read by
nobody: they no longer exist, whatever ACP still holds. -/
theorem a_receipt_outlives_its_workspace :
    ([DeleteSemantics.retains, .archives].map fun semantics =>
      let home := afterDelete semantics fixtureHome "ws" ["file"]
      (["admin", "user", "runtime"].map fun actor =>
        reads false home actor "source_receipts" "attested",
       ["author", "user", "runtime"].map fun actor =>
        reads false home actor "source_workspaces" "ws" ||
          reads false home actor "source_files" "file")) =
    [([true, true, true], [false, false, false]),
     ([true, true, true], [false, false, false])] := by native_decide

/-- Who reads a receipt through its deleted workspace. The withdrawn reader
`peer` reads none under either provider. The workspace's former owner
`author` still reads it on a local home, whose ACP keeps the workspace's
object and its owner, and no longer under a provider that archives it. -/
theorem who_reads_a_receipt_through_a_deleted_workspace :
    ([DeleteSemantics.retains, .archives].map fun semantics =>
      ["author", "peer"].map fun actor =>
        reads false (afterDelete semantics fixtureHome "ws" ["file"]) actor "source_receipts"
          "attested") = [[true, false], [false, false]] := by native_decide

/-- Why the delete withdraws the readers: without that, a local home's reader
goes on reading the deleted workspace's receipts. -/
theorem a_bare_delete_leaves_readers_reading :
    ([DeleteSemantics.retains, .archives].map fun semantics =>
      reads false (afterBareDelete semantics fixtureHome "ws" ["file"]) "peer" "source_receipts"
        "attested") = [true, false] := by native_decide

/-- A local delete changes nothing document ACP holds: every named permission
answers as before, the file gate included. A file is therefore kept out of a
deleted workspace by the writer's read of the header, not by the gate. -/
theorem a_local_bare_delete_changes_no_named_permission :
    (afterBareDelete .retains fixtureHome "ws" ["file"]).acp.objects.length =
      fixture.objects.length ∧
    (afterBareDelete .retains fixtureHome "ws" ["file"]).acp.relations = fixture.relations ∧
    createUnder (afterBareDelete .retains fixtureHome "ws" ["file"]).acp "author" "source_files"
      "ws" = true := by
  refine ⟨rfl, rfl, ?_⟩
  native_decide

/-- The first design gated a receipt through its workspace: the parent was the
workspace and the gate its `attest`, held by the Node as the workspace's
`runtime_writer`. -/
def workspaceParentedPolicy : List ResourceDefinition :=
  policy.filter (fun resource => !sourceResourceNames.contains resource.name) ++
  [ { name := "source_workspaces"
      relations := [⟨"parent", ["nodes"], []⟩, ⟨"runtime_writer", ["actor"], []⟩]
      permissions := [permission "read" ["runtime_writer"] [("parent", "read")],
        permission "attest" ["runtime_writer"] []] }
  , { name := "source_receipts"
      relations := [⟨"parent", ["source_workspaces"], []⟩]
      permissions := [permission "read" [] [("parent", "read")]]
      create := some ("parent", "attest") } ]

/-- Where a receipt's create gate reads its authority. -/
inductive ReceiptParent where
  | node
  | workspace
  deriving DecidableEq, Repr

/-- Whether the Node's key passes the receipt create gate, by where the gate
is: evaluated over the policy of that design. `workspaceRegistered` is
whether ACP still holds the workspace's object (a local delete keeps it, an
archiving provider does not); `writerGranted` is whether the workspace's
owner has left the Node its `runtime_writer`, a relation only the
workspace-parented design has. -/
def nodePassesReceiptGate (parent : ReceiptParent) (workspaceRegistered writerGranted : Bool) :
    Bool :=
  let workspace : List Object :=
    if workspaceRegistered then [⟨"source_workspaces", "ws", "author"⟩] else []
  match parent with
  | .node =>
    gatedCreateAllowed policy
      { objects := ⟨"nodes", "node", "user"⟩ :: workspace,
        relations := [⟨"nodes", "node", "attestor", .actor "runtime"⟩,
          ⟨"source_workspaces", "ws", "parent", .object "nodes" "node"⟩],
        enrolled := [] }
      "runtime" "source_receipts" "nodes" "node"
  | .workspace =>
    gatedCreateAllowed workspaceParentedPolicy
      { objects := ⟨"nodes", "node", "user"⟩ :: workspace,
        relations := ⟨"source_workspaces", "ws", "parent", .object "nodes" "node"⟩ ::
          (if writerGranted then [⟨"source_workspaces", "ws", "runtime_writer", .actor "runtime"⟩]
           else []),
        enrolled := [] }
      "runtime" "source_receipts" "source_workspaces" "ws"

/-- The Node-parented gate asks nothing of the workspace. -/
theorem the_node_gate_asks_nothing_of_the_workspace (workspaceRegistered writerGranted : Bool) :
    nodePassesReceiptGate .node workspaceRegistered writerGranted = true := by
  cases workspaceRegistered <;> cases writerGranted <;> native_decide

/-- Gated through the workspace, the Node attests only while ACP holds the
workspace's object and its owner leaves the Node its grant. A local delete
alone does not close that gate; an archiving provider's delete does, and so
does the workspace's owner at any time, which refuses the retirement receipt
and the receipt of an install that published first. -/
theorem a_workspace_parented_gate_can_be_withdrawn (workspaceRegistered writerGranted : Bool) :
    nodePassesReceiptGate .workspace workspaceRegistered writerGranted =
      (workspaceRegistered && writerGranted) := by
  cases workspaceRegistered <;> cases writerGranted <;> native_decide

/-- The receipt create gate of the household policy, as an actor meets it:
`attestor` is whether the Node's owner has granted the actor the Node's
`attestor`, and `workspaceRegistered` whether ACP holds the workspace the
receipt names.

Decision: no home deploys `workspaceParentedPolicy`. Its gate is a design
this module compares against (`a_workspace_parented_gate_can_be_withdrawn`)
and a configuration of `tla/SourceWorkspaceInstall.tla`; what production
decides, and a home replays, is this gate. -/
def passesReceiptGate (attestor workspaceRegistered : Bool) : Bool :=
  let workspace : List Object :=
    if workspaceRegistered then [⟨"source_workspaces", "ws", "author"⟩] else []
  gatedCreateAllowed policy
    { objects := ⟨"nodes", "node", "user"⟩ :: workspace,
      relations := ⟨"source_workspaces", "ws", "parent", .object "nodes" "node"⟩ ::
        (if attestor then [⟨"nodes", "node", "attestor", .actor "gatekeeper"⟩] else []),
      enrolled := [] }
    "gatekeeper" "source_receipts" "nodes" "node"

/-- The gate is the Node's `attest` and nothing about the workspace. -/
theorem the_receipt_gate_is_the_nodes_attest (attestor workspaceRegistered : Bool) :
    passesReceiptGate attestor workspaceRegistered = attestor := by
  cases attestor <;> cases workspaceRegistered <;> native_decide

/-- Under the Node, the Node's key passes as any attestor does. -/
theorem the_node_passes_as_an_attestor (workspaceRegistered writerGranted : Bool) :
    nodePassesReceiptGate .node workspaceRegistered writerGranted =
      passesReceiptGate true workspaceRegistered := by
  cases workspaceRegistered <;> cases writerGranted <;> native_decide

/-- Withdrawing `reader` withdraws what `reader` gave and nothing else. The
actor who read only as a reader reads none of the workspace, its files and
its receipts; the one who also reads through the Node goes on reading all
three. A reader never owns a document of the workspace, so ownership keeps
nothing for it. -/
theorem revoking_a_reader_withdraws_only_what_reader_gave :
    (["peer", "admin"].map fun actor =>
      let revoked := afterRevoke fixture "ws" actor
      (holds revoked actor "source_workspaces" "ws" "read",
       holds revoked actor "source_files" "file" "read",
       holds revoked actor "source_receipts" "attested" "read")) =
    [(false, false, false), (true, true, true)] := by native_decide

/-- What a read of a document's owner established. `other` is an owner that
was read and is not the one asked about; `unknown` is a read that answered
nothing, which establishes neither another owner nor absence and may answer
differently when made again. -/
inductive OwnerRead where
  | thisNode
  | other
  | unknown
  deriving DecidableEq, Repr

/-- How the owner of a document is asked for: by Node-scoped embedded access,
as a reader authenticated apart from the transaction's signer and on the
transaction's own snapshot, or over a User-signed HTTP endpoint. -/
inductive OwnerQuery where
  | embeddedAs (reader : String)
  | httpAs (principal reader : String)
  deriving DecidableEq, Repr

/-- What the store answers.

External premise (`gents-store` `document_owners_as`, `observe_document_owners`
and `http_owner_observations`; defradb.rs `owners.rs`): an owner read answers
the owner of a live document visible to its reader, or nothing. Embedded
access answers a separately authenticated reader without replacing the
transaction's actor or signer. Over HTTP the store refuses a reader that is
not the endpoint's own principal (`OwnerObservationRequiresEmbedded`), and to
that principal it discloses only whether the principal itself owns the
document. `visible` is whether the reader reads the document; the hosting
Node's key reads every document on its node (`Household.readObserved`). -/
def ownerObserved (query : OwnerQuery) (visible : Bool) (owner : Option String) : Option String :=
  match query with
  | .embeddedAs _ => if visible then owner else none
  | .httpAs principal reader =>
    if reader != principal || !visible then none else owner.filter (· == principal)

def ownerRead (observed : Option String) (node : String) : OwnerRead :=
  match observed with
  | none => .unknown
  | some did => if did == node then .thisNode else .other

/-- A receipt is the Node's attestation only when its owner is read and is
this runtime's Node. An owner that could not be read refuses. -/
def attestedByNode : OwnerRead → Bool
  | .thisNode => true
  | .other => false
  | .unknown => false

theorem an_unread_owner_never_attests (node : String) :
    attestedByNode (ownerRead none node) = false := rfl

theorem only_this_nodes_owner_attests (owner node : String) :
    attestedByNode (ownerRead (some owner) node) = true ↔ owner = node := by
  by_cases h : owner = node <;> simp [ownerRead, attestedByNode, h]

/-- A User-signed HTTP transaction never establishes the Node's attestation,
whoever owns the receipt and whichever reader it names: the store answers the
User only about the User. -/
theorem a_user_signed_http_read_never_attests (user reader node : String) (visible : Bool)
    (owner : Option String) (signer : user ≠ node) :
    attestedByNode (ownerRead (ownerObserved (.httpAs user reader) visible owner) node) =
      false := by
  cases owner with
  | none => by_cases refused : (reader != user || !visible) = true <;>
      simp [ownerObserved, refused, ownerRead, attestedByNode]
  | some did =>
    by_cases refused : (reader != user || !visible) = true
    · simp [ownerObserved, refused, ownerRead, attestedByNode]
    · by_cases same : did = user
      · subst same
        simp [ownerObserved, refused, Option.filter, ownerRead, attestedByNode, signer]
      · simp [ownerObserved, refused, Option.filter, same, ownerRead, attestedByNode]

/-- Decision: the attestation read, and the read of a file's owner, are made
by Node-scoped embedded access, as the Node, inside the publishing
transaction, whose signer stays the publisher. Read that way a visible
receipt answers its owner, so the Node's own receipt attests and another
creator's is read as `other`, not as `unknown`. A client reaches an install
through the runtime that hosts the home; a User-signed HTTP transaction of
its own cannot make this read. -/
theorem the_embedded_node_read_establishes_the_attestor (node owner : String) :
    ownerRead (ownerObserved (.embeddedAs node) true (some owner)) node =
      (if owner = node then .thisNode else .other) ∧
    ownerRead (ownerObserved (.embeddedAs node) false (some owner)) node = .unknown := by
  by_cases same : owner = node <;> simp [ownerObserved, ownerRead, same]

def receiptOwner (state : State) (receipt : String) : Option String :=
  (state.objects.find? fun object =>
    object.resource == "source_receipts" && object.id == receipt).map (·.owner)

/-- The receipt the installer trusts is one this Node owns, read as that Node
by embedded access. -/
def receiptAttestedBy (state : State) (receipt node : String) : Bool :=
  attestedByNode
    (ownerRead (ownerObserved (.embeddedAs node) true (receiptOwner state receipt)) node)

/-- The Node's own receipt is trusted. One its owner wrote, one another Node
wrote and one that does not exist are not, although the first passed the
create gate. -/
theorem only_the_nodes_own_receipt_is_trusted :
    (["attested", "user_written", "foreign", "missing"].map fun receipt =>
      receiptAttestedBy fixture receipt "runtime") = [true, false, false, false] := by
  native_decide

/-- Whether the build trusts a file: its owner, as read, holds `update` on the
workspace now. An owner the read does not establish is not trusted.

External premise: both the owner read and the question whether that owner
holds `update` are asked by Node-scoped embedded access, on the snapshot's
transaction; a User-signed HTTP transaction can ask neither about another
DID.

Decision: the trust is decided where the tree is snapshotted, at the build.
An install publishes what that build attested and does not ask again: a
writer removed after the build wrote, while it was a writer, what was
built. -/
def fileWriterTrusted (state : State) (workspace : String) (owner : Option String) : Bool :=
  match owner with
  | none => false
  | some did => holds state did "source_workspaces" workspace "update"

def fileOwner (state : State) (file : String) : Option String :=
  (state.objects.find? fun object =>
    object.resource == "source_files" && object.id == file).map (·.owner)

def fileWriterCurrent (state : State) (file workspace : String) : Bool :=
  fileWriterTrusted state workspace (fileOwner state file)

/-- The fixture with a second file `admin_file` that the administrator `admin`
created, and the same after `admin` is removed from the Node's administrators. -/
def administratorFileFixture : State :=
  { fixture with
    objects := ⟨"source_files", "admin_file", "admin"⟩ :: fixture.objects
    relations := ⟨"source_files", "admin_file", "parent", .object "source_workspaces" "ws"⟩ ::
      fixture.relations }

def formerAdministratorFixture : State :=
  { administratorFileFixture with
    relations := administratorFileFixture.relations.filter fun relation =>
      !(relation.resource == "nodes" && relation.relation == "administrator") }

/-- Why a workspace has one writing principal. A document's creator owns it
and holds every permission on it, so an actor who could once write the
workspace keeps the file it created after losing that ability: it still
updates the file, and creates no new one. -/
theorem a_coauthor_would_keep_the_files_it_created :
    (holds formerAdministratorFixture "admin" "source_workspaces" "ws" "update",
     createUnder formerAdministratorFixture "admin" "source_files" "ws",
     holds formerAdministratorFixture "admin" "source_files" "admin_file" "update") =
    (false, false, true) := by native_decide

/-- The build trusts that file while its creator administers the Node and
refuses it afterwards; a file the workspace's owner created stays trusted. A
file whose owner cannot be read is not trusted. -/
theorem a_former_writers_file_is_not_trusted :
    (fileWriterCurrent administratorFileFixture "admin_file" "ws",
     fileWriterCurrent formerAdministratorFixture "admin_file" "ws",
     fileWriterCurrent formerAdministratorFixture "file" "ws",
     fileWriterCurrent formerAdministratorFixture "unread" "ws") =
    (true, false, true, false) := by native_decide

/-- The state after a file is deleted and created again by `writer` under the
same workspace. -/
def recreated (state : State) (file writer : String) : State :=
  { state with
    objects := ⟨"source_files", file, writer⟩ ::
      state.objects.filter fun object =>
        !(object.resource == "source_files" && object.id == file) }

/-- How an untrusted file is repaired. Writing new content into it changes no
owner, and ownership is permanent, so the file stays untrusted whatever is
put in it. Deleting it and creating it again, by a current writer, makes that
writer its owner: the repair is a delete and then a create, which the
workspace's owner may do because it updates the workspace. -/
theorem an_untrusted_file_is_repaired_by_delete_and_create :
    (fileWriterCurrent formerAdministratorFixture "admin_file" "ws",
     holds formerAdministratorFixture "author" "source_files" "admin_file" "delete",
     createUnder formerAdministratorFixture "author" "source_files" "ws",
     fileWriterCurrent (recreated formerAdministratorFixture "admin_file" "author") "admin_file"
       "ws") = (false, true, true, true) := by native_decide

private def namesResource (type resource : String) : Bool :=
  type == resource || type.startsWith (resource ++ "->")

/-- Holding a permission on a source document reaches nothing else: only the
two child resources name `source_workspaces`, and no resource names
`source_files` or `source_receipts`. -/
theorem source_resources_are_reached_only_by_their_children :
    policy.all (fun resource => resource.relations.all fun relation =>
      relation.types.all fun type =>
        !(namesResource type "source_files" || namesResource type "source_receipts") &&
        (!namesResource type "source_workspaces" ||
          resource.name == "source_files" || resource.name == "source_receipts")) = true := by
  native_decide

/-- `attestor` is named by `attest` alone and managed by no relation, so only
the Node's owner grants it and holding it gives no other permission. -/
theorem an_attestor_grants_only_attest :
    policy.all (fun resource =>
      resource.permissions.all (fun permission =>
        !permission.relations.contains "attestor" ||
          (resource.name == "nodes" && permission.name == "attest")) &&
      resource.relations.all (fun relation => !relation.manages.contains "attestor")) = true := by
  native_decide

/-- The policy holds each source resource once, and the Node gains exactly
the `attestor` relation and the `attest` permission that names it: no other
permission of the Node, and no relation's `manages`, mentions `attestor`. -/
theorem the_policy_holds_the_source_resources_and_the_attestor :
    sourceResourceNames.all (fun name => (policy.filter (·.name == name)).length == 1) = true ∧
    ((policy.find? (·.name == "nodes")).any fun node =>
      node.relations.contains ⟨"attestor", ["actor"], []⟩ &&
        node.permissions.contains (permission "attest" ["attestor"] []) &&
        (node.permissions.filter (·.relations.contains "attestor")).length == 1 &&
        node.create == none) = true := by
  native_decide

/-- The transport policy of a v2 home makes its own addition to the Node and
leaves the source resources as the household policy has them: the Node carries
both additions, and the source rules decide for every actor of the fixture as
they do over the household policy. -/
theorem the_source_rules_decide_alike_over_the_transport_policy :
    ((transportV2Policy.filter fun resource => sourceResourceNames.contains resource.name) ==
      policy.filter fun resource => sourceResourceNames.contains resource.name) = true ∧
    ((transportV2Policy.find? (·.name == "nodes")).any fun node =>
      node.relations.any (·.name == "transport_publisher") &&
        node.relations.any (·.name == "attestor") &&
        node.permissions.any (·.name == "attest")) = true ∧
    (["author", "admin", "user", "peer", "runtime", "other_runtime", "stranger"].all fun actor =>
      (gatedCreateAllowed transportV2Policy fixture actor "source_receipts" "nodes"
          "node" == createUnder fixture actor "source_receipts" "node") &&
        (gatedCreateAllowed transportV2Policy fixture actor "source_files"
          "source_workspaces" "ws" == createUnder fixture actor "source_files" "ws") &&
        [("source_workspaces", "ws"), ("source_files", "file"),
          ("source_receipts", "attested")].all fun document =>
          ["read", "update", "delete"].all fun operation =>
            allowedIn transportV2Policy 5 fixture actor document.1 document.2
              operation == holds fixture actor document.1 document.2 operation) = true := by
  native_decide

end Identity.SourceWorkspaceAccess
