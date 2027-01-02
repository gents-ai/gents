import Proofs.Store.Identity.OwnerStaged
import Proofs.Conformance.Family
import Proofs.Conformance.DocumentAcpChoice

namespace Identity.OwnerStaged

deriving instance Lean.ToJson for Route

attribute [conformance_function] configurationGrantRoute

end Identity.OwnerStaged

namespace Conformance.OwnerStaged

open Lean Identity.Household Identity.OwnerStaged

structure RelationInput where
  path : String
  requester : String
  deriving ToJson, FromJson

/-- `direct`: the requester's own relationship change takes effect. `staged`:
the owner-staged change made for the requester takes effect. `outcome`: how
the owner-staged request is decided. -/
structure RelationOutput where
  direct : Bool
  staged : Bool
  outcome : String
  deriving ToJson

private def cursorDirect (requester : String) : Bool :=
  cursorWritable (Identity.Automation.rebindEventCursor runtimeCursor requester "cursor" "agent" "sibling")
    "sibling"

private def placementDirect (requester : String) : Bool :=
  Identity.PackPlacementReaders.readable
    (Identity.PackPlacementReaders.install agentPlacement requester [] ["writer"]) "writer"

private def selectionDirect (requester : String) : Bool :=
  allowed 8 (apply runtimeAgent (.grantAs requester selection)) "creator" "agents" "target" "read"

private def cursorGrant (requester target : String) : Outcome :=
  decision runtimeCursor "runtime" agentsOf requester cursorAuthority
    ⟨"configuration", "cursor", "writer", .actor target⟩ true

private def placementGrant (requester reader : String) : Outcome :=
  decision agentPlacement "runtime" agentsOf requester placementAuthority
    (Identity.DeclaredAccess.readerRelation "configuration" "placement" reader) true

private def selectionGrant (requester callback : String) : Outcome :=
  decision runtimeAgent "runtime" agentsOf requester selectionAuthority
    ⟨"agents", "target", "workspace_selected_by", .entitySet "configuration" callback "reader"⟩ true

private def readerDirect (requester : String) : Bool :=
  triggerReadable (apply runtimeTrigger (.grantAs requester (triggerReader "sibling"))) "sibling"

private def readerGrant (requester agent : String) : Outcome :=
  decision runtimeTrigger "runtime" agentsOf requester readerAuthority (triggerReader agent) true

private def ownerCase (owner : String) (proof : Bool) : RelationOutput :=
  let result := ownerRowOutcome owner proof
  { direct := false
    staged := match result with
      | .staged _ => true
      | _ => false
    outcome := result.name }

/-- One owner-staged request per operation and requester. The Agent-row paths
name the registered owner the runtime would stage as: a forged row, a genuine
nonce under a foreign DID, a duplicated row, no proof, and a genuine Agent. -/
def relation (i : RelationInput) : RelationOutput :=
  let r := i.requester
  match i.path with
  | "event_cursor_rebind" =>
      { direct := cursorDirect r, staged := cursorWritable (cursorRebound r) "sibling"
        outcome := (cursorGrant r "sibling").name }
  | "event_cursor_outsider_writer" =>
      { direct := false, staged := false, outcome := (cursorGrant r "outsider").name }
  | "declared_placement_readers" =>
      { direct := placementDirect r
        staged := Identity.PackPlacementReaders.readable (placementDeclared r) "writer"
        outcome := (placementGrant r "writer").name }
  | "placement_undeclared_reader" =>
      { direct := false, staged := false, outcome := (placementGrant r "outsider").name }
  | "forged_agent_row" => ownerCase "user" true
  | "genuine_nonce_foreign_did" => ownerCase "user2" true
  | "duplicate_agent_row" => ownerCase "dup-agent" true
  | "no_proof" => ownerCase "creator-agent" false
  | "derived_agent_row" => ownerCase "creator-agent" true
  | "workspace_selection" =>
      { direct := selectionDirect r
        staged := allowed 8 (agentSelected r) "creator" "agents" "target" "read"
        outcome := (selectionGrant r "callback").name }
  | "workspace_unbound_callback" =>
      { direct := false, staged := false, outcome := (selectionGrant r "unbound").name }
  | "configuration_reader" =>
      { direct := readerDirect r
        staged := triggerReadable (triggerReadBy r "sibling") "sibling"
        outcome := (readerGrant r "sibling").name }
  | "configuration_outsider_reader" =>
      { direct := false, staged := false, outcome := (readerGrant r "outsider").name }
  | _ => { direct := false, staged := false, outcome := Outcome.denied.name }

