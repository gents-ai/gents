import Proofs.Shared.Basic
import Mathlib.Data.Finset.Basic

namespace Enrollment

abbrev Did := String
abbrev PeerId := String
abbrev RequestId := String

abbrev WireBytes := List UInt8
abbrev CanonicalFields := List WireBytes

structure Digest where
  serializedBytes : WireBytes
  renderedHexBytes : WireBytes
  deriving DecidableEq, Repr

def emptyDigest : Digest := { serializedBytes := [], renderedHexBytes := [] }

inductive DecisionKind where | approved | denied deriving DecidableEq, Repr
inductive RevisionKind where | active | revoked deriving DecidableEq, Repr
inductive RouteDirection where | clientToServer | serverToClient deriving DecidableEq, Repr

/-- Enrollment binds its signed offer and decisions to the hosting node DID;
this is peer admission context, not an Agent DID or document access grant. -/
structure Offer where
  offerId : String
  challenge : String
  networkId : String
  adminDid : Did
  serverPeer : PeerId
  serverTicketPeer : PeerId
  resolvedServerDid : Did
  ownerNode : Did
  profile : String
  schemaCompatible : Bool
  adminSigned : Bool
  fresh : Bool
  deriving DecidableEq, Repr

structure NetworkAdminPin where
  networkId : String
  adminDid : Did
  deriving DecidableEq, Repr

structure Request where
  requestId : RequestId
  digest : Digest
  offerId : String
  challenge : String
  networkId : String
  adminDid : Did
  serverPeer : PeerId
  candidateDid : Did
  candidatePeer : PeerId
  candidateName : Option String := none
  candidateSealingKey : Option String := none
  candidateSealingKemKey : Option String := none
  candidateListen : Option String := none
  observedCandidatePeer : PeerId
  resolvedCandidateDid : Did
  candidateTicketPeer : PeerId
  ownerNode : Did
  profile : String
  clientNonce : String
  issuedAt : String
  expiresAt : String
  candidateSigned : Bool
  fresh : Bool
  deriving DecidableEq, Repr

def enrollmentDigestDomain : String := "gents-enrollment-request-v1"

def stringBytes (value : String) : WireBytes := value.toUTF8.data.toList

def candidateNameFields : Option String → List String
  | none => []
  | some name => ["candidate-name-v1", name]

/-- The X25519 half of the one-time key for a sealed answer. -/
def candidateSealingKeyFields : Option String → List String
  | none => []
  | some key => ["candidate-sealing-key-v1", key]

/-- The ML-KEM-768 half of the one-time key for a sealed answer. -/
def candidateSealingKemKeyFields : Option String → List String
  | none => []
  | some key => ["candidate-sealing-kem-key-v1", key]

/-- A regular enrollment can omit both keys. A sealed answer requires both. -/
def sealingKeySetValid (x25519 mlKem sealed : Bool) : Bool :=
  if sealed then x25519 && mlKem else x25519 == mlKem

theorem sealed_answer_requires_both_keys (x25519 mlKem : Bool)
    (h : sealingKeySetValid x25519 mlKem true = true) : x25519 = true ∧ mlKem = true := by
  simpa [sealingKeySetValid] using h

/-- Under the hybrid AEAD premise, opening requires both decapsulation results
for this request and its authenticated approval. -/
def canOpenSealedAnswer (x25519 mlKem requestMatches approvalMatches : Bool) : Bool :=
  x25519 && mlKem && requestMatches && approvalMatches

theorem x25519_alone_cannot_open (requestMatches approvalMatches : Bool) :
    canOpenSealedAnswer true false requestMatches approvalMatches = false := by
  simp [canOpenSealedAnswer]

/-- The successive signed confirmations in a standalone shared-home pairing. -/
inductive PairingStage where
  | enrolled
  | restart
  | reopened
  | complete
  deriving DecidableEq, Repr

inductive PairingSigner where
  | candidate
  | active
  deriving DecidableEq, Repr

/-- Decision: the device that signs each pairing confirmation. The candidate
confirms its verified enrollment and reopened transport; the active device
then confirms restart and completion. -/
def pairingProgressSigner (stage : PairingStage) : PairingSigner :=
  match stage with
  | .enrolled | .reopened => .candidate
  | .restart | .complete => .active

