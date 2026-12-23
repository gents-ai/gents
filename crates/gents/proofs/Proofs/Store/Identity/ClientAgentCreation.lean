import Proofs.Store.Identity.Household
import Lean

namespace Identity.ClientAgentCreation
open Lean Identity.Household

/-- The client-signed route is requested explicitly for Agent creates in an
HTTP desired-state plan. Other collections and updates retain their existing
route. These facts describe adapter capability and verified external results;
they are not an alternative database authorization policy. -/
structure Input where
  clientIntent : Bool
  agentCollection : Bool
  create : Bool
  http : Bool
  signerAvailable : Bool
  supported : Bool
  signerMatchesBearer : Bool
  inputMatchesGraph : Bool
  trustedSchema : Bool
  graphVerified : Bool
  transportReady : Bool
  nativeAuthorized : Bool
  deriving Repr

inductive Route where
  | native | signed | refuse
  deriving BEq, DecidableEq, Repr

def route (input : Input) : Route :=
  if !input.clientIntent || !input.agentCollection || !input.create then .native
  else if input.http && input.signerAvailable && input.supported && input.signerMatchesBearer &&
      input.inputMatchesGraph && input.trustedSchema && input.graphVerified && input.transportReady then .signed
  else .refuse

theorem required_create_never_falls_back (input : Input)
    (required : input.clientIntent = true) (agent : input.agentCollection = true)
    (create : input.create = true) : route input ≠ .native := by
  simp [route, required, agent, create] <;> split <;> decide

theorem signer_mismatch_refuses (input : Input)
    (required : input.clientIntent = true) (agent : input.agentCollection = true)
    (create : input.create = true) (mismatch : input.signerMatchesBearer = false) :
    route input = .refuse := by
  simp [route, required, agent, create, mismatch]

/-- Unknown commit is not modeled as a successful or aborted transaction.
The committed state is conditional on the native create gate and verified
client signature; ACP grants and their outcome are separate operations. -/
inductive CommitObservation where
  | aborted | unknown | committed
  deriving BEq, DecidableEq, Repr

def signedCreate (input : Input) (state : State) (signer bearer docId : String)
    (commit : CommitObservation) : Option State :=
  if route input != .signed || !input.nativeAuthorized || signer.isEmpty || signer != bearer then some state
  else match commit with
    | .aborted => some state
    | .unknown => none
    | .committed => some (directCreate state signer "agents" docId true true)

theorem unknown_commit_is_not_assumed (input : Input) (state : State) (signer docId : String)
    (signed : route input = .signed) (authorized : input.nativeAuthorized = true)
    (nonempty : signer.isEmpty = false) :
    signedCreate input state signer signer docId .unknown = none := by
  have sameRoute : (Route.signed != Route.signed) = false := by decide
  simp [signedCreate, signed, authorized, nonempty, sameRoute]

theorem fresh_signed_agent_is_owned_by_signer (input : Input) (state : State) (signer docId : String)
    (signed : route input = .signed) (authorized : input.nativeAuthorized = true)
    (nonempty : signer.isEmpty = false)
    (fresh : state.objects.any (fun object => object.resource == "agents" && object.id == docId) = false) :
    signedCreate input state signer signer docId .committed =
      some { state with objects := ⟨"agents", docId, signer⟩ :: state.objects } := by
  have sameRoute : (Route.signed != Route.signed) = false := by decide
  simp [signedCreate, signed, authorized, nonempty, directCreate, fresh, sameRoute]

theorem signed_create_adds_no_implicit_grants (input : Input) (state after : State)
    (signer bearer docId : String) (commit : CommitObservation)
    (result : signedCreate input state signer bearer docId commit = some after) :
    after.relations = state.relations := by
  unfold signedCreate at result
  split at result
  · cases result; rfl
  · cases commit with
    | aborted => cases result; rfl
    | unknown => simp at result
    | committed =>
      cases result
      exact direct_create_has_no_implicit_relations state signer "agents" docId true true

inductive GrantObservation where
  | incomplete | complete | unknown
  deriving BEq, DecidableEq, Repr

inductive Publication where
  | nativeRoute | unchanged | unknownCommit | committedIncomplete | committedComplete | committedGrantUnknown
  deriving BEq, DecidableEq, Repr

/-- A committed-but-incomplete outcome is a returned observation, not a
durable recovery marker. A caller retains intended grants; an unknown commit or
grant outcome cannot establish publication or justify blind replay. -/
def publication (input : Input) (commit : CommitObservation) (grants : GrantObservation) : Publication :=
  match route input with
  | .native => .nativeRoute
  | .refuse => .unchanged
  | .signed =>
    if !input.nativeAuthorized then .unchanged
    else match commit with
      | .aborted => .unchanged
      | .unknown => .unknownCommit
      | .committed => match grants with
        | .incomplete => .committedIncomplete
        | .complete => .committedComplete
        | .unknown => .committedGrantUnknown

