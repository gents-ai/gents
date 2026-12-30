import Proofs.Conformance.Contracts.Json.Helpers
import Proofs.Conformance.Family
import Proofs.Tools.SelfConfig.Cases
import Proofs.Tools.SelfConfig.Auth
import Proofs.Tools.SelfConfig.Scope
import Proofs.Store.Identity.GrantSets

namespace Conformance.Contracts

open SelfConfig SelfConfig.ContractCases

structure FieldTableInput where
  collection : String
  deriving Lean.ToJson

structure FieldTable where
  uniqueField : String
  category : String
  allFields : List String
  writableFields : List String
  protectedFields : List String
  deriving Lean.ToJson

def fieldTable (t : Target) : FieldTable :=
  { uniqueField := t.uniqueField, category := t.category, allFields := allFields t
    writableFields := writableFields t, protectedFields := protectedFields t }

@[conformance_family]
def selfConfigFieldTable : Family FieldTableInput (Option FieldTable) where
  inputs := allTargets.map fun t => { collection := t.collectionName }
  model := fun i => (allTargets.find? (·.collectionName == i.collection)).map fieldTable

structure ResourceReadExposureInput where
  resource : String
  categories : List String
  deriving Lean.ToJson

structure ResourceReadExposureOutput where
  exposed : Bool
  deriving Lean.ToJson

/-- The configuration document each config-tool read resource lists; the
`effective` read has none and is exposed by `effectiveReadExposed`. -/
def readResourceTarget : String → Option Target
  | "backend" => some .inferenceBackend
  | "tools" => some .tools
  | "profile" => some .inferenceProfile
  | "automation" => some .task
  | _ => none

@[conformance_family]
def selfConfigResourceReadExposure :
    Conformance.Family ResourceReadExposureInput ResourceReadExposureOutput where
  inputs :=
    [("backend", ["backend"]), ("backend", ["backend", "node"]), ("backend", ["backend", "agent"]),
     ("backend", ["node"]), ("backend", ["agent"]), ("tools", ["tools"]),
     ("profile", ["profile"]), ("automation", ["automation"]), ("automation", ["backend"]),
     ("effective", ["backend"]), ("effective", ["automation"]), ("effective", ["tools"])].map
      fun (resource, categories) => { resource, categories }
  model := fun i =>
    { exposed := match readResourceTarget i.resource with
        | some target => resourceReadExposed i.categories target
        | none => effectiveReadExposed i.categories }

structure PolicyResourceExposureInput where
  categories : List String
  deriving Lean.ToJson

@[conformance_family]
def policyResourceExposure : Family PolicyResourceExposureInput Bool where
  inputs := ([[], ["policy"], ["agent", "tools", "profile"], ["node", "policy"],
    ["backend", "mcp_service", "automation", "policy"]] : List (List String)).map
      fun categories => { categories }
  model := fun i => policyResourceExposed i.categories

structure PolicyGrantBoundInput where
  candidatePolicy : Bool
  storedPolicy : Bool
  heldPolicy : Bool
  deriving Lean.ToJson

/-- Every combination of the policy grant bit on the candidate, the stored Tools and
the invoker, with pack installation off. -/
@[conformance_family]
def policyGrantBound : Family PolicyGrantBoundInput Bool where
  inputs := [false, true].flatMap fun candidatePolicy => [false, true].flatMap fun storedPolicy =>
    [false, true].map fun heldPolicy => { candidatePolicy, storedPolicy, heldPolicy }
  model := fun i =>
    ({ Grants.bot with policy := i.candidatePolicy } : Grants).boundedBy
      { Grants.bot with policy := i.storedPolicy } { Grants.bot with policy := i.heldPolicy }

structure PackCollectionFactDerivationInput where
  declaredByThisPack : Bool
  publishedByThisPackInThisInstall : Bool
  alreadyLiveBeforeInstall : Bool
  recordedIntroducedByThisPack : Bool
  recordedDeclaredByOtherPack : Bool
  publishedByOtherPackInSameGraph : Bool
  protectedOrManaged : Bool
  deriving Lean.ToJson

