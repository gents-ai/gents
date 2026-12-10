import Proofs.Store.Identity.State

/-! # Pack identity derivation and installation binding lifecycle

Each installed pack receives its own `did:key` identity derived deterministically
from the runtime node's secret root key via HKDF-SHA256 with versioned salt
`gents/pack-identity/v1` and length-framed inputs `(node_did, pack_coordinate,
install_nonce)`.

- Domain separation from agent identities (`gents/agent-identity/v2`) and the
  runtime node key ensures a pack DID never collides with an agent or node DID.
- Derived pack private keys stay encapsulated inside the validated host signer
  and are never registered in the process-global signing registry, so a public
  pack DID string alone cannot mint bearer tokens or bypass DAC denial.
- Upgrades preserve the persisted `(install_nonce, pack_did)` binding so the
  host deterministically re-derives the same signing identity and DefraDB
  collection ownership remains intact across versions.
- Uninstalling forgets the recorded nonce; a subsequent reinstall must allocate
  a fresh random 32-byte `install_nonce`, deriving a new pack DID that inherits
  none of the uninstalled pack's collection grants or ownership. -/

namespace Identity.PackIdentity

abbrev PackCoordinate := String
abbrev InstallNonce := String

/-- External premise: HKDF-SHA256 with versioned salt `gents/pack-identity/v1`
and length-framed `(node_did, pack_coordinate, install_nonce)` is modeled as an
injective derivation from `(NodeKey, PackCoordinate, InstallNonce)` to `DID`.
Native conformance verifies derivation stability, input validation, and domain
separation against the production HKDF implementation, and a fixed known-answer
vector pins the exact salt and length-prefix wire framing. -/
structure PackKeyDerivation where
  derive : NodeKey → PackCoordinate → InstallNonce → DID
  injective : Function.Injective
    (fun input : NodeKey × PackCoordinate × InstallNonce =>
      derive input.1 input.2.1 input.2.2)

/-- Inputs compared for pack DID equality. Pack `version` is explicitly excluded
from the derivation key so upgrading an installed pack retains its DID. -/
structure DerivationInput where
  nodeKey : NodeKey
  packCoordinate : PackCoordinate
  installNonce : InstallNonce
  version : String
  deriving DecidableEq, Repr

def DerivationInput.key (input : DerivationInput) :
    NodeKey × PackCoordinate × InstallNonce :=
  (input.nodeKey, input.packCoordinate, input.installNonce)

/-- Two derivation inputs yield the same pack DID iff their `(nodeKey,
packCoordinate, installNonce)` tuple agrees. -/
def sameDerivedDid (left right : DerivationInput) : Bool :=
  left.key == right.key

def isLowerHex (c : Char) : Bool :=
  ('0' ≤ c && c ≤ '9') || ('a' ≤ c && c ≤ 'f')

/-- Canonical 32-byte install nonce encoded as 64 lowercase hexadecimal ASCII
characters, matching the agent creation nonce encoding. -/
def validInstallNonce (nonce : String) : Bool :=
  nonce.length == 64 && nonce.toList.all isLowerHex

def isLowerAscii (c : Char) : Bool :=
  'a' ≤ c && c ≤ 'z'

def isSnakeCaseCont (c : Char) : Bool :=
  isLowerAscii c || ('0' ≤ c && c ≤ '9') || c == '_'

def validPackSegment (segment : String) : Bool :=
  match segment.toList with
  | [] => false
  | first :: rest => isLowerAscii first && rest.all isSnakeCaseCont

/-- Canonical pack coordinate `<namespace>/<name>` where both segments are
`snake_case` and no extra `/` separator appears. -/
def validPackCoordinate (coordinate : String) : Bool :=
  match coordinate.splitOn "/" with
  | [ns, name] => validPackSegment ns && validPackSegment name
  | _ => false

def validDerivationInputs (coordinate nonce : String) : Bool :=
  validPackCoordinate coordinate && validInstallNonce nonce

/-- Structural `did:key` check for a persisted pack DID; cryptographic match
against the derived key is checked at verification and resolution time. -/
def validPackDid (did : String) : Bool :=
  "did:key:z".isPrefixOf did && did.length > 9