theorem unknown_grant_remains_unknown (input : Input) (signed : route input = .signed)
    (authorized : input.nativeAuthorized = true) :
    publication input .committed .unknown = .committedGrantUnknown := by
  simp [publication, signed, authorized]

structure Case where
  name : String
  input : Input
  commit : CommitObservation
  grants : GrantObservation

def validInput : Input := ⟨true, true, true, true, true, true, true, true, true, true, true, true⟩

def cases : List Case :=
  [ ⟨"signed-commit", validInput, .committed, .complete⟩
  , ⟨"grant-failed", validInput, .committed, .incomplete⟩
  , ⟨"grant-unknown", validInput, .committed, .unknown⟩
  , ⟨"commit-unknown", validInput, .unknown, .unknown⟩
  , ⟨"transaction-aborted", validInput, .aborted, .complete⟩
  , ⟨"native-denied", { validInput with nativeAuthorized := false }, .committed, .complete⟩
  , ⟨"no-signer", { validInput with signerAvailable := false }, .committed, .complete⟩
  , ⟨"unsupported", { validInput with supported := false }, .committed, .complete⟩
  , ⟨"foreign-signer", { validInput with signerMatchesBearer := false }, .committed, .complete⟩
  , ⟨"mismatched-input", { validInput with inputMatchesGraph := false }, .committed, .complete⟩
  , ⟨"untrusted-schema", { validInput with trustedSchema := false }, .committed, .complete⟩
  , ⟨"invalid-graph", { validInput with graphVerified := false }, .committed, .complete⟩
  , ⟨"transport-failed", { validInput with transportReady := false }, .committed, .complete⟩
  , ⟨"non-http", { validInput with http := false }, .committed, .complete⟩
  , ⟨"agent-update", { validInput with create := false }, .committed, .complete⟩
  , ⟨"other-collection", { validInput with agentCollection := false }, .committed, .complete⟩
  , ⟨"ordinary-caller", { validInput with clientIntent := false }, .committed, .complete⟩ ]

/-- Arbitrary application collections are signable only with SDL the caller
explicitly supplied as its own authored input. A remote schema is an observation,
not authority to choose the bytes signed by the User. -/
inductive DocumentSchemaSource where
  | authored | remote
  deriving BEq, DecidableEq, Repr

structure DocumentCreateInput where
  source : DocumentSchemaSource
  singleCollection : Bool
  applicationCollection : Bool
  matchesLive : Bool
  heldSigner : Bool
  http : Bool
  deriving Repr

def documentCreateRoute (input : DocumentCreateInput) : Route :=
  if input.source == .authored && input.singleCollection && input.applicationCollection &&
      input.matchesLive && input.heldSigner && input.http then .signed else .refuse

theorem remote_document_schema_refused (input : DocumentCreateInput)
    (remote : input.source = .remote) : documentCreateRoute input = .refuse := by
  cases input with
  | mk source single application live signer http =>
    cases source with
    | authored => cases remote
    | remote => rfl

theorem document_create_has_no_native_fallback (input : DocumentCreateInput) :
    documentCreateRoute input ≠ .native := by
  unfold documentCreateRoute
  split <;> decide

structure DocumentCreateCase where
  name : String
  input : DocumentCreateInput

def validDocumentInput : DocumentCreateInput := ⟨.authored, true, true, true, true, true⟩

def documentCreateCases : List DocumentCreateCase :=
  [ ⟨"authored", validDocumentInput⟩
  , ⟨"remote", { validDocumentInput with source := .remote }⟩
  , ⟨"multiple-collections", { validDocumentInput with singleCollection := false }⟩
  , ⟨"protected", { validDocumentInput with applicationCollection := false }⟩
  , ⟨"schema-mismatch", { validDocumentInput with matchesLive := false }⟩
  , ⟨"no-signer", { validDocumentInput with heldSigner := false }⟩
  , ⟨"non-http", { validDocumentInput with http := false }⟩ ]