structure PackCollectionFactWire where
  preExisting : Bool
  ownedByThisPack : Bool
  ownedByOtherPack : Bool
  protectedOrManaged : Bool
  deriving Lean.ToJson

/-- Exhaustive derivation of `PackCollectionFact` from raw live and
install-graph observations. -/
@[conformance_family]
def packCollectionFactDerivation :
    Family PackCollectionFactDerivationInput (Option PackCollectionFactWire) where
  inputs :=
    [false, true].flatMap fun declaredByThisPack =>
      [false, true].flatMap fun publishedByThisPackInThisInstall =>
        [false, true].flatMap fun alreadyLiveBeforeInstall =>
          [false, true].flatMap fun recordedIntroducedByThisPack =>
            [false, true].flatMap fun recordedDeclaredByOtherPack =>
              [false, true].flatMap fun publishedByOtherPackInSameGraph =>
                [false, true].map fun protectedOrManaged =>
                  { declaredByThisPack, publishedByThisPackInThisInstall,
                    alreadyLiveBeforeInstall, recordedIntroducedByThisPack,
                    recordedDeclaredByOtherPack, publishedByOtherPackInSameGraph,
                    protectedOrManaged }
  model := fun i =>
    (derivePackCollectionFact "TripPlace"
      { declaredByThisPack := i.declaredByThisPack
        publishedByThisPackInThisInstall := i.publishedByThisPackInThisInstall
        alreadyLiveBeforeInstall := i.alreadyLiveBeforeInstall
        recordedIntroducedByThisPack := i.recordedIntroducedByThisPack
        recordedDeclaredByOtherPack := i.recordedDeclaredByOtherPack
        publishedByOtherPackInSameGraph := i.publishedByOtherPackInSameGraph
        protectedOrManaged := i.protectedOrManaged }).map fun f =>
      { preExisting := f.preExisting
        ownedByThisPack := f.ownedByThisPack
        ownedByOtherPack := f.ownedByOtherPack
        protectedOrManaged := f.protectedOrManaged }

structure PackAuthorityWriteGrantBoundInput where
  candidateWrite : Bool
  storedWrite : Bool
  heldWrite : Bool
  heldPackAuthority : Bool
  preExisting : Bool
  ownedByThisPack : Bool
  ownedByOtherPack : Bool
  protectedOrManaged : Bool
  deriving Lean.ToJson

/-- Exhaustive combination of pack-authority `datastore.write_collections`
admission against `Grants.boundedBy` and `Grants.forPackInstall`. -/
@[conformance_family]
def packAuthorityWriteGrantBound : Family PackAuthorityWriteGrantBoundInput Bool where
  inputs :=
    [false, true].flatMap fun candidateWrite =>
      [false, true].flatMap fun storedWrite =>
        [false, true].flatMap fun heldWrite =>
          [false, true].flatMap fun heldPackAuthority =>
            [false, true].flatMap fun preExisting =>
              [false, true].flatMap fun ownedByThisPack =>
                [false, true].flatMap fun ownedByOtherPack =>
                  [false, true].map fun protectedOrManaged =>
                    { candidateWrite, storedWrite, heldWrite, heldPackAuthority,
                      preExisting, ownedByThisPack, ownedByOtherPack,
                      protectedOrManaged }
  model := fun i =>
    let col := "TripPlace"
    let candidate : Grants :=
      { Grants.bot with writeCollections := if i.candidateWrite then [col] else [] }
    let stored : Grants :=
      { Grants.bot with writeCollections := if i.storedWrite then [col] else [] }
    let held : Grants :=
      { Grants.bot with
        packAuthority := i.heldPackAuthority
        writeCollections := if i.heldWrite then [col] else [] }
    let facts : List PackCollectionFact :=
      [{ name := col
         preExisting := i.preExisting
         ownedByThisPack := i.ownedByThisPack
         ownedByOtherPack := i.ownedByOtherPack
         protectedOrManaged := i.protectedOrManaged }]
    candidate.boundedBy stored (held.forPackInstall facts)

