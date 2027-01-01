/-! Where a home's document access control is decided: in the node's own
store, or through a Vera node the runtime hosts beside it (gents#3831). The
choice is made when the home is initialized and holds for every later start.
Nothing here changes who may do what: the Household policy is the same under
either provider. -/

namespace DocumentAcpChoice

/-- Whether a started node serves the home its record describes. A device of
a home on an external Vera cluster runs no node of its own (`external`), so
it accepts only a start that hosts none, and only when the cluster's light
client reports the deployment the record names (`sameDeployment`: the
anchor's genesis and deployment for a device that joined, the trusted
deployment for the one that bootstrapped the home). A client of the embedded
home another node hosts is `external` in the same way: it hosts no node, and
`sameDeployment` is the genesis of the home trust its record keeps and the
deployment the home's endpoint itself reports. Every other device takes
its part on the embedded node it hosts, so it accepts only a start that hosts
one; its record names that node's deployment, so `sameDeployment` holds.
External premises: a provider checks finality before it reports a read, a
device of an external cluster under the recorded consensus key, and a client
of an embedded home under the committees of the recorded home trust from
epoch 0, where the consensus key and the pinned genesis are not consulted.
The deployment a provider's delegation audience names is the one it was
configured with, so it proves nothing of the endpoint; `vera_nodeStatus`
reports the chain identifier of the node that answers, and a client compares
that with its record before its node is built. -/
def acceptsDeployment (external hosted sameDeployment : Bool) : Bool :=
  external != hosted && sameDeployment

theorem an_external_home_never_accepts_an_embedded_node (sameDeployment : Bool) :
    acceptsDeployment true true sameDeployment = false := rfl

theorem a_home_on_its_own_node_needs_that_node (sameDeployment : Bool) :
    acceptsDeployment false false sameDeployment = false := rfl

theorem an_external_home_needs_its_recorded_deployment (hosted : Bool) :
    acceptsDeployment true hosted false = false := by
  cases hosted <;> rfl

inductive Provider where
  | nodeStore
  | embeddedVera
  deriving DecidableEq, Repr

inductive Admission where
  | nodeStore
  | embeddedVera
  /-- The store was created with the other provider. Relationships written
  under one are not carried to the other, so there is no conversion. -/
  | switchRefused
  /-- This build does not carry the Vera node. -/
  | veraUnavailable
  /-- The Vera node acts as the Node, under delegations the Node key signs. A
  Secure Enclave key signs none of them, and such a home is not served
  either (`ensure_home_identity_can_serve`). -/
  | nodeKeyCannotSign
  deriving DecidableEq, Repr

/-- What a store records of the choice. A fresh store records nothing yet.
External premise: a store created on an embedded Vera node records that
deployment's consensus key in its data directory, before its lineage marker
is written, and a store created on the node's own store records none. A store whose first initialization stopped before the marker is
never opened (`FreshBackendStore`), so every opened store that was created on
an embedded Vera node has the record, and a deployment whose key was not yet
recorded is never paired with a store that holds documents. Such a home is
recovered as every interrupted initialization is: retired and set up again. -/
inductive Store where
  | fresh
  | createdOnNodeStore
  | createdOnEmbeddedVera
  deriving DecidableEq, Repr

def Store.recorded : Store → Option Provider
  | .fresh => none
  | .createdOnNodeStore => some .nodeStore
  | .createdOnEmbeddedVera => some .embeddedVera

/-- What a node opening a home's store does about document access control,
and what `gents init`, a serving runtime and an offline client do about a
home's choice from its init config alone, before anything is written or a node
is built (there `store` is what the init config records: `.fresh` for a home
that has none). A fresh store takes the request. External premise: an embedded
Vera node keeps all its state in one directory inside the store's data
directory, created when the store is, so the store's lock, lineage marker and
retirement cover it. `requested` is the home's init config.

Both providers are entered on every admitted start. External premises: a
client mints a delegation for every write it signs on an embedded Vera node
(`Identity.UserDelegation`), and the runtime owes the relationship changes it
stages inside a row transaction to the provider and waits for its own
(`Identity.OwnerStaged`), so a home on an embedded Vera node initializes and
serves as one on the node's store does. What such a home still cannot do is
refused by the owner of that operation, never by refusing the home: peer
publications (`Identity.NodePublication.publication`). -/
def admit (store : Store) (requested : Provider) (available nodeKeySigns : Bool) : Admission :=
  if store.recorded.any (· != requested) then .switchRefused
  else match requested with
    | .nodeStore => .nodeStore
    | .embeddedVera =>
      if !available then .veraUnavailable
      else if !nodeKeySigns then .nodeKeyCannotSign
      else .embeddedVera

def Admission.started : Admission → Option Provider
  | .nodeStore => some .nodeStore
  | .embeddedVera => some .embeddedVera
  | _ => none

theorem a_start_uses_the_provider_the_store_was_created_with
    (store : Store) (requested recorded provider : Provider) (available nodeKeySigns : Bool)
    (created : store.recorded = some recorded)
    (h : (admit store requested available nodeKeySigns).started = some provider) :
    provider = recorded := by
  cases store <;> cases requested <;> cases recorded <;> cases provider <;> cases available
    <;> cases nodeKeySigns <;> simp_all [admit, Admission.started, Store.recorded]

theorem an_opted_in_home_never_falls_back_to_the_node_store
    (requested : Provider) (available nodeKeySigns : Bool) :
    admit .createdOnEmbeddedVera requested available nodeKeySigns ≠ .nodeStore := by
  cases requested <;> cases available <;> cases nodeKeySigns <;> decide

theorem a_home_that_did_not_opt_in_never_starts_a_vera_node
    (requested : Provider) (available nodeKeySigns : Bool) :
    admit .createdOnNodeStore requested available nodeKeySigns ≠ .embeddedVera := by
  cases requested <;> cases available <;> cases nodeKeySigns <;> decide

theorem a_fresh_store_takes_the_request (requested : Provider) :
    (admit .fresh requested true true).started = some requested := by
  cases requested <;> rfl

theorem a_vera_node_needs_the_build_and_a_signing_node_key
    (store : Store) (requested : Provider) (available nodeKeySigns : Bool)
    (h : admit store requested available nodeKeySigns = .embeddedVera) :
    available = true ∧ nodeKeySigns = true := by
  cases store <;> cases requested <;> cases available <;> cases nodeKeySigns
    <;> simp_all [admit, Store.recorded]

theorem the_node_store_needs_neither (store : Store) (a b c d : Bool) :
    admit store .nodeStore a b = admit store .nodeStore c d := by
  cases store <;> rfl

/-- Only a fresh store's admission creates a deployment. -/
def Admission.createsDeployment (store : Store) : Admission → Bool
  | .embeddedVera => store == .fresh
  | _ => false

theorem an_existing_store_never_creates_a_deployment
    (store : Store) (requested : Provider) (available nodeKeySigns : Bool)
    (existing : store ≠ .fresh) :
    (admit store requested available nodeKeySigns).createsDeployment store = false := by
  cases store <;> cases requested <;> cases available <;> cases nodeKeySigns
    <;> simp_all [admit, Admission.createsDeployment, Store.recorded]

/-- What a node finds of an opted-in home's Vera deployment when it opens the
store again. -/
inductive Reopening where
  | served
  /-- The Vera node's directory is gone while the store remains. A deployment
  created in its place would hold the seeded policies and none of the
  relationships, so every document would lose its access records. -/
  | deploymentMissing
  /-- The directory's deployment was created under another chain identifier
  or other seeded policies than this node and build give it. -/
  | deploymentDiffers
  /-- The directory holds a deployment whose consensus key is not the one the
  store recorded: another deployment, or one created where the home's was. -/
  | deploymentReplaced
  deriving DecidableEq, Repr

/-- How a refused home is reported: as one this build cannot take, never as a
node failure worth another attempt. -/
inductive Refusal where
  /-- Another version's policies: the home is left to the version that made it. -/
  | otherVersion
  /-- The home lost part of itself and cannot be read back. -/
  | damaged
  deriving DecidableEq, Repr

/-- External premise: a Vera node reopens a directory only under the chain
identifier and seeded policies it was created with, and refuses before its
consensus key can be read, so `sameIdentity` is decided before `sameKey`.
The chain identifier is a function of the Node's DID and the seeded policies
are the build's, so neither is recorded. -/
def reopen (present sameIdentity sameKey : Bool) : Reopening :=
  if !present then .deploymentMissing
  else if !sameIdentity then .deploymentDiffers
  else if !sameKey then .deploymentReplaced
  else .served

def Reopening.refusal : Reopening → Option Refusal
  | .served => none
  | .deploymentMissing => some .damaged
  | .deploymentDiffers => some .otherVersion
  | .deploymentReplaced => some .damaged

structure Reopened where
  reopening : Reopening
  refusal : Option Refusal
  deriving DecidableEq, Repr

def reopened (present sameIdentity sameKey : Bool) : Reopened :=
  let reopening := reopen present sameIdentity sameKey
  { reopening, refusal := reopening.refusal }

theorem an_opted_in_home_opens_only_under_the_deployment_it_was_created_with
    (present sameIdentity sameKey : Bool) (h : reopen present sameIdentity sameKey = .served) :
    present = true ∧ sameIdentity = true ∧ sameKey = true := by
  cases present <;> cases sameIdentity <;> cases sameKey <;> simp_all [reopen]

theorem a_missing_deployment_is_refused_whatever_else_holds (sameIdentity sameKey : Bool) :
    reopen false sameIdentity sameKey = .deploymentMissing := rfl

theorem every_refused_reopening_is_an_incompatible_home
    (present sameIdentity sameKey : Bool) :
    (reopen present sameIdentity sameKey).refusal.isSome
      = (reopen present sameIdentity sameKey != .served) := by
  cases present <;> cases sameIdentity <;> cases sameKey <;> rfl

/-- Which IDs a home names its built-in policies by (`HomePolicyIds`).
External premises: the node's own store derives a policy's ID from the
definition and the counter it is added under, which is 0 on every home
(`counter`); vera.rs derives it from the definition, a nonce and the
creator, and every embedded Vera deployment is seeded with the built-in
policies under vera.rs' genesis creator and a fixed nonce per policy
(`seeded`), so every node that verifies against one deployment, its host and
its clients alike, names one ID per policy. The two sets differ, so the bundled SDL is rendered with the
home's set wherever it is loaded, and every check of a binding compares
against that set. -/
inductive PolicyIds where
  | counter
  | seeded
  deriving DecidableEq, Repr

/-- Decision (gents#3831): a home's policy IDs follow its provider. -/
def policyIds : Provider → PolicyIds
  | .nodeStore => .counter
  | .embeddedVera => .seeded

/-- A home on the node's own store names the IDs every such home named
before; every Vera home names the seeded ones. -/
theorem a_vera_home_names_its_seeded_policies : policyIds .embeddedVera = .seeded := rfl

theorem a_node_store_home_keeps_its_counter_ids : policyIds .nodeStore = .counter := rfl

/-- The key a new embedded deployment's operator policy names. -/
inductive Administrator where
  /-- The home's own Node key. -/
  | node
  /-- The account's key, which the account's own client holds. -/
  | account
  deriving DecidableEq, Repr

/-- How a new embedded deployment is administered from its genesis. -/
structure Administration where
  administrator : Administrator
  /-- Operator approvals an administrative change or an operator-approved
  term change needs. -/
  threshold : Nat
  /-- Whether the genesis device list names the transport key of the device
  that deals the deployment. -/
  listsOwnDevice : Bool
  deriving DecidableEq, Repr

/-- Decision (owner): the account administers a shared home, alone, from its
genesis: it approves every change of the device list and a term change once
one device is left, and no device key is an operator. Term changes between
two listed devices are approved by those devices, so the genesis device list
names the device that deals the deployment. A home on one device never
switches: its Node key administers it and it lists no device.
External premise: vera.rs certifies a term change by two devices its state
lists, or by the operator policy, and only the operator policy changes the
device list. -/
def initialAdministration (shared : Bool) : Administration :=
  if shared then { administrator := .account, threshold := 1, listsOwnDevice := true }
  else { administrator := .node, threshold := 1, listsOwnDevice := false }

theorem one_key_administers_every_home (shared : Bool) :
    (initialAdministration shared).threshold = 1 := by
  cases shared <;> rfl

theorem no_device_administers_a_shared_home :
    (initialAdministration true).administrator = .account := rfl

theorem a_shared_home_lists_its_first_device :
    (initialAdministration true).listsOwnDevice = true := rfl

/-- Who defines a home's built-in collections, and so owns the collection
objects they have under the home's policies. -/
inductive Definer where
  /-- The home's own Node. -/
  | node
  /-- The User that owns the home (`Identity.NodeProvisioning.nacOwner`). -/
  | owner
  deriving DecidableEq, Repr

/-- Decision: a client of the embedded home another node hosts
(`VeraConnection::Client`) defines its built-in collections as its owner;
every other home defines them as its Node.

A home that hosts its own deployment, or shares one with its account's
devices under the transport policy, keeps the definer it had. The clients of
one embedded home share that home's ledger, and every home names one
collection by one ID, so the collection objects of the built-in collections
are the same objects for all of them. Each home has its own Node, so
collections a Node defines admit one home per ledger
(`node_defined_homes_never_share_a_ledger`); the homes of one User have one
owner, so collections the owner defines admit all of them
(`the_client_homes_of_one_owner_share_a_ledger`) and still refuse another
User's home (`a_client_home_of_another_owner_is_refused`). A refused
creation commits no deployment record and leaves the holder the ledger had;
the keys the refused start wrote into its own fresh directory stay there and
name no home.

What the holder of a collection object gains is the read a branchable
collection falls back to where the ledger holds no object for the document
asked about: a genesis no one registered, or a collection-level commit that
names no document. A document whose registration is pending or registered is
decided on its own object, never on the collection's. The owner of a home
already reads past document ACP on it
(`Identity.NodeProvisioning.nacOwner`), and a client home's Node no longer
holds that fallback. Nothing else moves: a document is registered to the
actor that creates it, under the Node document of the home it is created in,
so the homes of one ledger read each other's documents only where a
relationship grants it.

External premises: DefraDB registers a branchable collection under a policy
as one object of the ledger, to the identity that defines it
(`db::collection::acp::collection_to_register`). A provider sends a command
as an actor only with that actor's key or its delegation, so the client that
creates the home mints the owner's delegation for the home's node
(`Identity.UserDelegation`) and hands it to that one installation; it is
kept nowhere. A later start holds no delegation, so it defines nothing, only
reads who holds the objects, and refuses to serve a home whose owner does
not hold them.

The model is sequential: `define` answers one definition at a time. DefraDB
decides a first registration by checking the holder and then registering
(`db::collection::acp::collection_to_register`), so two homes that first
define one collection on one ledger at the same time meet at that boundary
in DefraDB. Gents adds no retry over it: the home whose registration the
ledger refuses fails its creation. -/
def builtInDefiner (client : Bool) : Definer :=
  if client then .owner else .node

theorem only_a_client_home_is_defined_by_its_owner (client : Bool) :
    (builtInDefiner client == .owner) = client := by
  cases client <;> rfl

/-- What a ledger answers a definition of a collection. -/
inductive Definition where
  /-- No one held the collection object: the definer holds it now. -/
  | registered
  /-- The definer held it already: nothing changes. -/
  | kept
  /-- Another identity holds it: the definition is refused and nothing of
  the collection is kept. -/
  | refused
  deriving DecidableEq, Repr

/-- External premise (`db::collection::acp::collection_to_register`): what
the ledger answers `definer` for a collection object `holder` holds. -/
def define (holder : Option Nat) (definer : Nat) : Definition :=
  match holder with
  | none => .registered
  | some held => if held = definer then .kept else .refused

/-- Who holds a collection object after `definer` defined its collection: the
definer when no one held it (`.registered`), and the holder it found
otherwise, whether that is the definer (`.kept`) or another identity
(`.refused`). -/
def holderAfter (holder : Option Nat) (definer : Nat) : Option Nat :=
  match holder with
  | none => some definer
  | some held => some held

/-- A home as its ledger sees it: the identity of its Node and of its owner. -/
structure Home where
  node : Nat
  owner : Nat
  deriving DecidableEq, Repr

def Home.definer (client : Bool) (home : Home) : Nat :=
  match builtInDefiner client with
  | .node => home.node
  | .owner => home.owner

/-- What `second` is answered on the ledger `first` defined the built-in
collections on. -/
def joins (client : Bool) (first second : Home) : Definition :=
  define (holderAfter none (first.definer client)) (second.definer client)

theorem the_first_home_of_a_ledger_is_registered (client : Bool) (home : Home) :
    define none (home.definer client) = .registered := rfl

theorem the_client_homes_of_one_owner_share_a_ledger (first second : Home)
    (sameOwner : first.owner = second.owner) : joins true first second = .kept := by
  simp [joins, define, holderAfter, Home.definer, builtInDefiner, sameOwner]

theorem a_client_home_of_another_owner_is_refused (first second : Home)
    (otherOwner : first.owner ≠ second.owner) : joins true first second = .refused := by
  simp [joins, define, holderAfter, Home.definer, builtInDefiner, otherOwner]

theorem node_defined_homes_never_share_a_ledger (first second : Home)
    (otherNode : first.node ≠ second.node) : joins false first second = .refused := by
  simp [joins, define, holderAfter, Home.definer, builtInDefiner, otherNode]

/-- A home that joins changes no holder, so every later home is answered as
the second one is: however many homes of one owner join, each is kept. -/
theorem a_joining_home_changes_no_holder (client : Bool) (first second : Home) :
    holderAfter (holderAfter none (first.definer client)) (second.definer client)
      = holderAfter none (first.definer client) := rfl

theorem every_client_home_of_one_owner_is_kept (first : Home) (homes : List Home)
    (sameOwner : ∀ home ∈ homes, home.owner = first.owner) :
    ∀ home ∈ homes, joins true first home = .kept := fun home member =>
  the_client_homes_of_one_owner_share_a_ledger first home (sameOwner home member).symm

/-- The shape of an existing `.gents-embedded-vera-deployment` record read
from disk. Earlier Gents versions wrote external cluster roles
(`externalhost`, `externalfollower`), earlier embedded roles (`host`,
`follower`), or solo embedded records without a `keys` location field. A
current shared embedded record missing `keys` is damaged rather than an
earlier version. -/
inductive RecordLayout where
  | current
  | oldExternalHost
  | oldExternalFollower
  | oldEmbeddedRole
  | oldSoloMissingKeys
  | damagedSharedMissingKeys
  | malformed
  deriving DecidableEq, Repr

/-- How opening classifies a deployment record shape. Earlier intact shapes are
refused as `otherVersion` (never converted and never misdiagnosed as corrupt
or missing keys) so the home is left untouched. -/
inductive RecordCompatibility where
  | compatible
  | otherVersion
  | corrupt
  deriving DecidableEq, Repr

def recordCompatibility : RecordLayout → RecordCompatibility
  | .current => .compatible
  | .oldExternalHost
  | .oldExternalFollower
  | .oldEmbeddedRole
  | .oldSoloMissingKeys => .otherVersion
  | .damagedSharedMissingKeys
  | .malformed => .corrupt

theorem earlier_record_shapes_are_refused_as_other_version (layout : RecordLayout)
    (h : layout = .oldExternalHost ∨ layout = .oldExternalFollower ∨
         layout = .oldEmbeddedRole ∨ layout = .oldSoloMissingKeys) :
    recordCompatibility layout = .otherVersion := by
  rcases h with rfl | rfl | rfl | rfl <;> rfl

theorem damaged_shared_missing_keys_is_corrupt :
    recordCompatibility .damagedSharedMissingKeys = .corrupt := rfl

theorem only_current_record_layout_is_compatible (layout : RecordLayout) :
    (recordCompatibility layout == .compatible) = (layout == .current) := by
  cases layout <;> rfl

end DocumentAcpChoice

