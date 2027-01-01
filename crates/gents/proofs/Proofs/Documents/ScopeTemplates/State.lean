import Proofs.Documents.ConfigDocuments
import Proofs.Shared.Basic
import Mathlib.Data.Finset.Basic
import Mathlib.Data.List.Basic

import Proofs.Store.Identity.State

/-! P2P routes exchange discovery and enrollment protocol, plus application
collections a node explicitly opts into for an enrolled peer. All other runtime
data is read and written through its authenticated database endpoint. Neither a
route name nor transport enrollment grants document access. -/

namespace ScopeTemplates

abbrev TemplateId := String
abbrev Did := String

/-- Every route pushes through a replicator; no surviving template subscribes. -/
inductive Delivery where
  | push
  deriving DecidableEq, Repr

inductive RouteDirection where
  | clientToRuntime
  | runtimeToClient
  deriving DecidableEq, Repr

inductive DidSource where
  | localDid
  | homeDid
  deriving DecidableEq, Repr

structure CollectionRule where
  collection : String
  field : String
  source : DidSource
  deriving DecidableEq, Repr

inductive Scope where
  | perCollection (rules : List CollectionRule)
  | clientRoute
  deriving DecidableEq, Repr

structure CollectionScopeFilter where
  collection : String
  field : String
  operator : String := "_eq"
  value : Did
  deriving DecidableEq, Repr

structure FilterClause where
  field : String
  operator : String := "_eq"
  value : Did
  deriving DecidableEq, Repr

structure CollectionPredicate where
  collection : String
  clauses : List FilterClause
  deriving DecidableEq, Repr

structure Template where
  id : TemplateId
  collections : List String
  scope : Scope
  delivery : Delivery
  deriving DecidableEq

abbrev Catalog := List Template

/-- Runtime file review uses authenticated database reads; no application record
has an explicit document-push exception to the protocol-only transport boundary. -/

def transcriptCollections : List String :=
  ["AgentRequest", "AgentMessage", "AgentToolCall", "AgentOutputSegment",
   "AgentSession", "CompactionEntry"]

def credentialCollections : List String := ["InferenceBackend", "OAuthCredential"]

def clientToRuntimeCollections : List String := ["PeerRegistry"]
def clientCollections : List String := ["PeerRegistry"]
def clientRouteCollections : RouteDirection → List String
  | .clientToRuntime => clientToRuntimeCollections
  | .runtimeToClient => clientCollections

def machineCollections : List String := ["NodeDirectoryEntry"]

def machineRules : List CollectionRule :=
  [{ collection := "NodeDirectoryEntry", field := "source_did", source := .homeDid }]

def machineTemplate : Template :=
  { id := "machine", collections := machineCollections,
    scope := .perCollection machineRules, delivery := .push }

def clientTemplate : Template :=
  { id := "client", collections := clientCollections,
    scope := .clientRoute, delivery := .push }

def builtinCatalog : Catalog := [machineTemplate, clientTemplate]

/-- What admitting one application collection to native replication reads. -/
structure AppCollectionFacts where
  managed : Bool
  isView : Bool := false
  deriving DecidableEq, Repr

inductive AppCollectionRefusal where
  | managed
  | view
  deriving DecidableEq, Repr

/-- Decision: a node replicates application data over P2P only through the
database's own replication verbs, called by an actor that administers the Node
toward a peer holding an active enrollment
(`P2pReplication.decide`). Enrollment never starts it, the reconciler
never installs it, and Gents keeps no desired-state document for it.

Managed collections (protocol, runtime and credential documents) are refused
always, whatever grants or document ACP say; they keep their own exact routes or
stay local.

A view is refused: it is derived from other collections and a materialized view
cannot carry a document policy of its own, so replicating it could carry data
its sources' policies protect.

A collection with a document policy is admitted. External premise (pinned
DefraDB, shared Vera ACP): both peers evaluate one shared policy, so a
relationship granted on a document holds on every node that replicates it; a
`reader` reads the replica and a `writer` may also write it back. Access is
decided by that policy alone, and admission here adds no second rule.

Accepted limits: replicated data cannot be recalled, so removing a replicator
stops new pushes and leaves delivered documents on the peer; a collection
without a document policy is readable by every actor on the receiving node. -/
def decideAppCollection (facts : AppCollectionFacts) : Option AppCollectionRefusal :=
  if facts.managed then some .managed
  else if facts.isView then some .view
  else none

end ScopeTemplates