structure PolicyWordInput where
  word : String
  deriving Lean.ToJson

structure PolicyWordName where
  resource : String
  isPermission : Bool
  deriving Lean.ToJson

structure PolicyWordOutput where
  names : List PolicyWordName
  catalogRefusal : Bool
  onNode : String
  onAgent : String
  onApplication : String
  deriving Lean.ToJson

/-- Every word the Household policy declares, bare and as `resource#name`, with
what the policy tool resolves it to, whether the catalog refusal says it, and
how `classifyPermissionWord` classifies it on the Node, on an Agent document,
and on an application collection; then words that name nothing in Household
(including custom application relation words). -/
@[conformance_family]
def policyToolWords : Family PolicyWordInput PolicyWordOutput where
  inputs := ((policyNames.map (·.name)).eraseDups ++
    policyNames.map (fun n => n.resource ++ "#" ++ n.name) ++
    ["#", "agent-manager", "manage-agents", "nodes#", "#manage_agents", "nodes#read-document",
      "node#manage_agents", "nodes#manage_agents#x", "read-document",
      "reviewer", "approver", "orders#read", "orders#reader"]).map fun word => { word }
  model := fun i =>
    { names := (resolvePolicyName i.word).map (fun n => ⟨n.resource, n.isPermission⟩)
      catalogRefusal := catalogRefusalWords.contains i.word
      onNode := (classifyPermissionWord (.household "nodes") i.word).wire
      onAgent := (classifyPermissionWord (.household "agents") i.word).wire
      onApplication := (classifyPermissionWord .application i.word).wire }

structure LockoutRow where
  permission : String
  delete : Bool
  noLockout : Bool
  isSelf : Bool
  deriving Lean.ToJson

structure RelationLockoutRow where
  delete : Bool
  noLockout : Bool
  isSelf : Bool
  deriving Lean.ToJson

structure LockoutInput where
  rows : List LockoutRow
  relationRows : List RelationLockoutRow
  deriving Lean.ToJson

structure LockoutOutput where
  «protected» : List String
  kept : List Bool
  relationKept : List Bool
  deriving Lean.ToJson

/-- The node permissions a no-lockout Agent keeps against its own revoke (as a
sorted set), for each permission and change whether the lockout guard keeps it,
and for each document relation change whether the guard admits it. -/
@[conformance_family]
def policyLockout : Family LockoutInput LockoutOutput where
  inputs :=
    let permissions := (Identity.GrantSets.lockoutProtected ++ ["patch-collection"]).eraseDups
    [{ rows := permissions.flatMap fun permission =>
        [false, true].flatMap fun delete =>
          [false, true].flatMap fun noLockout =>
            [false, true].map fun isSelf => { permission, delete, noLockout, isSelf }
       relationRows := [false, true].flatMap fun delete =>
          [false, true].flatMap fun noLockout =>
            [false, true].map fun isSelf => { delete, noLockout, isSelf } }]
  model := fun i =>
    { «protected» := Identity.GrantSets.lockoutProtected.eraseDups.mergeSort fun a b => a ≤ b
      kept := i.rows.map fun row =>
        Identity.GrantSets.selfChangeKeepsLockout row.noLockout row.isSelf
          ⟨.permission row.permission, row.delete, true, false⟩
      relationKept := i.relationRows.map fun row =>
        Identity.GrantSets.relationChangeKeepsLockout row.noLockout row.isSelf row.delete }

structure FieldValueWire where
  field : String
  value : String
  deriving Lean.ToJson

structure PatchEntryWire where
  field : String
  action : String
  value : Option String
  deriving Lean.ToJson

structure BackendWire where
  backendId : String
  providerKind : String
  auth : String
  deriving Lean.ToJson

structure GrantsWire where
  packInstall : Bool
  policy : Bool
  packAuthority : Bool
  deriving Lean.ToJson

structure SelfConfigCaseInput where
  name : String
  collection : String
  guarded : Bool
  validates : Bool
  heldGrants : GrantsWire
  selectedBefore : Option (List FieldValueWire)
  selectedAfter : Option (List FieldValueWire)
  doc : List FieldValueWire
  patch : List PatchEntryWire
  backends : List BackendWire
  deriving Lean.ToJson