/-- Decision: accept the exact awaited stage, bound to the request, signed by
its designated participant. Only completion names voter activation. The
candidate's activation may still be pending until an ordinary home write
advances the epoch; completion never implies committee membership. -/
def pairingProgressAdmitted (expected received : PairingStage)
    (requestMatches signedByExpected activationPresent : Bool) : Bool :=
  expected == received && requestMatches && signedByExpected &&
    ((expected == .complete) == activationPresent)

theorem pairing_progress_requires_exact_authenticated_request (expected received : PairingStage)
    (requestMatches signedByExpected activationPresent : Bool) :
    pairingProgressAdmitted expected received requestMatches signedByExpected activationPresent = true →
      expected = received ∧ requestMatches = true ∧ signedByExpected = true := by
  cases expected <;> cases received <;> cases requestMatches <;> cases signedByExpected <;>
    cases activationPresent <;> simp [pairingProgressAdmitted]

/-- Whether an enrollment decision's sealed-answer presence agrees with the
request's sealing keys: a denial never carries a sealed answer, an approval of
a keyed request must carry one, and an approval of a keyless request carries
none. -/
def sealedDecisionValid (approved requestHasKeys decisionHasAnswer : Bool) : Bool :=
  if approved then requestHasKeys == decisionHasAnswer else !decisionHasAnswer

theorem denial_never_carries_sealed_answer (requestHasKeys : Bool) :
    sealedDecisionValid false requestHasKeys true = false := rfl

theorem approved_keyed_request_requires_sealed_answer :
    sealedDecisionValid true true false = false := rfl

theorem approved_keyless_request_forbids_sealed_answer :
    sealedDecisionValid true false true = false := rfl

/-- The address a candidate's node listens on; a request without one signs
the fields it signed before the address existed. -/
def candidateListenFields : Option String → List String
  | none => []
  | some listen => ["candidate-listen-v1", listen]

def canonicalRequestTextFields (r : Request) : List String :=
  [r.requestId, r.offerId, r.challenge, r.networkId, r.adminDid,
   r.serverPeer, r.candidateDid, r.candidatePeer, r.ownerNode, r.profile,
   r.clientNonce, r.issuedAt, r.expiresAt] ++ candidateNameFields r.candidateName
    ++ candidateSealingKeyFields r.candidateSealingKey
    ++ candidateSealingKemKeyFields r.candidateSealingKemKey
    ++ candidateListenFields r.candidateListen

def textFieldsToBytes (fields : List String) : CanonicalFields := fields.map stringBytes

def canonicalRequestFields (r : Request) : CanonicalFields :=
  textFieldsToBytes (canonicalRequestTextFields r)

/-- Self-delimiting unary natural: `n` zero bytes followed by `0xff`. -/
def encodeWireLength : Nat → WireBytes
  | 0 => [255]
  | n + 1 => 0 :: encodeWireLength n

def frameWireField (field : WireBytes) : WireBytes :=
  encodeWireLength field.length ++ field

def serializeWireFieldList : CanonicalFields → WireBytes
  | [] => []
  | field :: fields => frameWireField field ++ serializeWireFieldList fields

/-- The list count makes the complete field-list serialization self-delimiting. -/
def serializeWireFields (fields : CanonicalFields) : WireBytes :=
  encodeWireLength fields.length ++ serializeWireFieldList fields

def readWireLength : WireBytes → Option (Nat × WireBytes)
  | [] => none
  | byte :: bytes =>
      if byte = 255 then some (0, bytes)
      else if byte = 0 then
        match readWireLength bytes with
        | some (length, rest) => some (length + 1, rest)
        | none => none
      else none

def decodeWireFields : Nat → WireBytes → Option (CanonicalFields × WireBytes)
  | 0, bytes => some ([], bytes)
  | count + 1, bytes =>
      match readWireLength bytes with
      | none => none
      | some (length, rest) =>
          if length ≤ rest.length then
            match decodeWireFields count (rest.drop length) with
            | some (fields, suffix) => some (rest.take length :: fields, suffix)
            | none => none
          else none

