import Proofs.Store.Identity.Household
import Proofs.Store.Identity.Automation
import Proofs.Store.Identity.PackPlacementReaders
import Proofs.Store.Identity.SignedCommand
import Proofs.Store.DocumentAcpChoice

namespace Identity.OwnerStaged

open Identity.Household

/-- Native DefraDB (defradb.rs #2770) refuses a relationship change by a node
administrator that does not manage the document on every public route; only
the trusted embedder's route still admits one. Gents never relies on that
admission. A configuration consequence that is an owner-managed relation is
staged by the document's registered owner: the actor itself when it owns the
document, otherwise the embedding runtime as that owner, in the same
configuration transaction, and only when `authorized` holds for the
requesting actor. An unauthorized request stages nothing, and the owner's own
`mayManage` still bounds every change. -/
def ownerStaged (state : State) (authorized : Bool) (owner : DID)
    (relation : Relation) (grant : Bool) : State :=
  if !authorized then state
  else apply state (if grant then .grantAs owner relation else .revokeAs owner relation)

theorem unauthorized_request_stages_nothing (state : State) (owner : DID)
    (relation : Relation) (grant : Bool) :
    ownerStaged state false owner relation grant = state := rfl

/-- A configuration actor requests an owner-staged change only for a document
it may itself update. -/
def mayRequest (state : State) (requester resource id : String) : Bool :=
  allowed 5 state requester resource id "update"

/-- Which subjects an operation may grant (revocations only narrow access and
are not constrained). `controlledAgent`: an Agent identity the runtime
controls (`derivedAgents`); an event cursor's writer is the Agent selected to
consume it. `declared`: a subject the document's own declaration names
(`DeclaredAccess`); a placement's readers are its declared `readers`.
`boundCallback`: the `reader` entity set of a Callback whose own
configuration selects the Agent (its handler's workspace Agents, read by the
workspace-selection owner); a workspace selection names such a callback. -/
inductive Target where
  | controlledAgent
  | declared (subjects : List DID)
  | boundCallback (callbacks : List String)
  deriving Repr

/-- What the requester must natively hold before the owner stages a change for
it, and which targets it may grant. The authority requires `update` on the
runtime's own Node row, the single Node the runtime reads for its own
`node_did` in the same transaction (`none` when it reads no row or several);
the requester's view never chooses it. `configuration`: the changed relations
have no manager in the `configuration` and `agents` policies, so natively only
the document's owner may change them, and before #2770 only a node
administrator could. `update` on the document itself is not enough: it comes
from `writer` (or `agents.config_writer`), and a writer could otherwise have
the runtime hand `writer` to any DID or revoke the selected one
(`Automation.rebindEventCursor`: only the cursor's creator rebinds it; the
runtime creates the cursor for the configuring User, who holds Node
authority). Native DefraDB keeps
`node_did @index(unique: true)` against every live document on a local write,
whatever the writer may read, but a replicated merge can keep a second,
unindexed row, so a duplicate refuses rather than picks one. -/
inductive Authority where
  | configuration (node : Option String) (target : Target)
  deriving Repr

def Authority.target : Authority → Target
  | .configuration _ target => target

def authorized (state : State) (requester : DID) : Authority → Bool
  | .configuration none _ => false
  | .configuration (some node) _ => allowed 5 state requester "nodes" node "update"

/-- The registered native owner of a live document that `reader` may read in
this transaction; none for a missing document or one it cannot read (native
`DocumentOwnerObservation` reports an owner only for a visible document). -/
def observedOwner (state : State) (reader resource id : String) : Option DID :=
  match state.objects.find? (fun object => object.resource == resource && object.id == id) with
  | some object => if allowed 8 state reader resource id "read" then some object.owner else none
  | none => none

/-- The owner is found only after authorization: as the requester observes it,
else as the runtime observes it. Both observe the same registered owner when
they observe one; the runtime's view lets an authorized requester change a
runtime-owned document it cannot read yet. -/
def foundOwner (state : State) (runtime requester resource id : String) : Option DID :=
  match observedOwner state requester resource id with
  | some owner => some owner
  | none => observedOwner state runtime resource id

/-- The owners the runtime stages as. An embedded configuration transaction
acts as the runtime or one of its Agents, so it may sign only as those.
`agentsOf runtime` is the set of Agent identities the runtime can prove it
controls: an Agent row configured on its Node, read as the runtime in the same
transaction, counts only when the DID it names derives from the runtime key
and the row's creation nonce (`derivedAgents`). A row's `agent_did` is written
unverified by anyone who may create Agent rows, so a row alone never makes its
DID an owner the runtime acts as. The requester's read access never decides
whether an owner is one of the runtime's Agents. -/
def stagesAs (runtime : DID) (agentsOf : DID → List DID) (owner : DID) : Bool :=
  owner == runtime || (agentsOf runtime).contains owner

/-- An Agent row on a runtime's Node: the DID it names and its creation nonce. -/
structure AgentRow where
  did : DID
  nonce : String
  deriving Repr

/-- Exactly one of the runtime's rows names `did`. -/
def namedOnce (rows : List AgentRow) (did : DID) : Bool :=
  (rows.filter fun row => row.did == did).length == 1

/-- The Agent identities a runtime controls, given its derivation proof (`none`
when the deciding host holds no runtime key): the DIDs named by exactly one of
its rows whose nonce derives them (`derive`). `derive` is opaque here; its
correspondence to native `derive_agent_key` (the DID derived from the runtime
key and the creation nonce) holds by construction of the conformance cases,
which replay genuine nonces, forged DIDs, a genuine nonce under a foreign DID,
a duplicated genuine row and a missing proof against the native check. -/
def derivedAgents (proof : Option (DID → String → DID)) (rows : DID → List AgentRow)
    (runtime : DID) : List DID :=
  match proof with
  | none => []
  | some derive => (rows runtime).filterMap fun row =>
      if derive runtime row.nonce == row.did && namedOnce (rows runtime) row.did then some row.did
      else none

/-- Where a deciding transaction holds the runtime key. `route`: the runtime's
signed owner-staged route, which keeps the key it is served with. `hostAccess`:
a local access the runtime host built for itself or for an Agent it hosts;
the host derived that Agent's signer from the same key, so the access carries
the key's proof as a field, never through ambient context. `foreign`: any
other access, which holds no runtime key. Decision (release blocker on #3734):
an Agent's own self-config, the Engineer's included, is applied inside the
node through a `hostAccess`, so it must stage the same target grants the route
stages. -/
inductive KeyCarrier where
  | route
  | hostAccess
  | foreign
  deriving DecidableEq, Repr

/-- The derivation proof a carrier holds: the same fact on both paths that
hold the runtime key, and none otherwise. -/
def proofFrom (derive : DID → String → DID) : KeyCarrier → Option (DID → String → DID)
  | .route | .hostAccess => some derive
  | .foreign => none

theorem host_access_proof_is_the_route_proof (derive : DID → String → DID) :
    proofFrom derive .hostAccess = proofFrom derive .route := rfl

theorem foreign_access_controls_no_agent (derive : DID → String → DID)
    (rows : DID → List AgentRow) (runtime : DID) :
    derivedAgents (proofFrom derive .foreign) rows runtime = [] := rfl

theorem no_proof_controls_no_agent (rows : DID → List AgentRow) (runtime : DID) :
    derivedAgents none rows runtime = [] := rfl

theorem derived_agent_has_a_deriving_row (derive : DID → String → DID)
    (rows : DID → List AgentRow) (runtime owner : DID)
    (h : owner ∈ derivedAgents (some derive) rows runtime) :
    ∃ row ∈ rows runtime, row.did = owner ∧ derive runtime row.nonce = owner ∧
      namedOnce (rows runtime) owner = true := by
  unfold derivedAgents at h
  obtain ⟨row, hrow, hsome⟩ := List.mem_filterMap.mp h
  by_cases hd : (derive runtime row.nonce == row.did && namedOnce (rows runtime) row.did) = true
  · simp only [hd, if_true, Option.some.injEq] at hsome
    subst hsome
    simp only [Bool.and_eq_true, beq_iff_eq] at hd
    exact ⟨row, hrow, rfl, hd.1, hd.2⟩
  · simp [hd] at hsome

inductive Outcome where
  | denied
  | unmanaged
  | direct
  | staged (owner : DID)
  | outOfKind
  deriving BEq, DecidableEq, Repr

def Outcome.name : Outcome → String
  | .denied => "denied"
  | .unmanaged => "unmanaged"
  | .direct => "direct"
  | .staged _ => "staged"
  | .outOfKind => "out_of_kind"

/-- The owner-staged request: authority first, then the owner. A requester that
owns the document changes it itself and native ACP decides. -/
def outcome (state : State) (runtime : DID) (agentsOf : DID → List DID) (requester : DID)
    (authority : Authority) (relation : Relation) : Outcome :=
  if !authorized state requester authority then .denied
  else match foundOwner state runtime requester relation.resource relation.id with
    | none => .unmanaged
    | some owner =>
      if owner == requester then .direct
      else if stagesAs runtime agentsOf owner then .staged owner
      else .unmanaged

/-- Whether a grant names a target its operation admits. -/
def admitsTarget (runtime : DID) (agentsOf : DID → List DID) (relation : Relation) :
    Target → Bool
  | .controlledAgent => match relation.subject with
    | .actor did => (agentsOf runtime).contains did
    | _ => false
  | .declared subjects => match relation.subject with
    | .actor did => subjects.contains did
    | _ => false
  | .boundCallback callbacks => match relation.subject with
    | .entitySet "configuration" callback "reader" => callbacks.contains callback
    | _ => false

/-- The change as decided: authority first (so an unauthorized requester learns
nothing more), then the grant's target kind, then the owner. -/
def decision (state : State) (runtime : DID) (agentsOf : DID → List DID) (requester : DID)
    (authority : Authority) (relation : Relation) (grant : Bool) : Outcome :=
  if !authorized state requester authority then .denied
  else if grant && !admitsTarget runtime agentsOf relation authority.target then .outOfKind
  else outcome state runtime agentsOf requester authority relation

theorem revocation_decision_is_the_outcome (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester : DID) (authority : Authority) (relation : Relation) :
    decision state runtime agentsOf requester authority relation false =
      outcome state runtime agentsOf requester authority relation := by
  unfold decision outcome
  cases authorized state requester authority <;> simp

/-- A grant whose target its operation does not admit is never staged or
applied, whoever owns the document. -/
theorem out_of_kind_grant_is_refused (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester : DID) (authority : Authority) (relation : Relation)
    (outside : admitsTarget runtime agentsOf relation authority.target = false) :
    decision state runtime agentsOf requester authority relation true = .denied ∨
      decision state runtime agentsOf requester authority relation true = .outOfKind := by
  unfold decision
  cases authorized state requester authority <;> simp [outside]

def request (state : State) (runtime : DID) (agentsOf : DID → List DID) (requester : DID)
    (authority : Authority) (relation : Relation) (grant : Bool) : State :=
  match decision state runtime agentsOf requester authority relation grant with
  | .direct => apply state (if grant then .grantAs requester relation else .revokeAs requester relation)
  | .staged owner => ownerStaged state true owner relation grant
  | _ => state

theorem staged_only_when_authorized (state : State) (runtime : DID) (agentsOf : DID → List DID)
    (requester : DID) (authority : Authority) (relation : Relation) (owner : DID)
    (h : outcome state runtime agentsOf requester authority relation = .staged owner) :
    authorized state requester authority = true := by
  unfold outcome at h
  cases hAuth : authorized state requester authority <;> simp_all

theorem staged_owner_is_runtime_or_its_agent (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester : DID) (authority : Authority) (relation : Relation)
    (owner : DID) (h : outcome state runtime agentsOf requester authority relation = .staged owner) :
    owner = runtime ∨ owner ∈ agentsOf runtime := by
  unfold outcome at h
  split at h
  · cases h
  · split at h
    · cases h
    · rename_i found _
      split at h
      · cases h
      · split at h
        · rename_i managed
          cases h
          simp_all [stagesAs]
        · cases h

/-- A DID that only a forged Agent row names (no row naming it derives from the
runtime key) is never staged as, whoever requests and whatever they may
update: the runtime acts only as itself or an identity it controls. -/
theorem forged_row_owner_is_never_staged_as (state : State) (runtime : DID)
    (derive : DID → String → DID) (rows : DID → List AgentRow) (requester : DID)
    (authority : Authority) (relation : Relation) (owner : DID)
    (forged : ∀ row ∈ rows runtime, row.did = owner → derive runtime row.nonce ≠ owner)
    (notRuntime : owner ≠ runtime) :
    outcome state runtime (derivedAgents (some derive) rows) requester authority relation ≠
      .staged owner := by
  intro h
  rcases staged_owner_is_runtime_or_its_agent state runtime _ requester authority relation owner h
    with hrt | hmem
  · exact notRuntime hrt
  · obtain ⟨row, hrow, hdid, hder, _⟩ :=
      derived_agent_has_a_deriving_row derive rows runtime owner hmem
    exact forged row hrow hdid hder

/-- Without a derivation proof the runtime stages only as itself. -/
theorem without_proof_stages_only_as_the_runtime (state : State) (runtime : DID)
    (rows : DID → List AgentRow) (requester : DID) (authority : Authority) (relation : Relation)
    (owner : DID)
    (h : outcome state runtime (derivedAgents none rows) requester authority relation =
      .staged owner) :
    owner = runtime := by
  rcases staged_owner_is_runtime_or_its_agent state runtime _ requester authority relation owner h
    with hrt | hmem
  · exact hrt
  · simp [derivedAgents] at hmem

/-- A DID named by two rows is not an Agent the runtime controls, even when a
row's nonce derives it: anyone who may write Agent rows can copy a genuine
Agent's public binding into a second row, which refuses staging as that Agent
(fail closed) rather than choosing a row. -/
theorem duplicated_row_names_no_agent (derive : DID → String → DID)
    (rows : DID → List AgentRow) (runtime owner : DID)
    (duplicated : namedOnce (rows runtime) owner = false) :
    owner ∉ derivedAgents (some derive) rows runtime := by
  intro hmem
  obtain ⟨_, _, _, _, once⟩ := derived_agent_has_a_deriving_row derive rows runtime owner hmem
  rw [once] at duplicated
  cases duplicated

/-- Non-interference: an unauthorized requester is refused before any owner is
found, so whether the document exists and who owns it change neither the
outcome nor the state. -/
theorem unauthorized_refusal_independent_of_document (state state' : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester : DID) (authority : Authority) (relation : Relation)
    (grant : Bool)
    (refused : authorized state requester authority = false)
    (refused' : authorized state' requester authority = false) :
    outcome state runtime agentsOf requester authority relation =
        outcome state' runtime agentsOf requester authority relation ∧
      outcome state runtime agentsOf requester authority relation = .denied ∧
      request state runtime agentsOf requester authority relation grant = state := by
  simp [outcome, decision, request, refused, refused']

theorem out_of_kind_grant_changes_nothing (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester : DID) (authority : Authority) (relation : Relation)
    (outside : admitsTarget runtime agentsOf relation authority.target = false) :
    request state runtime agentsOf requester authority relation true = state := by
  unfold request
  rcases out_of_kind_grant_is_refused state runtime agentsOf requester authority relation outside
    with h | h <;> rw [h]

/-- The fixture runtime's key derives one Agent per genuine nonce. -/
def fixtureDerive : DID → String → DID
  | "runtime", "n1" => "creator-agent"
  | "runtime", "n2" => "agent"
  | "runtime", "n3" => "sibling"
  | "runtime", "n4" => "dup-agent"
  | runtime, nonce => runtime ++ "/derived/" ++ nonce

/-- Agent rows on the fixture runtime's Node: genuine rows, a forged row that
names the User `user`, a genuine nonce under the foreign DID `user2`, and a
genuine row duplicated. -/
def fixtureRows : DID → List AgentRow
  | "runtime" => [⟨"creator-agent", "n1"⟩, ⟨"agent", "n2"⟩, ⟨"sibling", "n3"⟩,
      ⟨"user", "forged"⟩, ⟨"user2", "n1"⟩, ⟨"dup-agent", "n4"⟩, ⟨"dup-agent", "n4"⟩]
  | _ => []

/-- Agent identities each fixture runtime controls, with its derivation proof. -/
def agentsOf : DID → List DID := derivedAgents (some fixtureDerive) fixtureRows

theorem forged_fixture_rows_name_no_agent :
    agentsOf "runtime" = ["creator-agent", "agent", "sibling"] ∧
      derivedAgents none fixtureRows "runtime" = [] := by
  native_decide

/-- Fixture authorities: Node `update` on the runtime's Node, and per operation
the targets it may grant. -/
def cursorAuthority : Authority := .configuration (some "node") .controlledAgent
def placementAuthority : Authority := .configuration (some "node") (.declared ["writer"])
def selectionAuthority : Authority := .configuration (some "node") (.boundCallback ["callback"])

def emptyHome : State :=
  { objects := [⟨"nodes", "node", "user"⟩],
    relations := [⟨"nodes", "node", "administrator", .actor "admin"⟩], enrolled := [] }

/-! ### Event cursor rebinding (`Automation.rebindEventCursor`)

A cursor seeded by the runtime is owned by the runtime. Its `writer` has no
manager relation, so only that creator may rebind it. -/

def runtimeCursor : State :=
  Automation.publishEventCursor emptyHome "runtime" "cursor" "node" "agent" true true

def cursorRebound (requester : String) : State :=
  let revoked := request runtimeCursor "runtime" agentsOf requester cursorAuthority
    ⟨"configuration", "cursor", "writer", .actor "agent"⟩ false
  request revoked "runtime" agentsOf requester cursorAuthority
    ⟨"configuration", "cursor", "writer", .actor "sibling"⟩ true

def cursorWritable (state : State) (agent : String) : Bool :=
  allowed 5 state agent "configuration" "cursor" "update"

theorem node_owner_cannot_rebind_a_runtime_cursor_directly :
    let direct := Automation.rebindEventCursor runtimeCursor "user" "cursor" "agent" "sibling"
    [cursorWritable direct "agent", cursorWritable direct "sibling"] = [true, false] := by
  native_decide

theorem runtime_rebinds_its_cursor_for_the_configuring_user :
    [cursorWritable (cursorRebound "user") "agent",
     cursorWritable (cursorRebound "user") "sibling",
     cursorWritable (cursorRebound "outsider") "agent",
     cursorWritable (cursorRebound "outsider") "sibling"] = [false, true, true, false] := by
  native_decide

def cursorReadable (state : State) (actor : String) : Bool :=
  allowed 5 state actor "configuration" "cursor" "read"

def cursorExists (state : State) (cursor : String) : Bool :=
  state.objects.any fun object => object.resource == "configuration" && object.id == cursor

/-- How a transaction seeds a fresh `EventSourceCursor` for `writer`.
A tenant-scoped cursor is parented strictly to its `Tenant`
(`Automation.publishTenantEventCursor`), so its configuring tenant actor creates
it directly. For a Node-scoped cursor:
- the `runtime` creates it directly (owned by `runtime`);
- any other requester holding Node authority (`authorized`, including the User
  or a Node-admin Agent such as the Engineer) has the runtime stage it as
  `runtime` once `admitsTarget` confirms `writer` is in `agentsOf runtime`, so
  every operator- or admin-seeded cursor is runtime-owned and `writer`
  revocation removes access for every non-admin Agent;
- a controlled Agent without Node authority (`agentsOf runtime`) creates it
  directly (e.g. with a held Node binding), owning it natively (`stagesAs`
  still manages it for other writers, while native object ownership stays with
  its creator);
- any other requester is denied. -/
def seedCursorDecision (state : State) (runtime : DID) (agentsOf : DID → List DID)
    (requester : DID) (authority : Authority) (writer : DID) (tenantScoped : Bool) : Outcome :=
  if tenantScoped then .direct
  else if requester == runtime then .direct
  else
    let grantRel : Relation := ⟨"configuration", "cursor", "writer", .actor writer⟩
    if authorized state requester authority then
      if !admitsTarget runtime agentsOf grantRel authority.target then .outOfKind
      else .staged runtime
    else if (agentsOf runtime).contains requester then .direct
    else .denied

/-- Seeds `cursor` only when no `configuration` document with that id already
exists (`cursorExists`), preserving any prior revocation on an existing cursor
(`Automation.existing_event_cursor_never_regrants`). -/
def seedCursor (state : State) (runtime : DID) (agentsOf : DID → List DID)
    (requester cursor node writer : DID) (authority : Authority) (tenantScoped : Bool) : State :=
  if cursorExists state cursor then state
  else match seedCursorDecision state runtime agentsOf requester authority writer tenantScoped with
  | .direct =>
      if tenantScoped then
        Automation.publishTenantEventCursor state requester cursor node writer true true
      else Automation.publishEventCursor state requester cursor node writer true true
  | .staged owner =>
      Automation.publishEventCursor state owner cursor node writer true true
  | _ => state

theorem seed_cursor_existing_preserves_state (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester cursor node writer : DID) (authority : Authority)
    (tenantScoped : Bool) (present : cursorExists state cursor = true) :
    seedCursor state runtime agentsOf requester cursor node writer authority tenantScoped = state := by
  simp [seedCursor, present]

theorem seed_cursor_unauthorized_creates_nothing (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester cursor node writer : DID) (authority : Authority)
    (notRuntime : requester ≠ runtime)
    (notAgent : (agentsOf runtime).contains requester = false)
    (refused : authorized state requester authority = false) :
    seedCursorDecision state runtime agentsOf requester authority writer false = .denied ∧
      seedCursor state runtime agentsOf requester cursor node writer authority false = state := by
  have hneq : (requester == runtime) = false := beq_false_of_ne notRuntime
  have hnotmem : requester ∉ agentsOf runtime := by
    simpa [List.contains_eq_mem] using notAgent
  have hdec : seedCursorDecision state runtime agentsOf requester authority writer false = .denied := by
    simp [seedCursorDecision, hneq, hnotmem, refused]
  refine ⟨hdec, ?_⟩
  unfold seedCursor
  split
  · rfl
  · simp [hdec]

theorem seed_cursor_out_of_kind_writer_creates_nothing (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester cursor node writer : DID) (authority : Authority)
    (notRuntime : requester ≠ runtime)
    (notAgent : (agentsOf runtime).contains requester = false)
    (outside : admitsTarget runtime agentsOf
      ⟨"configuration", "cursor", "writer", .actor writer⟩ authority.target = false) :
    (seedCursorDecision state runtime agentsOf requester authority writer false = .denied ∨
      seedCursorDecision state runtime agentsOf requester authority writer false = .outOfKind) ∧
      seedCursor state runtime agentsOf requester cursor node writer authority false = state := by
  have hneq : (requester == runtime) = false := beq_false_of_ne notRuntime
  have hnotmem : requester ∉ agentsOf runtime := by
    simpa [List.contains_eq_mem] using notAgent
  have hdec :
      seedCursorDecision state runtime agentsOf requester authority writer false = .denied ∨
        seedCursorDecision state runtime agentsOf requester authority writer false = .outOfKind := by
    unfold seedCursorDecision
    simp only [Bool.false_eq_true, ↓reduceIte, hneq]
    cases authorized state requester authority <;>
      simp [outside, hnotmem]
  refine ⟨hdec, ?_⟩
  unfold seedCursor
  split
  · rfl
  · rcases hdec with h | h <;> simp [h]

/-- Every Node-scoped cursor seeded through `seedCursor` has a registered owner
that `stagesAs` manages (`runtime` or one of `agentsOf runtime`), so any
authorized Node administrator can later rebind or move it. -/
theorem node_scoped_seeded_cursor_is_managed (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester writer : DID) (authority : Authority)
    (owner : DID)
    (h : seedCursorDecision state runtime agentsOf requester authority writer false = .direct ∧
        owner = requester ∨
      seedCursorDecision state runtime agentsOf requester authority writer false = .staged owner) :
    owner = runtime ∨ owner ∈ agentsOf runtime := by
  rcases h with ⟨hdir, rfl⟩ | hstg
  · unfold seedCursorDecision at hdir
    simp only [Bool.false_eq_true, ↓reduceIte] at hdir
    split at hdir
    · rename_i heq
      exact Or.inl (beq_iff_eq.mp heq)
    · split at hdir
      · split at hdir <;> cases hdir
      · split at hdir
        · rename_i hm
          exact Or.inr (List.contains_iff_mem.mp hm)
        · cases hdir
  · unfold seedCursorDecision at hstg
    simp only [Bool.false_eq_true, ↓reduceIte] at hstg
    split at hstg
    · cases hstg
    · split at hstg
      · split at hstg
        · cases hstg
        · cases hstg
          exact Or.inl rfl
      · split at hstg <;> cases hstg

/-- When the configuring User or a Node-admin Agent seeds a Node-scoped cursor
through `seedCursor`, the runtime owns it; a Node administrator can revoke and
rebind its writer, and re-seeding the existing cursor preserves revocation. -/
theorem user_seeded_cursor_is_rebindable_by_node_administrator :
    let seeded := seedCursor emptyHome "runtime" agentsOf "user" "cursor" "node" "agent"
      cursorAuthority false
    let adminRevoked := request seeded "runtime" agentsOf "admin" cursorAuthority
      ⟨"configuration", "cursor", "writer", .actor "agent"⟩ false
    let reseeded := seedCursor adminRevoked "runtime" agentsOf "user" "cursor" "node" "agent"
      cursorAuthority false
    let adminRebound := request reseeded "runtime" agentsOf "admin" cursorAuthority
      ⟨"configuration", "cursor", "writer", .actor "sibling"⟩ true
    let engineerHome : State := { emptyHome with
      relations := ⟨"nodes", "node", "administrator", .actor "creator-agent"⟩ :: emptyHome.relations }
    [seedCursorDecision emptyHome "runtime" agentsOf "user" cursorAuthority "agent" false,
     seedCursorDecision emptyHome "runtime" agentsOf "user" cursorAuthority "outsider" false,
     seedCursorDecision emptyHome "runtime" agentsOf "outsider" cursorAuthority "agent" false,
     seedCursorDecision emptyHome "runtime" agentsOf "agent" cursorAuthority "agent" false,
     seedCursorDecision emptyHome "runtime" agentsOf "runtime" cursorAuthority "agent" false,
     seedCursorDecision engineerHome "runtime" agentsOf "creator-agent" cursorAuthority "agent" false] =
      [.staged "runtime", .outOfKind, .denied, .direct, .direct, .staged "runtime"] ∧
    [cursorWritable seeded "agent",
     cursorReadable seeded "agent",
     cursorWritable adminRevoked "agent",
     cursorReadable adminRevoked "agent",
     cursorWritable reseeded "agent",
     cursorReadable reseeded "agent",
     cursorWritable adminRebound "agent",
     cursorWritable adminRebound "sibling"] = [true, true, false, false, false, false, false, true] := by
  native_decide

/-! ### Declared placement readers (`PackPlacementReaders`)

A placement an Agent created is owned by that Agent; the installing User may
update it through its Node parent but cannot manage its readers. -/

def agentPlacement : State :=
  { objects := [⟨"nodes", "node", "user"⟩, ⟨"configuration", "placement", "creator-agent"⟩],
    relations := [⟨"configuration", "placement", "parent", .object "nodes" "node"⟩],
    enrolled := [] }

def placementDeclared (requester : String) : State :=
  request agentPlacement "runtime" agentsOf requester placementAuthority
    (DeclaredAccess.readerRelation "configuration" "placement" "writer") true

theorem user_cannot_declare_readers_of_an_agent_placement_directly :
    let direct := PackPlacementReaders.install agentPlacement "user" [] ["writer"]
    PackPlacementReaders.readable direct "writer" = false := by native_decide

theorem placement_owner_applies_the_declaration_for_the_user :
    [PackPlacementReaders.readable (placementDeclared "user") "writer",
     PackPlacementReaders.readable (placementDeclared "outsider") "writer"] = [true, false] := by
  native_decide

/-! ### Workspace selection (`WorkspaceAndFileRequests.callbackSelectedAgentFixture`)

`workspace_selected_by` on an Agent has no manager relation: an Agent the
runtime created is selected only by the runtime. -/

def runtimeAgent : State :=
  { objects := [⟨"nodes", "node", "user"⟩, ⟨"configuration", "callback", "user"⟩,
      ⟨"agents", "target", "runtime"⟩],
    relations := [⟨"agents", "target", "parent", .object "nodes" "node"⟩,
      ⟨"configuration", "callback", "reader", .actor "creator"⟩],
    enrolled := [] }

def selection : Relation :=
  ⟨"agents", "target", "workspace_selected_by", .entitySet "configuration" "callback" "reader"⟩

def agentSelected (requester : String) : State :=
  request runtimeAgent "runtime" agentsOf requester selectionAuthority selection true

theorem user_cannot_select_a_runtime_agent_directly :
    allowed 8 (apply runtimeAgent (.grantAs "user" selection)) "creator" "agents" "target" "read"
      = false := by native_decide

theorem runtime_selects_its_agent_for_the_configuring_user :
    [allowed 8 (agentSelected "user") "creator" "agents" "target" "read",
     allowed 8 (agentSelected "outsider") "creator" "agents" "target" "read"] = [true, false] := by
  native_decide

/-! ### Readers of selected configuration (`Automation.publishEventConfiguration`,
`Automation.publishCallbackReaders`)

A Trigger, EventSource, Callback, CallbackBinding or CallbackModule is owned
by the actor that created it, often a runtime Agent such as the Engineer.
`reader` of configuration has no manager, so when a configuration actor that
did not create the document selects another Agent, only the owner may grant
that Agent `reader`. -/

def readerAuthority : Authority := .configuration (some "node") .controlledAgent

def runtimeTrigger : State :=
  { objects := [⟨"nodes", "node", "user"⟩, ⟨"configuration", "trigger", "runtime"⟩],
    relations := [⟨"configuration", "trigger", "parent", .object "nodes" "node"⟩,
      ⟨"nodes", "node", "administrator", .actor "admin"⟩],
    enrolled := [] }

def triggerReader (agent : String) : Relation :=
  ⟨"configuration", "trigger", "reader", .actor agent⟩

def triggerReadBy (requester agent : String) : State :=
  request runtimeTrigger "runtime" agentsOf requester readerAuthority (triggerReader agent) true

def triggerReadable (state : State) (agent : String) : Bool :=
  allowed 8 state agent "configuration" "trigger" "read"

theorem node_owner_cannot_grant_a_runtime_configuration_reader_directly :
    triggerReadable (apply runtimeTrigger (.grantAs "user" (triggerReader "sibling"))) "sibling"
      = false := by native_decide

theorem runtime_grants_its_configuration_reader_for_the_configuring_user :
    [triggerReadable (triggerReadBy "user" "sibling") "sibling",
     triggerReadable (triggerReadBy "admin" "sibling") "sibling",
     triggerReadable (triggerReadBy "outsider" "sibling") "sibling",
     triggerReadable (triggerReadBy "user" "outsider") "outsider"] =
      [true, true, false, false] := by
  native_decide

/-! ### Readers of runtime-owned configuration

`managed` is a document the runtime owns without a Node parent, so nobody but
the runtime manages or inherits anything on it. The runtime grants its reader
for an actor that may update the runtime's own Node. That authority reaches
only documents the runtime or one of its Agents owns: a missing document, one
another actor owns and an administrator of a different Node are refused. -/

def managedConfiguration : State :=
  { objects := [⟨"configuration", "managed", "runtime"⟩,
      ⟨"configuration", "foreign", "stranger"⟩,
      ⟨"nodes", "node", "user"⟩, ⟨"nodes", "other-node", "other-user"⟩],
    relations := [⟨"nodes", "node", "administrator", .actor "admin"⟩,
      ⟨"nodes", "other-node", "administrator", .actor "other-admin"⟩,
      ⟨"configuration", "foreign", "reader", .actor "runtime"⟩],
    enrolled := [] }

def readerOn (document : String) : Relation :=
  ⟨"configuration", document, "reader", .actor "agent"⟩

def managedReader : Relation := readerOn "managed"

def readerGranted (requester : String) : State :=
  request managedConfiguration "runtime" agentsOf requester readerAuthority managedReader true

def managedReadable (state : State) : Bool :=
  allowed 5 state "agent" "configuration" "managed" "read"

theorem node_operators_cannot_grant_managed_readers_directly :
    [managedReadable (apply managedConfiguration (.grantAs "user" managedReader)),
     managedReadable (apply managedConfiguration (.grantAs "admin" managedReader))] =
      [false, false] := by
  native_decide

theorem runtime_grants_managed_readers_for_node_operators :
    [managedReadable (readerGranted "user"), managedReadable (readerGranted "admin"),
     managedReadable (readerGranted "outsider")] = [true, true, false] := by native_decide

def readerOutcome (requester document : String) : Outcome :=
  decision managedConfiguration "runtime" agentsOf requester readerAuthority (readerOn document) true

theorem reader_authority_reaches_only_managed_documents :
    [readerOutcome "admin" "missing", readerOutcome "admin" "foreign",
     readerOutcome "other-admin" "managed",
     decision managedConfiguration "runtime" agentsOf "admin"
       (.configuration none .controlledAgent) managedReader true] =
    [.unmanaged, .unmanaged, .denied, .denied] := by native_decide

theorem reader_refusal_ignores_the_document :
    [readerOutcome "outsider" "missing", readerOutcome "outsider" "managed",
     readerOutcome "outsider" "foreign", readerOutcome "other-admin" "missing",
     readerOutcome "other-admin" "foreign"] =
    [.denied, .denied, .denied, .denied, .denied] := by native_decide

/-- How a configuration actor issues a change of a relation only the document's
owner manages, on a home whose document access runs on `provider`. -/
inductive Route where
  /-- The actor changes the relation itself, and native ACP decides. -/
  | direct
  /-- The actor requests the change owner-staged (`decision`). -/
  | ownerStaged
  deriving DecidableEq, Repr

/-- Decision (gents#3831): on the node's own store a configuration actor changes
an owner-managed relation itself, as before; native ACP admits it for the
owner and for the init User's admin relation, and refuses anyone else. A Vera
home has no admin relation that reaches a document, so a change by an actor
that does not own the document is refused there. On a Vera home the actor
changes a document it owns itself, and requests any other change
owner-staged: the runtime makes it as the owner when the owner is the runtime
or one of its Agents, and nobody makes it when another identity owns the
document. The actor's own document never waits on the Node authority the
owner-staged request asks for. -/
def configurationGrantRoute (provider : DocumentAcpChoice.Provider) (actorOwns : Bool) : Route :=
  match provider, actorOwns with
  | .nodeStore, _ => .direct
  | .embeddedVera, true => .direct
  | .embeddedVera, false => .ownerStaged

theorem a_home_on_the_node_store_grants_configuration_as_before (actorOwns : Bool) :
    configurationGrantRoute .nodeStore actorOwns = .direct := rfl

theorem an_owner_grants_its_own_configuration_on_any_home
    (provider : DocumentAcpChoice.Provider) :
    configurationGrantRoute provider true = .direct := by
  cases provider <;> rfl

/-- On a Vera home a grant on configuration the actor does not own is requested
owner-staged, and a change it makes is made by the document's owner: by the
requester only when it owns the document, otherwise by the runtime as an owner
that is the runtime or one of its Agents. -/
theorem a_vera_home_grants_configuration_only_as_its_owner (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester : DID) (authority : Authority) (relation : Relation)
    (owner : DID) :
    configurationGrantRoute .embeddedVera false = .ownerStaged ∧
      (outcome state runtime agentsOf requester authority relation = .direct →
        foundOwner state runtime requester relation.resource relation.id = some requester) ∧
      (outcome state runtime agentsOf requester authority relation = .staged owner →
        owner = runtime ∨ owner ∈ agentsOf runtime) := by
  refine ⟨rfl, ?_, staged_owner_is_runtime_or_its_agent state runtime agentsOf requester
    authority relation owner⟩
  intro direct
  unfold outcome at direct
  cases hA : authorized state requester authority <;>
    cases hF : foundOwner state runtime requester relation.resource relation.id <;>
    simp only [hA, hF, Bool.not_false, Bool.not_true, ite_true, ite_false, reduceCtorEq,
      Bool.false_eq_true] at direct
  rename_i found
  by_cases same : found = requester
  · simp [same]
  · have differs : (found == requester) = false := by simpa using same
    simp only [differs] at direct
    by_cases staged : stagesAs runtime agentsOf found = true <;>
      simp [staged] at direct

/-- A document owned by neither the runtime nor one of its Agents is never
staged, even for a requester that may update it. -/
theorem unmanaged_owner_is_not_staged :
    let foreign : State := { agentPlacement with
      objects := [⟨"nodes", "node", "user"⟩, ⟨"configuration", "placement", "stranger"⟩] }
    outcome foreign "runtime" agentsOf "user" placementAuthority
      (DeclaredAccess.readerRelation "configuration" "placement" "writer") = .unmanaged := by
  native_decide

/-- A placement owned by `owner` under a Node that `admin` administers, so
`admin` holds Node `update`. -/
def placementOwnedBy (owner : String) : State :=
  { objects := [⟨"nodes", "node", "user"⟩, ⟨"configuration", "placement", owner⟩],
    relations := [⟨"configuration", "placement", "parent", .object "nodes" "node"⟩,
      ⟨"nodes", "node", "administrator", .actor "admin"⟩],
    enrolled := [] }

/-- The administrator's declared-reader grant on a placement owned by `owner`,
with or without the runtime's derivation proof. -/
def ownerRowOutcome (owner : String) (proof : Bool) : Outcome :=
  decision (placementOwnedBy owner) "runtime"
    (derivedAgents (if proof then some fixtureDerive else none) fixtureRows) "admin"
    placementAuthority (DeclaredAccess.readerRelation "configuration" "placement" "writer") true

/-- The administrator may request the change, but the runtime never stages as
a DID a forged row names, as a foreign DID under a genuine nonce, as a
duplicated genuine Agent, or as any Agent without its derivation proof; a
genuine Agent's placement is staged. -/
theorem owner_rows_follow_the_derivation_proof :
    [ownerRowOutcome "user" true, ownerRowOutcome "user2" true, ownerRowOutcome "dup-agent" true,
     ownerRowOutcome "creator-agent" false] =
      [.unmanaged, .unmanaged, .unmanaged, .unmanaged] ∧
    ownerRowOutcome "creator-agent" true = .staged "creator-agent" := by
  native_decide

/-- Out-of-kind targets: a cursor writer that is no Agent the runtime
controls, a placement reader the placement does not declare, and a callback
not bound to the Agent are refused; a writer of the cursor, which holds
document `update` but no Node authority, is denied. -/
theorem out_of_kind_targets_are_refused :
    [decision runtimeCursor "runtime" agentsOf "user" cursorAuthority
        ⟨"configuration", "cursor", "writer", .actor "outsider"⟩ true,
     decision agentPlacement "runtime" agentsOf "user" placementAuthority
        (DeclaredAccess.readerRelation "configuration" "placement" "outsider") true,
     decision runtimeAgent "runtime" agentsOf "user" selectionAuthority
        ⟨"agents", "target", "workspace_selected_by", .entitySet "configuration" "unbound" "reader"⟩
        true] = [.outOfKind, .outOfKind, .outOfKind] ∧
    allowed 5 runtimeCursor "agent" "configuration" "cursor" "update" = true ∧
    decision runtimeCursor "runtime" agentsOf "agent" cursorAuthority
        ⟨"configuration", "cursor", "writer", .actor "outsider"⟩ true = .denied := by
  native_decide

/-! ### Embedded applies by the host

An embedded apply through a host access decides every owner-staged change as
the route does: the target kinds, the owners staged as and the outcome are
the same functions of the same proof. -/

/-- The decision through a carrier, given the runtime's Agent rows. -/
def carriedDecision (carrier : KeyCarrier) (derive : DID → String → DID)
    (rows : DID → List AgentRow) (state : State) (runtime requester : DID)
    (authority : Authority) (relation : Relation) (grant : Bool) : Outcome :=
  decision state runtime (derivedAgents (proofFrom derive carrier) rows) requester authority
    relation grant

theorem host_access_decides_as_the_route (derive : DID → String → DID)
    (rows : DID → List AgentRow) (state : State) (runtime requester : DID)
    (authority : Authority) (relation : Relation) (grant : Bool) :
    carriedDecision .hostAccess derive rows state runtime requester authority relation grant =
      carriedDecision .route derive rows state runtime requester authority relation grant := rfl

/-- A cursor writer is admitted only as an Agent the carrier proves the
runtime controls: through a host access the derived Agent is staged and a
forged row or an outsider is refused by kind; without the key every Agent is
refused by kind. -/
def hostCursorGrant (carrier : KeyCarrier) (target : String) : Outcome :=
  carriedDecision carrier fixtureDerive fixtureRows runtimeCursor "runtime" "user" cursorAuthority
    ⟨"configuration", "cursor", "writer", .actor target⟩ true

theorem host_access_stages_only_controlled_cursor_writers :
    [hostCursorGrant .hostAccess "sibling", hostCursorGrant .hostAccess "user",
     hostCursorGrant .hostAccess "outsider", hostCursorGrant .foreign "sibling"] =
      [.staged "runtime", .outOfKind, .outOfKind, .outOfKind] := by
  native_decide

/-! ### Transport independence

An owner-staged change is requested either in the requester's own
configuration transaction on the runtime's node (`embedded`) or through the
runtime's signed owner-staged route (`Identity.SignedCommand.decideCommand`).
The route never sends the requester's own relationship change to native ACP;
once it admits the command it opens an embedded transaction as the signer and
decides it with the same `outcome`. So the result depends only on who requests
what, never on the transport. Every node a client writes through over HTTP
serves this route, including the in-process node of an offline command. -/

inductive RouteResponse where
  | refused (decision : Identity.SignedCommand.CommandDecision)
  | decided (result : Outcome)
  deriving BEq, DecidableEq, Repr

def overHttp (authorityMatches : Bool) (caller : Option DID) (signer : DID)
    (signatureValid : Bool) (state : State) (runtime : DID) (agentsOf : DID → List DID)
    (authority : Authority) (relation : Relation) : RouteResponse :=
  match Identity.SignedCommand.decideCommand authorityMatches caller signer signatureValid with
  | .executes => .decided (outcome state runtime agentsOf signer authority relation)
  | refusal => .refused refusal

/-- For every requester, authority and relation, an admitted command decides
exactly what the requester's embedded transaction decides. -/
theorem outcome_is_transport_independent (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester : DID) (authority : Authority) (relation : Relation) :
    overHttp true (some requester) requester true state runtime agentsOf authority relation =
      .decided (outcome state runtime agentsOf requester authority relation) := by
  simp [overHttp, Identity.SignedCommand.decideCommand]

/-- The route decides only for its authenticated signer, and then exactly as
that signer's embedded request. -/
theorem route_decides_only_for_its_signer (authorityMatches : Bool) (caller : Option DID)
    (signer : DID) (signatureValid : Bool) (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (authority : Authority) (relation : Relation) (result : Outcome)
    (h : overHttp authorityMatches caller signer signatureValid state runtime agentsOf authority
      relation = .decided result) :
    caller = some signer ∧ result = outcome state runtime agentsOf signer authority relation := by
  unfold overHttp at h
  split at h
  · rename_i executes
    cases h
    exact ⟨(Identity.SignedCommand.command_executes_only_for_its_authenticated_signer
      _ _ _ _ executes).2.1, rfl⟩
  · cases h

/-- No existence oracle over HTTP either: an admitted requester that may not
request the change gets the same `denied` whether the document exists and
whoever owns it. -/
theorem route_refusal_independent_of_document (state state' : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester : DID) (authority : Authority) (relation : Relation)
    (refused : authorized state requester authority = false)
    (refused' : authorized state' requester authority = false) :
    overHttp true (some requester) requester true state runtime agentsOf authority relation =
        overHttp true (some requester) requester true state' runtime agentsOf authority relation ∧
      overHttp true (some requester) requester true state runtime agentsOf authority relation =
        .decided .denied := by
  simp [outcome_is_transport_independent, outcome, refused, refused']

def readerRequesters : List String := ["user", "admin", "outsider", "other-admin"]
def readerDocuments : List String := ["managed", "missing", "foreign"]

def readerHttp (requester document : String) : RouteResponse :=
  overHttp true (some requester) requester true managedConfiguration "runtime" agentsOf
    readerAuthority (readerOn document)

theorem reader_fixture_agrees_across_transports :
    (readerRequesters.all fun requester => readerDocuments.all fun document =>
      readerHttp requester document == .decided (readerOutcome requester document)) = true := by
  native_decide

/-- Route refusals precede the document: a bearer that is not the signer, an
anonymous caller and an invalid signature are refused for the Node owner too,
and a command addressed to another endpoint is misdirected. -/
theorem route_refuses_unauthenticated_commands :
    [overHttp true (some "admin") "user" true managedConfiguration "runtime" agentsOf
        readerAuthority managedReader,
     overHttp true none "user" true managedConfiguration "runtime" agentsOf
        readerAuthority managedReader,
     overHttp true (some "user") "user" false managedConfiguration "runtime" agentsOf
        readerAuthority managedReader,
     overHttp false (some "user") "user" true managedConfiguration "runtime" agentsOf
        readerAuthority managedReader] =
    [.refused .forbidden, .refused .forbidden, .refused .forbidden, .refused .misdirected] := by
  native_decide

def RouteResponse.name : RouteResponse → String
  | .refused .misdirected => "misdirected"
  | .refused .forbidden => "forbidden"
  | .refused .executes => "executes"
  | .decided result => result.name

/-! ### Applying configuration over HTTP

The runtime cannot join a client's HTTP transaction: native DefraDB accepts a
relationship change inside a transaction only in one the node itself began.
So each owner-staged change of a client's apply is its own route command,
decided by `outcome` as the signer, outside the transaction that writes the
documents implying it.

External premise: when another committed transaction deletes or changes rows
an open transaction read, DefraDB refuses that transaction's commit ("a range
scan lost to a newer delete") without an abort receipt, so the client cannot
know it may replay. An open HTTP transaction therefore must not read documents
that a separate owner-staged command then modifies. An apply that needs
owner-staged revocations runs in three steps:

* PLAN: a pass that commits nothing determines the revocations and grants the
  apply needs. Its transaction, with any client-signed graph it
  dispatched, is discarded; only a confirmed discard proves none of its writes
  can commit, so otherwise nothing is revoked and the apply is not run again
  (`planDiscarded`). A confirmed discard proves the PLAN transaction did not
  commit, not that its signed graph is invalid; rerunning after a dispatched
  client-signed write therefore also requires the caller's explicit replay
  authorization, the residual being exactly `SignedConflictRebuild`'s: the
  callback re-reads its inputs, has no effects outside its transaction, and
  every attempt signs afresh. WRITE signs its graph afresh.
  External premise: a client-signed HTTP endpoint refuses unsigned mutations,
  and the revocations an apply needs can depend on its own writes, so PLAN
  cannot skip or unsign them.
* REVOKE: each planned revocation is its own route command, sent before any
  write transaction is open. The first refusal aborts the apply before any
  write; revocations already decided stay, so access can only end up narrower.
* WRITE: the client's transaction begins, re-reads and recomputes the
  revocations its state now implies. Unless that is exactly the plan, the
  apply is refused (`planChanged`): nothing commits and the completed
  revocations stay; they are never granted back. Grants are sent after the
  commit, by the post-commit grant owner (`CommittedRelationshipsIncomplete`):
  the first refusal is the apply's error, the documents stay committed and
  that grant and the ones after it are pending, so access is never granted for
  documents that were not committed.

In the requester's embedded transaction the same refusal rolls back the whole
apply instead, and no plan is needed. -/

def Outcome.refused : Outcome → Bool
  | .denied | .unmanaged | .outOfKind => true
  | _ => false

/-- Decide `changes` in order as `requester`, stopping at the first refusal:
the state reached, and the changes not decided (the refused one first). -/
def decideInOrder (runtime : DID) (agentsOf : DID → List DID) (requester : DID)
    (authority : Authority) (grant : Bool) : State → List Relation → State × List Relation
  | state, [] => (state, [])
  | state, relation :: rest =>
    if (decision state runtime agentsOf requester authority relation grant).refused then
      (state, relation :: rest)
    else decideInOrder runtime agentsOf requester authority grant
      (request state runtime agentsOf requester authority relation grant) rest

inductive HttpApply where
  | applied
  | aborted
  | planChanged
  | planUnconfirmed
  | committedIncomplete (pending : List Relation)
  deriving BEq, Repr

def HttpApply.name : HttpApply → String
  | .applied => "applied"
  | .aborted => "aborted"
  | .planChanged => "plan_changed"
  | .planUnconfirmed => "plan_unconfirmed"
  | .committedIncomplete _ => "committed_incomplete"

/-- The apply committed no documents: a refused revocation or a changed plan. -/
def HttpApply.uncommitted : HttpApply → Bool
  | .aborted | .planChanged | .planUnconfirmed => true
  | _ => false

structure HttpApplyResult where
  state : State
  committed : Bool
  result : HttpApply

/-- PLAN determined `revocations` and `grants`; `planDiscarded` is the native
observation that its transaction was confirmed discarded; REVOKE decides the
revocations; `planHolds` is WRITE's revalidation, a native observation: the
revocations it recomputed from the state it read are exactly the plan. WRITE
commits only when the plan holds. -/
def revokeThenWrite (state : State) (runtime : DID) (agentsOf : DID → List DID) (requester : DID)
    (authority : Authority) (revocations grants : List Relation) (planHolds : Bool) :
    HttpApplyResult :=
  match decideInOrder runtime agentsOf requester authority false state revocations with
  | (revoked, _ :: _) => ⟨revoked, false, .aborted⟩
  | (revoked, []) =>
    if planHolds then
      match decideInOrder runtime agentsOf requester authority true revoked grants with
      | (granted, []) => ⟨granted, true, .applied⟩
      | (granted, pending) => ⟨granted, true, .committedIncomplete pending⟩
    else ⟨revoked, false, .planChanged⟩

/-- The same apply in the requester's embedded transaction: all or nothing. -/
def applyEmbedded (state : State) (runtime : DID) (agentsOf : DID → List DID) (requester : DID)
    (authority : Authority) (revocations grants : List Relation) : Option State :=
  match decideInOrder runtime agentsOf requester authority false state revocations with
  | (revoked, []) =>
    match decideInOrder runtime agentsOf requester authority true revoked grants with
    | (granted, []) => some granted
    | _ => none
  | _ => none

theorem revocation_request_is_no_wider (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester : DID) (authority : Authority) (relation x : Relation)
    (h : x ∈ (request state runtime agentsOf requester authority relation false).relations) :
    x ∈ state.relations := by
  unfold request at h
  rw [revocation_decision_is_the_outcome] at h
  split at h
  · simp only [apply, Bool.false_eq_true, if_false] at h
    split at h
    · exact (List.mem_filter.mp h).1
    · exact h
  · simp only [ownerStaged, apply, Bool.false_eq_true, if_false, Bool.not_true] at h
    split at h
    · exact (List.mem_filter.mp h).1
    · exact h
  · exact h

theorem revocations_are_no_wider (runtime : DID) (agentsOf : DID → List DID) (requester : DID)
    (authority : Authority) (revocations : List Relation) (state : State) (x : Relation)
    (h : x ∈ (decideInOrder runtime agentsOf requester authority false state
      revocations).1.relations) :
    x ∈ state.relations := by
  induction revocations generalizing state with
  | nil => exact h
  | cons relation rest ih =>
    unfold decideInOrder at h
    split at h
    · exact h
    · exact revocation_request_is_no_wider state runtime agentsOf requester authority relation x
        (ih _ h)

/-- A refused revocation or a changed plan commits no documents, and access
ends up no wider than before the apply. -/
theorem revokeThenWrite_aborted_apply_commits_nothing_and_is_no_wider (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester : DID) (authority : Authority)
    (revocations grants : List Relation) (planHolds : Bool)
    (h : (revokeThenWrite state runtime agentsOf requester authority revocations grants
      planHolds).result.uncommitted = true) :
    (revokeThenWrite state runtime agentsOf requester authority revocations grants
        planHolds).committed = false ∧
      ∀ x ∈ (revokeThenWrite state runtime agentsOf requester authority revocations
        grants planHolds).state.relations, x ∈ state.relations := by
  have wider := revocations_are_no_wider runtime agentsOf requester authority revocations state
  unfold revokeThenWrite at h ⊢
  split at h
  · rename_i revoked rest hd tl hsplit
    rw [hsplit] at wider
    exact ⟨rfl, fun x hx => wider x hx⟩
  · rename_i revoked hsplit
    rw [hsplit] at wider
    cases planHolds with
    | false =>
      simp only [Bool.false_eq_true, if_false] at h ⊢
      exact ⟨trivial, fun x hx => wider x hx⟩
    | true =>
      simp only [if_true] at h
      split at h <;> simp [HttpApply.uncommitted] at h

/-- Revalidation: when every planned revocation was decided but WRITE no longer
derives exactly the plan (`planHolds = false`), the apply is refused, commits nothing, keeps the
completed revocations and is no wider than before. -/
theorem revokeThenWrite_changed_plan_is_refused_and_no_wider (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester : DID) (authority : Authority)
    (revocations grants : List Relation)
    (decided : (decideInOrder runtime agentsOf requester authority false state revocations).2 = []) :
    let applied := revokeThenWrite state runtime agentsOf requester authority revocations grants
      false
    applied.result = .planChanged ∧ applied.committed = false ∧
      applied.state = (decideInOrder runtime agentsOf requester authority false state
        revocations).1 ∧
      ∀ x ∈ applied.state.relations, x ∈ state.relations := by
  have wider := revocations_are_no_wider runtime agentsOf requester authority revocations state
  unfold revokeThenWrite
  generalize hd : decideInOrder runtime agentsOf requester authority false state revocations = d
    at decided wider
  obtain ⟨revoked, rest⟩ := d
  simp only at decided
  subst decided
  exact ⟨rfl, rfl, rfl, fun x hx => wider x hx⟩

/-- A refused grant is reported only after the documents committed, with the
refused grant and the ones after it pending. -/
theorem revokeThenWrite_refused_grant_is_reported_after_commit (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester : DID) (authority : Authority)
    (revocations grants : List Relation) (planHolds : Bool) (pending : List Relation)
    (h : (revokeThenWrite state runtime agentsOf requester authority revocations grants
      planHolds).result = .committedIncomplete pending) :
    (revokeThenWrite state runtime agentsOf requester authority revocations grants
        planHolds).committed = true ∧
      pending ≠ [] := by
  unfold revokeThenWrite at h ⊢
  split at h
  · cases h
  · split at h
    · split at h
      · cases h
      · rename_i _ _ _ granted rest hrest _
        cases h
        simp only [*]
        exact ⟨rfl, hrest⟩
    · cases h

/-- When nothing is refused and no concurrent change makes WRITE derive a
different plan, the HTTP apply reaches exactly the state of the same
requester's embedded transaction. -/
theorem revokeThenWrite_http_apply_agrees_with_embedded (state result : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester : DID) (authority : Authority)
    (revocations grants : List Relation)
    (h : applyEmbedded state runtime agentsOf requester authority revocations grants =
      some result) :
    revokeThenWrite state runtime agentsOf requester authority revocations grants true =
      ⟨result, true, .applied⟩ := by
  unfold applyEmbedded at h
  unfold revokeThenWrite
  split at h
  · rename_i hrev
    rw [hrev]
    split at h
    · rename_i hgrant
      cases h
      simp [hgrant]
    · cases h
  · cases h

/-- The HTTP apply: nothing is revoked or written unless PLAN's transaction was
confirmed discarded. -/
def applyOverHttp (state : State) (runtime : DID) (agentsOf : DID → List DID) (requester : DID)
    (authority : Authority) (revocations grants : List Relation) (planDiscarded planHolds : Bool) :
    HttpApplyResult :=
  if planDiscarded then
    revokeThenWrite state runtime agentsOf requester authority revocations grants planHolds
  else ⟨state, false, .planUnconfirmed⟩

/-- A refused revocation, a changed plan or an unconfirmed planning discard
commits no documents, and access ends up no wider than before the apply. -/
theorem aborted_apply_commits_nothing_and_is_no_wider (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester : DID) (authority : Authority)
    (revocations grants : List Relation) (planDiscarded planHolds : Bool)
    (h : (applyOverHttp state runtime agentsOf requester authority revocations grants
      planDiscarded planHolds).result.uncommitted = true) :
    (applyOverHttp state runtime agentsOf requester authority revocations grants
        planDiscarded planHolds).committed = false ∧
      ∀ x ∈ (applyOverHttp state runtime agentsOf requester authority revocations
        grants planDiscarded planHolds).state.relations, x ∈ state.relations := by
  cases planDiscarded with
  | false => exact ⟨rfl, fun _ hx => hx⟩
  | true =>
    exact revokeThenWrite_aborted_apply_commits_nothing_and_is_no_wider state runtime agentsOf
      requester authority revocations grants planHolds h

/-- Revalidation: when PLAN was discarded and every planned revocation was
decided but WRITE no longer derives exactly the plan, the apply is refused,
commits nothing, keeps the completed revocations and is no wider. -/
theorem changed_plan_is_refused_and_no_wider (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester : DID) (authority : Authority)
    (revocations grants : List Relation)
    (decided : (decideInOrder runtime agentsOf requester authority false state revocations).2 = []) :
    let applied := applyOverHttp state runtime agentsOf requester authority revocations grants
      true false
    applied.result = .planChanged ∧ applied.committed = false ∧
      applied.state = (decideInOrder runtime agentsOf requester authority false state
        revocations).1 ∧
      ∀ x ∈ applied.state.relations, x ∈ state.relations :=
  revokeThenWrite_changed_plan_is_refused_and_no_wider state runtime agentsOf requester authority
    revocations grants decided

/-- A refused grant is reported only after the documents committed. -/
theorem refused_grant_is_reported_after_commit (state : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester : DID) (authority : Authority)
    (revocations grants : List Relation) (planDiscarded planHolds : Bool) (pending : List Relation)
    (h : (applyOverHttp state runtime agentsOf requester authority revocations grants
      planDiscarded planHolds).result = .committedIncomplete pending) :
    (applyOverHttp state runtime agentsOf requester authority revocations grants
        planDiscarded planHolds).committed = true ∧ pending ≠ [] := by
  cases planDiscarded with
  | false => cases h
  | true =>
    exact revokeThenWrite_refused_grant_is_reported_after_commit state runtime agentsOf requester
      authority revocations grants planHolds pending h

/-- With PLAN confirmed discarded, nothing refused and no concurrent change, the
HTTP apply reaches exactly the state of the requester's embedded transaction. -/
theorem http_apply_agrees_with_embedded (state result : State) (runtime : DID)
    (agentsOf : DID → List DID) (requester : DID) (authority : Authority)
    (revocations grants : List Relation)
    (h : applyEmbedded state runtime agentsOf requester authority revocations grants =
      some result) :
    applyOverHttp state runtime agentsOf requester authority revocations grants true true =
      ⟨result, true, .applied⟩ :=
  revokeThenWrite_http_apply_agrees_with_embedded state result runtime agentsOf requester
    authority revocations grants h

/-- Event cursor rebinding over HTTP, one apply per requester: the
configuring User's apply revokes the old writer and grants the new one, as in
its embedded transaction; an outsider's apply aborts on the revocation and
changes nothing; an outsider's grant-only apply commits and reports the
refused grant pending. -/
def cursorWriter (agent : String) : Relation := ⟨"configuration", "cursor", "writer", .actor agent⟩

def cursorApply (requester : String) (revocations grants : List Relation) : HttpApplyResult :=
  applyOverHttp runtimeCursor "runtime" agentsOf requester cursorAuthority revocations grants
    true true

theorem cursor_rebind_over_http_follows_the_ordering :
    let user := cursorApply "user" [cursorWriter "agent"] [cursorWriter "sibling"]
    let aborted := cursorApply "outsider" [cursorWriter "agent"] [cursorWriter "sibling"]
    let incomplete := cursorApply "outsider" [] [cursorWriter "sibling"]
    [user.result.name, aborted.result.name, incomplete.result.name] =
      ["applied", "aborted", "committed_incomplete"] ∧
    [user.committed, aborted.committed, incomplete.committed] = [true, false, true] ∧
    [cursorWritable user.state "agent", cursorWritable user.state "sibling",
     cursorWritable aborted.state "agent", cursorWritable aborted.state "sibling",
     cursorWritable incomplete.state "sibling"] = [false, true, true, false, false] ∧
    ((applyEmbedded runtimeCursor "runtime" agentsOf "user" cursorAuthority
      [cursorWriter "agent"] [cursorWriter "sibling"]).map State.relations ==
        some user.state.relations) = true := by
  native_decide

/-- One HTTP apply per requester and direction on the runtime-owned document,
for the route's generated cases: a revocation-only apply and a grant-only apply
of `managedReader`. In `replan` a concurrent change makes WRITE derive
revocations other than the plan. -/
def readerApply (requester direction : String) : HttpApplyResult :=
  let (revocations, grants) :=
    if direction == "grant" then ([], [managedReader]) else ([managedReader], [])
  applyOverHttp managedConfiguration "runtime" agentsOf requester readerAuthority revocations
    grants true (direction != "replan")

theorem reader_apply_refusals_follow_the_ordering :
    [(readerApply "admin" "revoke").result.name, (readerApply "admin" "grant").result.name,
     (readerApply "outsider" "revoke").result.name,
     (readerApply "outsider" "grant").result.name,
     (readerApply "admin" "replan").result.name,
     (readerApply "outsider" "replan").result.name] =
      ["applied", "applied", "aborted", "committed_incomplete", "plan_changed", "aborted"] ∧
    [(readerApply "outsider" "revoke").committed, (readerApply "outsider" "grant").committed,
     (readerApply "admin" "replan").committed] = [false, true, false] := by
  native_decide

end Identity.OwnerStaged