/-- Each operation's target admission, per requester. -/
@[conformance_family]
def targets : Family RelationInput RelationOutput where
  inputs :=
    (["user", "outsider", "agent"].map fun requester => { path := "event_cursor_rebind", requester }) ++
    [{ path := "event_cursor_outsider_writer", requester := "user" }] ++
    (["user", "outsider"].map fun requester => { path := "declared_placement_readers", requester }) ++
    [{ path := "placement_undeclared_reader", requester := "user" }] ++
    (["user", "outsider"].map fun requester => { path := "workspace_selection", requester }) ++
    [{ path := "workspace_unbound_callback", requester := "user" }] ++
    (["user", "outsider"].map fun requester => { path := "configuration_reader", requester }) ++
    [{ path := "configuration_outsider_reader", requester := "user" }]
  model := relation

/-- The registered owner the runtime would stage as, per Agent row. A
duplicated row is not replayed: a node's unique index refuses a second local
row, so only a replicated merge produces one; `duplicated_row_names_no_agent`
decides it. -/
@[conformance_family]
def agentRows : Family RelationInput RelationOutput where
  inputs :=
    ["forged_agent_row", "genuine_nonce_foreign_did", "no_proof", "derived_agent_row"].map
      fun path => { path, requester := "admin" }
  model := relation

structure ReaderInput where
  requester : String
  document : String
  deriving ToJson, FromJson

/-- `document`: `managed` is runtime-owned, `foreign` is owned by another actor,
`missing` does not exist. `http` is how the runtime's owner-staged route
answers the same requester's admitted command. `direct` is the native public
route's own answer, which no Gents path relies on. -/
structure ReaderOutput where
  direct : Bool
  staged : Bool
  outcome : String
  http : String
  deriving ToJson

def readerCase (i : ReaderInput) : ReaderOutput :=
  let relation := readerOn i.document
  let granted := request managedConfiguration "runtime" agentsOf i.requester readerAuthority relation true
  { direct := mayManage managedConfiguration i.requester relation
    staged := allowed 5 granted "agent" "configuration" i.document "read" &&
      !allowed 5 managedConfiguration "agent" "configuration" i.document "read"
    outcome := (readerOutcome i.requester i.document).name
    http := (readerHttp i.requester i.document).name }

/-- A grant of a configuration document's reader per document and requester,
decided natively, owner-staged and through the route. -/
@[conformance_family]
def readers : Family ReaderInput ReaderOutput where
  inputs := readerDocuments.flatMap fun document =>
    readerRequesters.map fun requester => { requester, document }
  model := readerCase

structure CommandInput where
  authorityMatches : Bool
  /-- `signer`: the bearer is the signer; `other`: the bearer is the Node
  owner but not the signer; `anonymous`: no bearer. -/
  caller : String
  signatureValid : Bool
  deriving ToJson, FromJson

structure CommandOutput where
  decision : String
  deriving ToJson

private def callerFor (caller : String) (signer : String) : Option String :=
  match caller with
  | "signer" => some signer
  | "other" => some "admin"
  | _ => none

/-- Route admission of a signed owner-staged command for a configuration reader. -/
@[conformance_family]
def routeCommands : Family CommandInput CommandOutput where
  inputs := [true, false].flatMap fun authorityMatches =>
    ["signer", "other", "anonymous"].flatMap fun caller =>
      [true, false].map fun signatureValid => { authorityMatches, caller, signatureValid }
  model := fun i =>
    { decision := (overHttp i.authorityMatches (callerFor i.caller "user") "user" i.signatureValid
        managedConfiguration "runtime" agentsOf readerAuthority managedReader).name }

structure ApplyInput where
  requester : String
  /-- `revoke` and `grant` apply one change of the managed document's reader;
  `replan` revokes while a concurrent change makes WRITE derive another plan. -/
  direction : String
  deriving ToJson, FromJson

