import Proofs.Store.DocumentAcpChoice

/-! Writes the runtime makes as its Node to publish peer records, which
grant other runtimes access to documents (gents#3831).

Each device group is owned by the configured account. A live membership
check verifies the group owner and the publishing device at one certified
revision. If the check fails, publication returns before writing. -/

namespace Identity.NodePublication

open DocumentAcpChoice (Provider)

inductive Publication where
  | proceeds
  /-- Refused with a typed error before anything is written. -/
  | awaitsTransportGrants
  deriving DecidableEq, Repr

/-- Before the device's account group is bound, a Vera home serves without peer
publication. Preflight binds it, except on a backup that still owes requests
from before a switch: its membership cannot be read yet, so it starts unbound
and binds once nothing is owed or it is the active device. Once bound, each
publication checks the device's membership.

Decision: a client of the embedded home another node hosts
(`VeraConnection::Client`) is admitted from its first start. It joins no
account's devices, so it has no device group to bind or check: its built-in
collections are defined by its owner (`DocumentAcpChoice.builtInDefiner`)
under the Household policy of the ledger it shares, and that policy parents
the peer records its Node writes to the Node document, as on the node's own
store. `admitted` for such a home is `builtInDefiner client == .owner`. A
Vera home on one device alone and a shared-home backup that is not yet bound
stay unadmitted. -/
def publication (provider : Provider) (admitted : Bool := false) : Publication :=
  match provider with
  | .nodeStore => .proceeds
  | .embeddedVera => if admitted then .proceeds else .awaitsTransportGrants

theorem an_unadmitted_vera_home_publishes_no_peer_records :
    publication .embeddedVera false = .awaitsTransportGrants := rfl

theorem an_admitted_vera_home_can_publish :
    publication .embeddedVera true = .proceeds := rfl

theorem a_home_on_the_node_store_publishes_as_before :
    publication .nodeStore = .proceeds := rfl

theorem a_client_of_a_hosted_vera_home_publishes :
    publication .embeddedVera (DocumentAcpChoice.builtInDefiner true == .owner) = .proceeds := rfl

theorem a_vera_home_that_defines_as_its_node_awaits_its_device_group :
    publication .embeddedVera (DocumentAcpChoice.builtInDefiner false == .owner) =
      .awaitsTransportGrants := rfl

theorem only_a_client_home_is_admitted_by_its_definer (client : Bool) :
    (publication .embeddedVera (DocumentAcpChoice.builtInDefiner client == .owner) = .proceeds) ↔
      client = true := by
  cases client <;> simp [publication, DocumentAcpChoice.builtInDefiner]

/-- The runtime's periodic writes of its own peer records once it serves: the
registry heartbeat upserts the Node's `PeerRegistry` row with its addresses and
status, the endpoint heartbeat upserts its signed endpoint binding there, and
the directory projection upserts and sweeps the `NodeDirectoryEntry` rows that
describe the Node and its Agents. Each is a Node-run peer publication: the
projector grants the runtime, and for the registry every reader, access to
the row it writes. -/
inductive Periodic where
  | registryHeartbeat
  | endpointHeartbeat
  | directory
  deriving DecidableEq, Repr

/-- Whether the store's ACP provider permits a periodic peer-publication loop
to write once the runtime serves. On `nodeStore` the provider permits writes
(`beats`), while `P2pBroadcastGating.activity` in the P2P layer decides whether
each heartbeat tick actually publishes or stays idle while peerless. -/
inductive Loop where
  /-- The provider permits periodic peer publication when an audience exists. -/
  | beats
  /-- The provider refuses peer publication; the loop writes nothing. -/
  | idle
  deriving DecidableEq, Repr

/-- Decision (gents#3831): provider-level eligibility for periodic peer
publication obeys `publication`. On a home whose provider refuses peer
publication its loop stays idle from its start: it writes no record, so nothing
is granted to the Node or to every reader, and no later beat has a record to
update. Audience gating for an eligible provider is composed in
`P2pBroadcastGating.activity`. -/
def periodic (provider : Provider) (_ : Periodic) : Loop :=
  match publication provider with
  | .proceeds => .beats
  | .awaitsTransportGrants => .idle

/-- Whether the store provider permits a periodic loop to write a peer record. -/
def writesPeerRecord (provider : Provider) (loop : Periodic) : Bool :=
  periodic provider loop == .beats

theorem periodic_publication_follows_publication (provider : Provider) (loop : Periodic) :
    (periodic provider loop = .beats) ↔ publication provider = .proceeds := by
  cases provider <;> simp [periodic, publication]

theorem no_heartbeat_writes_a_peer_record_on_a_vera_home (loop : Periodic) :
    writesPeerRecord .embeddedVera loop = false := by
  cases loop <;> rfl

theorem heartbeats_on_the_node_store_beat_as_before (loop : Periodic) :
    periodic .nodeStore loop = .beats ∧ writesPeerRecord .nodeStore loop = true := by
  cases loop <;> exact ⟨rfl, rfl⟩

/-- The enrollment root: the signed `Network` row the runtime creates as its
Node when it starts serving, naming the network an enrollment offer invites a
device into. Creating it is a Node-run peer publication: the projector grants
the runtime `reader` of the row and parents it to the Node, so every identity
that reads the Node reads it. Serving reads nothing else from it; enrollment
offers, operator decisions and the pending list are its only consumers. -/
inductive Root where
  /-- Serving creates or reloads the row and issues offers in its network. -/
  | created
  /-- Serving starts without one and writes no `Network` row. -/
  | absent
  deriving DecidableEq, Repr

/-- Decision (gents#3831): the enrollment root is a peer publication, so it
obeys `publication`. A home that refuses peer publication serves without it:
the home keeps no bookkeeping copy, since nothing it serves reads one. -/
def enrollmentRoot (provider : Provider) : Root :=
  match publication provider with
  | .proceeds => .created
  | .awaitsTransportGrants => .absent

/-- A request that enrolls or pairs a device through the enrollment root. -/
inductive EnrollmentRequest where
  /-- Minting an enrollment offer, for the runtime's status or a tool. -/
  | offer
  /-- A candidate submitting a signed enrollment request for an offer. -/
  | request
  /-- An operator approving, denying or revoking an enrollment request. -/
  | decision
  /-- An operator listing the enrollment requests that wait for a decision. -/
  | pending
  deriving DecidableEq, Repr

inductive Answer where
  | served
  /-- Refused before anything is read or written, saying that peer networking
  is not available on this home yet. -/
  | peerNetworkingUnavailable
  deriving DecidableEq, Repr

/-- Decision (gents#3831): without its root a home answers every enrollment
request with the same refusal, rather than reporting a missing network. -/
def enrollment (provider : Provider) (_ : EnrollmentRequest) : Answer :=
  match enrollmentRoot provider with
  | .created => .served
  | .absent => .peerNetworkingUnavailable

/-- Whether serving on a home publishes a peer-readable `Network` row. -/
def publishesNetworkRow (provider : Provider) : Bool :=
  enrollmentRoot provider == .created

theorem enrollment_root_follows_publication (provider : Provider) :
    (enrollmentRoot provider = .created) ↔ publication provider = .proceeds := by
  cases provider <;> simp [enrollmentRoot, publication]

theorem a_vera_home_publishes_no_network_row :
    publishesNetworkRow .embeddedVera = false := rfl

theorem a_vera_home_refuses_every_enrollment_request (req : EnrollmentRequest) :
    enrollment .embeddedVera req = .peerNetworkingUnavailable := by
  cases req <;> rfl

theorem a_home_on_the_node_store_enrolls_as_before (req : EnrollmentRequest) :
    enrollmentRoot .nodeStore = .created ∧ publishesNetworkRow .nodeStore = true ∧
      enrollment .nodeStore req = .served := by
  cases req <;> exact ⟨rfl, rfl, rfl⟩

end Identity.NodePublication