def deserializeWireFields (bytes : WireBytes) : Option CanonicalFields :=
  match readWireLength bytes with
  | none => none
  | some (count, rest) =>
      match decodeWireFields count rest with
      | some (fields, []) => some fields
      | _ => none

def canonicalSerializedFields (fields : CanonicalFields) : WireBytes :=
  serializeWireFields (stringBytes enrollmentDigestDomain :: fields)

def canonicalRequestPayload (r : Request) : WireBytes :=
  canonicalSerializedFields (canonicalRequestFields r)

private def hexDigit : Nat → String
  | 0 => "0" | 1 => "1" | 2 => "2" | 3 => "3"
  | 4 => "4" | 5 => "5" | 6 => "6" | 7 => "7"
  | 8 => "8" | 9 => "9" | 10 => "a" | 11 => "b"
  | 12 => "c" | 13 => "d" | 14 => "e" | _ => "f"

private def hexByteString (byte : UInt8) : String :=
  hexDigit (byte.toNat / 16) ++ hexDigit (byte.toNat % 16)

def hexAsciiNibble (n : Nat) : UInt8 :=
  (if n < 10 then 48 + n else 87 + n).toUInt8

def hexHighByte (byte : UInt8) : UInt8 := hexAsciiNibble (byte.toNat / 16)
def hexLowByte (byte : UInt8) : UInt8 := hexAsciiNibble (byte.toNat % 16)

def utf8HexBytes : WireBytes → WireBytes
  | [] => []
  | byte :: bytes => hexHighByte byte :: hexLowByte byte :: utf8HexBytes bytes

def utf8HexString (bytes : WireBytes) : String :=
  String.join <| bytes.map hexByteString

/-- The proof model uses a reversible byte-exact digest representation rather than
duplicating a cryptographic implementation. Production may hash these exact
payload bytes, while conformance can compare the payload and this collision-free
model digest without relying on a runtime-specific hash primitive. -/
def canonicalDigestFromFields (fields : CanonicalFields) : Digest :=
  let serialized := canonicalSerializedFields fields
  { serializedBytes := serialized, renderedHexBytes := utf8HexBytes serialized }

def digestRenderPrefix : WireBytes := stringBytes "utf8hex-v1:"

def renderDigest (digest : Digest) : WireBytes :=
  digestRenderPrefix ++ digest.renderedHexBytes

def renderDigestString (digest : Digest) : String :=
  "utf8hex-v1:" ++ utf8HexString digest.serializedBytes

/-- External obligation for a production hash over the exact serialized wire bytes. -/
def ProductionHashCollisionResistant (hash : WireBytes → String) : Prop :=
  Function.Injective hash

def canonicalRequestDigest (r : Request) : Digest :=
  canonicalDigestFromFields (canonicalRequestFields r)

structure ChallengeBinding where
  challenge : String
  requestId : RequestId
  digest : Digest
  deriving DecidableEq, Repr

structure RequestBinding where
  requestId : RequestId
  digest : Digest
  deriving DecidableEq, Repr

structure Decision where
  requestId : RequestId
  requestDigest : Digest
  networkId : String
  adminDid : Did
  candidateDid : Did
  candidatePeer : PeerId
  ownerNode : Did
  kind : DecisionKind
  authorizationSequence : Nat
  /-- `fresh` is the verifier's result at observation time. -/
  authorizationExpiresAt : String
  signerDid : Did
  adminSigned : Bool
  fresh : Bool
  deriving DecidableEq, Repr

structure AuthorizationRevision where
  requestId : RequestId
  requestDigest : Digest
  networkId : String
  adminDid : Did
  memberDid : Did
  memberPeer : PeerId
  ownerNode : Did
  sequence : Nat
  authorizationExpiresAt : String
  kind : RevisionKind
  signerDid : Did
  adminSigned : Bool
  deriving DecidableEq, Repr