/-- Public installation binding persisted alongside a pack installation record.
The host re-derives the pack's signing key from `(node_root, coordinate,
installNonce)` and verifies the result matches `packDid`. -/
structure PackBinding where
  coordinate : PackCoordinate
  installNonce : InstallNonce
  packDid : DID
  deriving DecidableEq, Repr

def validBinding (expectedCoordinate : PackCoordinate) (binding : PackBinding) : Bool :=
  validPackCoordinate expectedCoordinate &&
    binding.coordinate == expectedCoordinate &&
    validInstallNonce binding.installNonce &&
    validPackDid binding.packDid

/-- Decides the pack identity binding to record during an install or upgrade:
- When a prior installation binding exists (`recorded = some prior`), the
  upgrade retains `prior` even if replacement material is supplied.
- When no prior binding exists (`recorded = none` — fresh install or reinstall
  after uninstall forgot the nonce), valid freshly provisioned material is
  required.
- Any invalid coordinate, malformed nonce, non-`did:key` DID, or coordinate
  mismatch is refused (`none`). -/
def planBinding (coordinate : PackCoordinate)
    (recorded provisioned : Option PackBinding) : Option PackBinding :=
  if !validPackCoordinate coordinate then none
  else
    match recorded with
    | some prior => if validBinding coordinate prior then some prior else none
    | none =>
      match provisioned with
      | some fresh => if validBinding coordinate fresh then some fresh else none
      | none => none

theorem sameDerivedDid_matches_derivation (derivation : PackKeyDerivation)
    (left right : DerivationInput) :
    sameDerivedDid left right = true ↔
      derivation.derive left.nodeKey left.packCoordinate left.installNonce =
        derivation.derive right.nodeKey right.packCoordinate right.installNonce := by
  simp only [sameDerivedDid, beq_iff_eq, DerivationInput.key]
  exact ⟨fun h => congrArg
      (fun input : NodeKey × PackCoordinate × InstallNonce =>
        derivation.derive input.1 input.2.1 input.2.2) h,
    fun h => @derivation.injective
      (left.nodeKey, left.packCoordinate, left.installNonce)
      (right.nodeKey, right.packCoordinate, right.installNonce) h⟩

theorem different_nonce_different_did (derivation : PackKeyDerivation)
    (key : NodeKey) (coordinate : PackCoordinate)
    (left right : InstallNonce) (different : left ≠ right) :
    derivation.derive key coordinate left ≠ derivation.derive key coordinate right := by
  intro same
  have inputs : (key, coordinate, left) = (key, coordinate, right) := derivation.injective same
  exact different (congrArg (fun t => t.2.2) inputs)

theorem different_coordinate_different_did (derivation : PackKeyDerivation)
    (key : NodeKey) (left right : PackCoordinate)
    (nonce : InstallNonce) (different : left ≠ right) :
    derivation.derive key left nonce ≠ derivation.derive key right nonce := by
  intro same
  have inputs : (key, left, nonce) = (key, right, nonce) := derivation.injective same
  exact different (congrArg (fun t => t.2.1) inputs)

theorem different_node_key_different_did (derivation : PackKeyDerivation)
    (left right : NodeKey) (coordinate : PackCoordinate)
    (nonce : InstallNonce) (different : left ≠ right) :
    derivation.derive left coordinate nonce ≠ derivation.derive right coordinate nonce := by
  intro same
  have inputs : (left, coordinate, nonce) = (right, coordinate, nonce) := derivation.injective same
  exact different (congrArg Prod.fst inputs)

theorem upgrade_preserves_did (key : NodeKey) (coordinate : PackCoordinate)
    (nonce : InstallNonce) (beforeVersion afterVersion : String) :
    sameDerivedDid ⟨key, coordinate, nonce, beforeVersion⟩
      ⟨key, coordinate, nonce, afterVersion⟩ = true := by
  simp [sameDerivedDid, DerivationInput.key]

theorem upgrade_keeps_recorded_binding (coordinate : PackCoordinate)
    (prior replacement : PackBinding)
    (coordValid : validPackCoordinate coordinate = true)
    (priorValid : validBinding coordinate prior = true) :
    planBinding coordinate (some prior) (some replacement) = some prior := by
  simp [planBinding, coordValid, priorValid]

theorem uninstall_forgets_binding_reinstall_takes_provisioned (coordinate : PackCoordinate)
    (fresh : PackBinding)
    (coordValid : validPackCoordinate coordinate = true)
    (freshValid : validBinding coordinate fresh = true) :
    planBinding coordinate none (some fresh) = some fresh := by
  simp [planBinding, coordValid, freshValid]

theorem fresh_install_requires_provisioned_binding (coordinate : PackCoordinate) :
    planBinding coordinate none none = none := by
  unfold planBinding
  split <;> rfl

theorem validInstallNonce_implies_length_64 (nonce : String)
    (h : validInstallNonce nonce = true) : nonce.length = 64 := by
  simp only [validInstallNonce, Bool.and_eq_true, beq_iff_eq] at h
  exact h.1

theorem validPackCoordinate_rejects_empty : validPackCoordinate "" = false := by
  native_decide

theorem validPackDid_rejects_non_did_key : validPackDid "not-a-did" = false := by
  native_decide

end Identity.PackIdentity