structure ApplyOutput where
  result : String
  committed : Bool
  readable : Bool
  deriving ToJson

/-- One HTTP apply per requester and direction (PLAN, REVOKE, WRITE). -/
@[conformance_family]
def httpApply : Family ApplyInput ApplyOutput where
  inputs := ["revoke", "grant", "replan"].flatMap fun direction =>
    readerRequesters.map fun requester => { requester, direction }
  model := fun i =>
    let applied := readerApply i.requester i.direction
    { result := applied.result.name, committed := applied.committed
      readable := managedReadable applied.state }

structure HostInput where
  /-- `host_access`: a local access the runtime host built for itself or a
  hosted Agent; `foreign`: a local access built without the runtime key. -/
  carrier : String
  /-- `sibling`: a derived Agent of the runtime; `user`: a forged Agent row;
  `outsider`: no Agent row. -/
  target : String
  deriving ToJson, FromJson

structure HostOutput where
  outcome : String
  deriving ToJson

/-- An embedded cursor-writer grant by a requester holding Node authority,
through a host access or a foreign one. -/
@[conformance_family]
def hostAccess : Family HostInput HostOutput where
  inputs := ["host_access", "foreign"].flatMap fun carrier =>
    ["sibling", "user", "outsider"].map fun target => { carrier, target }
  model := fun i =>
    let carrier := if i.carrier == "host_access" then KeyCarrier.hostAccess else .foreign
    { outcome := (hostCursorGrant carrier i.target).name }

structure CursorSeedInput where
  requester : String
  writer : String
  tenantScoped : Bool
  deriving ToJson, FromJson

structure CursorSeedOutput where
  outcome : String
  writerReadable : Bool
  adminCanRevoke : Bool
  reseedPreservesRevocation : Bool
  deriving ToJson

private def cursorSeedFixture : State :=
  { objects := ⟨"tenants", "tenant", "runtime"⟩ :: emptyHome.objects,
    relations := ⟨"tenants", "tenant", "tenant_owner", .actor "user"⟩ :: emptyHome.relations,
    enrolled := [] }

private def cursorSeedCase (i : CursorSeedInput) : CursorSeedOutput :=
  let parent := if i.tenantScoped then "tenant" else "node"
  let dec := seedCursorDecision cursorSeedFixture "runtime" agentsOf i.requester cursorAuthority
    i.writer i.tenantScoped
  let seeded := seedCursor cursorSeedFixture "runtime" agentsOf i.requester "cursor" parent
    i.writer cursorAuthority i.tenantScoped
  let writerReadable := match dec with
    | .direct | .staged _ => cursorReadable seeded i.writer
    | _ => false
  let (adminCanRevoke, reseedPreservesRevocation) := match dec with
    | .direct | .staged _ =>
        let revoked := request seeded "runtime" agentsOf "admin" cursorAuthority
          ⟨"configuration", "cursor", "writer", .actor i.writer⟩ false
        let revokedOk := !cursorReadable revoked i.writer
        let reseeded := seedCursor revoked "runtime" agentsOf i.requester "cursor" parent
          i.writer cursorAuthority i.tenantScoped
        let preserved := cursorReadable reseeded i.writer == cursorReadable revoked i.writer
        (revokedOk, preserved)
    | _ => (false, true)
  { outcome := dec.name, writerReadable, adminCanRevoke, reseedPreservesRevocation }

/-- Cursor seeding per requester, target writer, and tenant scope, plus whether
a Node administrator can revoke the seeded writer and whether re-seeding an
existing cursor preserves that revocation. -/
@[conformance_family]
def cursorSeed : Family CursorSeedInput CursorSeedOutput where
  inputs :=
    (["user", "admin", "runtime", "agent", "outsider"].flatMap fun requester =>
      ["agent", "outsider"].map fun writer =>
        { requester, writer, tenantScoped := false }) ++
    [{ requester := "agent", writer := "sibling", tenantScoped := false },
     { requester := "user", writer := "agent", tenantScoped := true }]
  model := cursorSeedCase

end Conformance.OwnerStaged