structure Membership where
  requestId : RequestId
  requestDigest : Digest
  networkId : String
  memberDid : Did
  memberPeer : PeerId
  ownerNode : Did
  authorizationSequence : Nat
  authorizationExpiresAt : String
  active : Bool
  adminSigned : Bool
  fresh : Bool
  deriving DecidableEq, Repr

structure AppliedRoute where
  requestId : RequestId
  networkId : String
  authorizationSequence : Nat
  authorizationExpiresAt : String
  direction : RouteDirection
  peer : PeerId
  requester : Did
  node : Did
  profile : String
  live : Bool
  deriving DecidableEq, Repr

/-- The receipt is evidence, not authority: a later authorization revision makes
it non-current. -/
structure RouteReceipt where
  requestId : RequestId
  requestDigest : Digest
  networkId : String
  adminDid : Did
  memberDid : Did
  memberPeer : PeerId
  serverPeer : PeerId
  ownerNode : Did
  authorizationSequence : Nat
  authorizationExpiresAt : String
  direction : RouteDirection
  signerDid : Did
  adminSigned : Bool
  applied : Bool
  deriving DecidableEq, Repr

/-- A local copy already delivered to a node. Revoking a grant cannot erase
copies held by that node or outside Gents. -/
structure ReplicatedCopy where
  holder : Did
  collection : String
  documentId : String
  deriving DecidableEq, Repr

structure State where
  observedOffers : Finset Offer := ∅
  adminPins : Finset NetworkAdminPin := ∅
  acceptedRequests : Finset Request := ∅
  challengeBindings : Finset ChallengeBinding := ∅
  requestBindings : Finset RequestBinding := ∅
  decisions : Finset Decision := ∅
  authorizations : Finset AuthorizationRevision := ∅
  memberships : Finset Membership := ∅
  routeReceipts : Finset RouteReceipt := ∅
  appliedRoutes : Finset AppliedRoute := ∅
  replicatedCopies : Finset ReplicatedCopy := ∅
  deriving DecidableEq

def challengeBindingFor (r : Request) : ChallengeBinding :=
  { challenge := r.challenge, requestId := r.requestId, digest := r.digest }

def requestBindingFor (r : Request) : RequestBinding :=
  { requestId := r.requestId, digest := r.digest }

def adminPinFor (o : Offer) : NetworkAdminPin :=
  { networkId := o.networkId, adminDid := o.adminDid }

def adminPinConflict (s : State) (o : Offer) : Prop :=
  ∃ pin ∈ s.adminPins, pin.networkId = o.networkId ∧ pin.adminDid ≠ o.adminDid

instance (s : State) (o : Offer) : Decidable (adminPinConflict s o) := by
  unfold adminPinConflict; infer_instance

/-- First use is explicit and may only pin an observed, authenticated status offer. -/
def adminPinAdmissible (s : State) (o : Offer) : Prop :=
  o ∈ s.observedOffers ∧ o.adminSigned = true ∧ o.fresh = true ∧
  o.serverTicketPeer = o.serverPeer ∧ o.resolvedServerDid = o.adminDid ∧
  ¬ adminPinConflict s o

instance (s : State) (o : Offer) : Decidable (adminPinAdmissible s o) := by
  unfold adminPinAdmissible; infer_instance

def networkAdminPinned (s : State) (o : Offer) : Prop :=
  adminPinFor o ∈ s.adminPins ∧ ¬ adminPinConflict s o

instance (s : State) (o : Offer) : Decidable (networkAdminPinned s o) := by
  unfold networkAdminPinned; infer_instance

def networkAdminPairPinned (s : State) (networkId : String) (adminDid : Did) : Prop :=
  { networkId, adminDid } ∈ s.adminPins ∧
  ∀ pin ∈ s.adminPins, pin.networkId = networkId → pin.adminDid = adminDid

instance (s : State) (networkId : String) (adminDid : Did) : Decidable
    (networkAdminPairPinned s networkId adminDid) := by
  unfold networkAdminPairPinned; infer_instance

structure OwnedPin where
  owner : Did
  pin : NetworkAdminPin
  deriving DecidableEq, Repr