/-- Client-signed creation against an evolved live application collection
version (e.g. after an additive schema patch that updates `VersionID` and
`PreviousVersion`). Authority still comes exclusively from the caller's
authored baseline SDL (`authoredBaseline = true`); the store verifies that the
observed active `CollectionVersion` is a non-runtime, non-derived collection
(`liveNotDerived`: no view query, downsample source, generated `@chunk`
collection, embedded-only type, or placeholder) with matching name, policy
(`livePolicyMatches`: matching `policy`, verified `policy_cid` when present,
matching `governance_root`, and unchanged field-level `policy_relation`
bindings with no newly added field-level bindings), and compatible fields (`liveFieldsCompatible`:
matching branchability, vector embeddings, and every non-`_docID` baseline
field's type, CRDT, immutability, relation, primary, and size), and that the
supplied input is compatible with every live defaulted/non-null field
(`liveInputCompatible`) and equals the transaction's `variables["input"]`
(`inputMatchesVariables`) outside a pack interpreter (`notPackInterpreter`)
over HTTP with a held User signer. Without an authored baseline, signing is
always refused (`unauthored_evolution_refused`). -/
structure AuthoredEvolutionInput where
  authoredBaseline : Bool
  singleCollection : Bool
  applicationCollection : Bool
  liveActive : Bool
  liveMatchesName : Bool
  liveNotDerived : Bool
  livePolicyMatches : Bool
  liveFieldsCompatible : Bool
  liveInputCompatible : Bool
  inputMatchesVariables : Bool
  notPackInterpreter : Bool
  heldSigner : Bool
  http : Bool
  deriving DecidableEq, Repr

def authoredEvolutionRoute (input : AuthoredEvolutionInput) : Route :=
  if input.authoredBaseline && input.singleCollection && input.applicationCollection &&
      input.liveActive && input.liveMatchesName && input.liveNotDerived &&
      input.livePolicyMatches && input.liveFieldsCompatible && input.liveInputCompatible &&
      input.inputMatchesVariables && input.notPackInterpreter &&
      input.heldSigner && input.http then .signed else .refuse

theorem unauthored_evolution_refused (input : AuthoredEvolutionInput)
    (unauthored : input.authoredBaseline = false) :
    authoredEvolutionRoute input = .refuse := by
  simp [authoredEvolutionRoute, unauthored]

theorem runtime_evolution_refused (input : AuthoredEvolutionInput)
    (runtime : input.applicationCollection = false) :
    authoredEvolutionRoute input = .refuse := by
  simp [authoredEvolutionRoute, runtime]

theorem derived_collection_evolution_refused (input : AuthoredEvolutionInput)
    (derived : input.liveNotDerived = false) :
    authoredEvolutionRoute input = .refuse := by
  simp [authoredEvolutionRoute, derived]

theorem mismatched_variables_evolution_refused (input : AuthoredEvolutionInput)
    (mismatch : input.inputMatchesVariables = false) :
    authoredEvolutionRoute input = .refuse := by
  simp [authoredEvolutionRoute, mismatch]

theorem authored_evolution_has_no_native_fallback (input : AuthoredEvolutionInput) :
    authoredEvolutionRoute input ≠ .native := by
  unfold authoredEvolutionRoute
  split <;> decide

def validAuthoredEvolutionInput : AuthoredEvolutionInput :=
  ⟨true, true, true, true, true, true, true, true, true, true, true, true, true⟩

def authoredEvolutionCases : List AuthoredEvolutionInput :=
  [ validAuthoredEvolutionInput
  , { validAuthoredEvolutionInput with authoredBaseline := false }
  , { validAuthoredEvolutionInput with singleCollection := false }
  , { validAuthoredEvolutionInput with applicationCollection := false }
  , { validAuthoredEvolutionInput with liveActive := false }
  , { validAuthoredEvolutionInput with liveMatchesName := false }
  , { validAuthoredEvolutionInput with liveNotDerived := false }
  , { validAuthoredEvolutionInput with livePolicyMatches := false }
  , { validAuthoredEvolutionInput with liveFieldsCompatible := false }
  , { validAuthoredEvolutionInput with liveInputCompatible := false }
  , { validAuthoredEvolutionInput with inputMatchesVariables := false }
  , { validAuthoredEvolutionInput with notPackInterpreter := false }
  , { validAuthoredEvolutionInput with heldSigner := false }
  , { validAuthoredEvolutionInput with http := false } ]

/-- An endpoint can select a compiled runtime lineage. Its fields never
supply signing authority. Each pin represents equality with one of the
client's two locally compiled identities for this particular collection. -/
inductive ReleasePin where
  | fresh | migrated | unknown
  deriving DecidableEq, Repr

structure ReleaseObservation where
  singleton : Bool
  active : Bool
  matchesName : Bool
  version : ReleasePin
  root : ReleasePin
  deriving Repr

def selectRelease (i : ReleaseObservation) : ReleasePin :=
  if i.singleton && i.active && i.matchesName && decide (i.version = i.root) then
    i.version
  else .unknown

theorem selected_release_agrees (i : ReleaseObservation)
    (accepted : selectRelease i ≠ .unknown) :
    i.singleton ∧ i.active ∧ i.matchesName ∧ i.version = i.root := by
  unfold selectRelease at accepted
  split at accepted
  · rename_i h
    simpa [Bool.and_eq_true, and_assoc] using h
  · contradiction

end Identity.ClientAgentCreation