structure SelfConfigCaseOutput where
  admissible : Bool
  accepted : Bool
  result : List FieldValueWire
  deriving Lean.ToJson

private def fieldValues (doc : List (FieldKey × FieldValue)) : List FieldValueWire :=
  doc.map fun (field, value) => { field, value }

def selfConfigCaseInput (w : CaseWitness) : SelfConfigCaseInput :=
  { name := w.row.name, collection := w.row.target.collectionName
    guarded := w.row.guarded, validates := w.row.validates
    heldGrants := ⟨w.row.held.packInstall, w.row.held.policy, w.row.held.packAuthority⟩
    selectedBefore := w.selectedBefore.map fieldValues
    selectedAfter := w.selectedAfter.map fieldValues
    doc := fieldValues w.row.doc
    patch := w.row.patch.map fun (field, value) =>
      { field, action := if value.isSome then "set" else "clear", value }
    backends := w.row.backends.map fun (backendId, providerKind, auth) =>
      { backendId, providerKind, auth } }

/-- The witness of the named scenario row: the row's target, documents, guard
fixtures and held grants are all fixed by the row, and the input carries their
native projection. -/
def selfConfigCaseOutcome (i : SelfConfigCaseInput) : Option SelfConfigCaseOutput :=
  (selfConfigCases.find? (·.row.name == i.name)).map fun w =>
    { admissible := w.admissiblePatch, accepted := w.accepted, result := fieldValues w.result }

@[conformance_family]
def selfConfigCase : Family SelfConfigCaseInput (Option SelfConfigCaseOutput) where
  inputs := selfConfigCases.map selfConfigCaseInput
  model := selfConfigCaseOutcome

/-- The served-node scenario stores a Backend whose auth is a credential
reference with its credential document and then attempts the raw-key patch;
the self-config fixture provisions only that credential, so only this row can
be built there. -/
@[conformance_family]
def selfConfigCaseRawKeyScenario : Family SelfConfigCaseInput (Option Bool) where
  inputs := (selfConfigCases.filter (·.row.name == "backend_credential_to_raw_key_rejected")).map
    selfConfigCaseInput
  model := fun i => (selfConfigCaseOutcome i).map (·.accepted)

structure SchemaPublicationInput where
  grant : Bool
  artifact : Bool
  compatible : Bool
  nativeAllowed : Bool
  deriving Lean.ToJson

structure SchemaPublicationOutput where
  accepted : Bool
  installed : Bool
  deriving Lean.ToJson

def schemaPublicationInputs : List SchemaPublicationInput :=
  [false, true].flatMap fun grant => [false, true].flatMap fun artifact =>
    [false, true].flatMap fun compatible => [false, true].map fun nativeAllowed =>
      { grant, artifact, compatible, nativeAllowed }

def schemaPublicationOutcome (i : SchemaPublicationInput) : SchemaPublicationOutput :=
  let accepted := SelfConfig.schemaPublicationAllowed i.grant i.artifact i.compatible i.nativeAllowed
  { accepted, installed := accepted }

@[conformance_family]
def schemaPublication : Family SchemaPublicationInput SchemaPublicationOutput where
  inputs := schemaPublicationInputs
  model := schemaPublicationOutcome

/-- The runtime-owned schema tool acts with the node's own authority, which
natively holds every collection permission, so only natively allowed
publications can be built for it. -/
@[conformance_family]
def runtimeSchemaPublication : Family SchemaPublicationInput SchemaPublicationOutput where
  inputs := schemaPublicationInputs.filter (·.nativeAllowed)
  model := schemaPublicationOutcome

structure EditInput where
  name : String
  categories : List String
  category : String
  scope : String
  deriving Lean.ToJson

structure GroupInput where
  name : String
  enabled : Bool
  categories : Option (List String)
  deriving Lean.ToJson