/-- The pins a member trusts are the ones its runtime owns, for renewal
(`AutoRenewal.mayRequestOffer`), for confirming a pin, for its authority
projection and for its enrollment listing. Another actor can parent a pin it
owns to the runtime's Node, which makes it readable by the runtime without
making it the runtime's
(`Identity.Operations.foreign_pin_is_runtime_readable_not_owned`). -/
def runtimePins (runtime : Did) (pins : List OwnedPin) : Finset NetworkAdminPin :=
  ((pins.filter (·.owner == runtime)).map (·.pin)).toFinset

theorem foreign_pin_is_not_a_runtime_pin (runtime : Did) (pin : OwnedPin)
    (pins : List OwnedPin) (h : pin.owner ≠ runtime) :
    runtimePins runtime (pin :: pins) = runtimePins runtime pins := by
  simp [runtimePins, List.filter_cons, h]

def requestMatchesOffer (o : Offer) (r : Request) : Prop :=
  r.offerId = o.offerId ∧ r.challenge = o.challenge ∧
  r.networkId = o.networkId ∧ r.adminDid = o.adminDid ∧
  r.serverPeer = o.serverPeer ∧ r.ownerNode = o.ownerNode ∧
  r.profile = o.profile

instance (o : Offer) (r : Request) : Decidable (requestMatchesOffer o r) := by
  unfold requestMatchesOffer; infer_instance

def challengeBoundElsewhere (s : State) (r : Request) : Prop :=
  ∃ binding ∈ s.challengeBindings,
    binding.challenge = r.challenge ∧ binding ≠ challengeBindingFor r

def requestIdBoundElsewhere (s : State) (r : Request) : Prop :=
  ∃ binding ∈ s.requestBindings,
    binding.requestId = r.requestId ∧ binding ≠ requestBindingFor r

instance (s : State) (r : Request) : Decidable (challengeBoundElsewhere s r) := by
  unfold challengeBoundElsewhere; infer_instance
instance (s : State) (r : Request) : Decidable (requestIdBoundElsewhere s r) := by
  unfold requestIdBoundElsewhere; infer_instance

def requestAdmissible (s : State) (o : Offer) (r : Request) : Prop :=
  o ∈ s.observedOffers ∧
  networkAdminPinned s o ∧
  o.adminSigned = true ∧ o.fresh = true ∧
  o.schemaCompatible = true ∧ o.serverTicketPeer = o.serverPeer ∧
  o.resolvedServerDid = o.adminDid ∧
  r.candidateSigned = true ∧ r.fresh = true ∧
  r.digest = canonicalRequestDigest r ∧
  r.observedCandidatePeer = r.candidatePeer ∧
  r.resolvedCandidateDid = r.candidateDid ∧
  r.candidateTicketPeer = r.candidatePeer ∧
  o.profile = "client" ∧ requestMatchesOffer o r ∧
  ¬ challengeBoundElsewhere s r ∧ ¬ requestIdBoundElsewhere s r

instance (s : State) (o : Offer) (r : Request) : Decidable (requestAdmissible s o r) := by
  unfold requestAdmissible; infer_instance

def terminalDecisionFor (s : State) (requestId : RequestId) : Prop :=
  ∃ decision ∈ s.decisions, decision.requestId = requestId

instance (s : State) (requestId : RequestId) : Decidable (terminalDecisionFor s requestId) := by
  unfold terminalDecisionFor; infer_instance

def decisionMatchesRequest (r : Request) (d : Decision) : Prop :=
  d.requestId = r.requestId ∧ d.requestDigest = r.digest ∧
  d.networkId = r.networkId ∧ d.adminDid = r.adminDid ∧
  d.candidateDid = r.candidateDid ∧ d.candidatePeer = r.candidatePeer ∧
  d.ownerNode = r.ownerNode ∧ d.signerDid = r.adminDid ∧
  d.authorizationExpiresAt ≠ ""

instance (r : Request) (d : Decision) : Decidable (decisionMatchesRequest r d) := by
  unfold decisionMatchesRequest; infer_instance

def revisionForApproval (r : Request) (d : Decision) : AuthorizationRevision :=
  { requestId := r.requestId, requestDigest := r.digest
  , networkId := r.networkId, adminDid := r.adminDid
  , memberDid := r.candidateDid, memberPeer := r.candidatePeer
  , ownerNode := r.ownerNode, sequence := d.authorizationSequence
  , authorizationExpiresAt := d.authorizationExpiresAt
  , kind := .active, signerDid := d.signerDid, adminSigned := d.adminSigned }

def revisionMatchesRequest (r : Request) (revision : AuthorizationRevision) : Prop :=
  revision.requestId = r.requestId ∧ revision.requestDigest = r.digest ∧
  revision.networkId = r.networkId ∧ revision.adminDid = r.adminDid ∧
  revision.memberDid = r.candidateDid ∧ revision.memberPeer = r.candidatePeer ∧
  revision.ownerNode = r.ownerNode ∧ revision.signerDid = r.adminDid ∧
  revision.authorizationExpiresAt ≠ ""

instance (r : Request) (revision : AuthorizationRevision) : Decidable
    (revisionMatchesRequest r revision) := by
  unfold revisionMatchesRequest; infer_instance

def sameMember (a b : AuthorizationRevision) : Prop :=
  a.networkId = b.networkId ∧ a.memberDid = b.memberDid

instance (a b : AuthorizationRevision) : Decidable (sameMember a b) := by
  unfold sameMember; infer_instance

def dominatingRevisionExists (s : State) (revision : AuthorizationRevision) : Prop :=
  ∃ current ∈ s.authorizations,
    sameMember current revision ∧ revision.sequence ≤ current.sequence

instance (s : State) (r : AuthorizationRevision) : Decidable (dominatingRevisionExists s r) := by
  unfold dominatingRevisionExists; infer_instance

/-- An authorization is current only when it is the unique maximum for the scoped
member. Equal-sequence conflicting restored or replicated revisions therefore
make every contender non-current, even though serial insertion rejects ties. -/
def uniqueMaximumRevision (s : State) (revision : AuthorizationRevision) : Prop :=
  revision ∈ s.authorizations ∧
  ∀ other ∈ s.authorizations, sameMember other revision →
    other.sequence < revision.sequence ∨ other = revision

instance (s : State) (revision : AuthorizationRevision) : Decidable
    (uniqueMaximumRevision s revision) := by
  unfold uniqueMaximumRevision; infer_instance

/-- An arbitrary restored/replicated authorization merge; projection remains fail closed. -/
def mergeAuthorization (s : State) (revision : AuthorizationRevision) : State :=
  { s with authorizations := insert revision s.authorizations }

def AuthorizationWellFormed (s : State) : Prop :=
  ∀ a ∈ s.authorizations, ∀ b ∈ s.authorizations,
    sameMember a b → a.sequence = b.sequence → a = b

def decisionAdmissible (s : State) (r : Request) (d : Decision) : Prop :=
  r ∈ s.acceptedRequests ∧ decisionMatchesRequest r d ∧
  d.adminSigned = true ∧ d.fresh = true ∧
  networkAdminPairPinned s r.networkId r.adminDid ∧
  ¬ terminalDecisionFor s r.requestId ∧
  (d.kind = .denied ∨
    (d.kind = .approved ∧ ¬ dominatingRevisionExists s (revisionForApproval r d)))

instance (s : State) (r : Request) (d : Decision) : Decidable
    (decisionAdmissible s r d) := by
  unfold decisionAdmissible; infer_instance

def currentApproval (s : State) (r : Request) (d : Decision) : Prop :=
  r ∈ s.acceptedRequests ∧ d ∈ s.decisions ∧ d.kind = .approved ∧ decisionMatchesRequest r d ∧
  d.adminSigned = true ∧ d.fresh = true ∧
  networkAdminPairPinned s r.networkId r.adminDid ∧
  uniqueMaximumRevision s (revisionForApproval r d)

instance (s : State) (r : Request) (d : Decision) : Decidable (currentApproval s r d) := by
  unfold currentApproval; infer_instance

def peerOperationallyAuthorized (s : State) (memberDid : Did) : Prop :=
  ∃ r ∈ s.acceptedRequests, ∃ d ∈ s.decisions,
    currentApproval s r d ∧ r.candidateDid = memberDid