structure ScopeOfInput where
  name : String
  invokingAgent : String
  targetAgent : String
  shared : Bool
  deriving Lean.ToJson

structure ScopeInput where
  edit : List EditInput
  groups : List GroupInput
  scopeOf : List ScopeOfInput
  deriving Lean.ToJson

structure GroupOutput where
  effective : List String
  mayCreateAgent : Bool
  deriving Lean.ToJson

structure PresetOutput where
  enabled : Bool
  effective : List String
  editsOwnTools : Bool
  createsAgents : Bool
  deriving Lean.ToJson

structure ScopeOutput where
  categories : List String
  defaultCategories : List String
  allowed : List Bool
  groups : List GroupOutput
  scope : List String
  engineer : PresetOutput
  deriving Lean.ToJson

private def sortedNames (names : List String) : List String :=
  names.eraseDups.mergeSort fun a b => a ≤ b

private def scopeName (scope : SelfConfig.Scope) : String :=
  if scope == .own then "own" else "foreign"

def presetOutput (group : SelfConfig.SelfConfigGroup) : PresetOutput :=
  let effective := SelfConfig.effectiveCategories group
  { enabled := group.enabled, effective := sortedNames effective
    editsOwnTools := SelfConfig.mayEdit effective "tools" .own
    createsAgents := SelfConfig.mayCreateAgent effective }

/-- Self-config edit authority by category and scope, the effective categories
of a group, whose configuration an edit touches, the category vocabulary and the
bundled Engineer preset, replayed as one table. -/
@[conformance_family]
def selfConfigScope : Family ScopeInput ScopeOutput where
  inputs :=
    let categorySets : List (String × List String) :=
      [("none", []), ("agent-only", ["agent"]), ("tools-only", ["tools"]),
       ("catalog-only", ["node"]), ("catalog-and-agent", ["node", "agent"]),
       ("catalog-and-tools", ["node", "tools"]), ("agent-and-tools", ["agent", "tools"]),
       ("engineer", SelfConfig.effectiveCategories SelfConfig.engineerGroup)]
    let documents := ["agent", "tools", "profile", "backend", "automation", "policy"]
    let groups : List (String × SelfConfig.SelfConfigGroup) :=
      [("created", SelfConfig.createdGroup), ("clone-of-engineer", SelfConfig.cloneGroup SelfConfig.engineerGroup),
       ("engineer", SelfConfig.engineerGroup),
       ("enabled-default", ⟨true, none⟩),
       ("disabled-with-list", ⟨false, some ["node", "tools"]⟩),
       ("enabled-catalog", ⟨true, some ["node"]⟩)]
    [{ edit := categorySets.flatMap fun (setName, categories) =>
          documents.flatMap fun document =>
            ["own", "foreign"].map fun scope =>
              { name := setName ++ "/" ++ document ++ "/" ++ scope, categories, category := document, scope }
       groups := groups.map fun (name, g) => { name, enabled := g.enabled, categories := g.categories }
       scopeOf :=
         [("self-exclusive", "agent-a", "agent-a", false), ("self-shared", "agent-a", "agent-a", true),
          ("other-exclusive", "agent-a", "agent-b", false), ("other-shared", "agent-a", "agent-b", true)].map
           fun (name, invokingAgent, targetAgent, shared) => { name, invokingAgent, targetAgent, shared } }]
  model := fun i =>
    { categories := sortedNames SelfConfig.selfConfigCategories
      defaultCategories := sortedNames SelfConfig.defaultCategories
      allowed := i.edit.map fun e =>
        SelfConfig.mayEdit e.categories e.category (if e.scope == "own" then .own else .foreign)
      groups := i.groups.map fun g =>
        let effective := SelfConfig.effectiveCategories ⟨g.enabled, g.categories⟩
        { effective := sortedNames effective, mayCreateAgent := SelfConfig.mayCreateAgent effective }
      scope := i.scopeOf.map fun c => scopeName (SelfConfig.scopeOf c.invokingAgent c.targetAgent c.shared)
      engineer := presetOutput SelfConfig.engineerGroup }

end Conformance.Contracts