instance (s : State) (memberDid : Did) : Decidable
    (peerOperationallyAuthorized s memberDid) := by
  unfold peerOperationallyAuthorized; infer_instance

def membershipFor (r : Request) (d : Decision) : Membership :=
  { requestId := r.requestId, requestDigest := r.digest
  , networkId := r.networkId, memberDid := r.candidateDid
  , memberPeer := r.candidatePeer, ownerNode := r.ownerNode
  , authorizationSequence := d.authorizationSequence
  , authorizationExpiresAt := d.authorizationExpiresAt
  , active := true, adminSigned := true, fresh := true }

def clientToServerRoute (r : Request) (d : Decision) : AppliedRoute :=
  { requestId := r.requestId, networkId := r.networkId
  , authorizationSequence := d.authorizationSequence
  , authorizationExpiresAt := d.authorizationExpiresAt, direction := .clientToServer
  , peer := r.candidatePeer, requester := r.candidateDid
  , node := r.ownerNode, profile := r.profile, live := true }

def serverToClientRoute (r : Request) (d : Decision) : AppliedRoute :=
  { requestId := r.requestId, networkId := r.networkId
  , authorizationSequence := d.authorizationSequence
  , authorizationExpiresAt := d.authorizationExpiresAt, direction := .serverToClient
  , peer := r.serverPeer, requester := r.candidateDid
  , node := r.ownerNode, profile := r.profile, live := true }

def serverRouteReceiptFor (r : Request) (d : Decision) : RouteReceipt :=
  { requestId := r.requestId, requestDigest := r.digest
  , networkId := r.networkId, adminDid := r.adminDid
  , memberDid := r.candidateDid, memberPeer := r.candidatePeer
  , serverPeer := r.serverPeer, ownerNode := r.ownerNode
  , authorizationSequence := d.authorizationSequence
  , authorizationExpiresAt := d.authorizationExpiresAt
  , direction := .clientToServer, signerDid := r.adminDid
  , adminSigned := true, applied := true }

def routeReceiptMatchesApproval (r : Request) (d : Decision) (receipt : RouteReceipt) : Prop :=
  receipt = serverRouteReceiptFor r d

instance (r : Request) (d : Decision) (receipt : RouteReceipt) : Decidable
    (routeReceiptMatchesApproval r d receipt) := by
  unfold routeReceiptMatchesApproval; infer_instance

def currentServerRouteReceipt (s : State) (r : Request) (d : Decision)
    (receipt : RouteReceipt) : Prop :=
  currentApproval s r d ∧ receipt ∈ s.routeReceipts ∧
  routeReceiptMatchesApproval r d receipt ∧
  receipt.adminSigned = true ∧ receipt.applied = true

instance (s : State) (r : Request) (d : Decision) (receipt : RouteReceipt) : Decidable
    (currentServerRouteReceipt s r d receipt) := by
  unfold currentServerRouteReceipt; infer_instance

def membershipOwnedBy (r : Request) (membership : Membership) : Prop :=
  membership.networkId = r.networkId ∧ membership.memberDid = r.candidateDid

def routeOwnedBy (r : Request) (route : AppliedRoute) : Prop :=
  route.networkId = r.networkId ∧ route.requester = r.candidateDid

instance (r : Request) (m : Membership) : Decidable (membershipOwnedBy r m) := by
  unfold membershipOwnedBy; infer_instance
instance (r : Request) (route : AppliedRoute) : Decidable (routeOwnedBy r route) := by
  unfold routeOwnedBy; infer_instance

def enrollmentReady (s : State) (r : Request) : Prop :=
  ∃ d ∈ s.decisions, currentApproval s r d ∧
    membershipFor r d ∈ s.memberships ∧
    serverRouteReceiptFor r d ∈ s.routeReceipts ∧
    clientToServerRoute r d ∈ s.appliedRoutes ∧
    serverToClientRoute r d ∈ s.appliedRoutes

instance (s : State) (r : Request) : Decidable (enrollmentReady s r) := by
  unfold enrollmentReady; infer_instance

end Enrollment
