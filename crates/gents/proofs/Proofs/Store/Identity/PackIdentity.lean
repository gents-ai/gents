import Proofs.Store.Identity.State

/-! # Pack identity derivation and installation binding lifecycle

Each installed pack receives its own `did:key` identity derived deterministically
from the runtime node's secret root key via HKDF-SHA256 with versioned salt
`gents/pack-identity/v1` and length-framed inputs `(node_did, pack_coordinate,
install_nonce)`.

- External premise: cryptographic HKDF-SHA256 collision resistance and Ed25519
  public-key derivation across distinct domain tags (`nodeRoot`,
  `gents/agent-identity/v2`, and `gents/pack-identity/v1`) are modeled as
  injectivity of `DomainSeparatedDerivation.derive` over
  `NodeKey × DerivationDomain`, connecting `PackKeyDerivation` to
  `Identity.KeyDerivation`. Native conformance (`pack_identity_domain_separation`)
  and the fixed HKDF known-answer vector pin the production implementation to
  this domain boundary; Lean itself does not prove SHA-256 collision resistance.
- Derived pack private keys stay encapsulated inside the validated host signer
  and are never registered in the process-global signing registry, so a public
  pack DID string alone cannot mint bearer tokens or bypass DAC denial.
- Upgrades verify and preserve the persisted `(install_nonce, pack_did)` binding
  via `planVerifiedBinding` / `planVerifiedWithDerivation` so the host
  deterministically re-derives the same signing identity and refuses any
  recorded binding whose `pack_did` disagrees with the re-derived DID.
- Uninstalling forgets the recorded nonce; a subsequent reinstall must allocate
  a fresh random 32-byte `install_nonce`, deriving a new pack DID that inherits
  none of the uninstalled pack's collection grants or ownership.
- An install decides the binding it records with `planInstallationIdentity`
  before it publishes any collection or commits any document, so a home that
  cannot derive the pack's identity is refused with nothing written. The
  resources that make a binding necessary are the ones the manifest declares
  (config documents and graph schemas), not the collections an install happened
  to create: a reinstall after a removal that kept its collections still binds.
  A runtime that holds no exportable root and a home that holds no node are both
  `refusedDerivationUnavailable`; production names which of the two it met. -/

namespace Identity.PackIdentity

abbrev PackCoordinate := String
abbrev InstallNonce := String

/-- Explicit domain tag separating every identity family derived from a runtime
root key: the root node identity itself, runtime-managed agents
(`gents/agent-identity/v2`), and installed packs (`gents/pack-identity/v1`). -/
inductive DerivationDomain where
  | nodeRoot
  | agentV2 (creationNonce : CreationId)
  | packV1 (coordinate : PackCoordinate) (installNonce : InstallNonce)
  deriving DecidableEq, Repr

/-- Versioned HKDF salt tag for each derived family (`none` for the raw node
root key). -/
def DerivationDomain.saltTag : DerivationDomain → Option String
  | .nodeRoot => none
  | .agentV2 _ => some "gents/agent-identity/v2"
  | .packV1 _ _ => some "gents/pack-identity/v1"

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

/-- External premise: under HKDF-SHA256 collision resistance across distinct
versioned salts and length-framed inputs, deriving from a runtime root key over
`NodeKey × DerivationDomain` is injective. Both `Identity.KeyDerivation` and
`PackKeyDerivation` are projections of this single domain-separated model. -/
structure DomainSeparatedDerivation where
  derive : NodeKey → DerivationDomain → DID
  injective : Function.Injective
    (fun input : NodeKey × DerivationDomain => derive input.1 input.2)

def DomainSeparatedDerivation.toAgentDerivation
    (d : DomainSeparatedDerivation) : Identity.KeyDerivation where
  derive key creation := d.derive key (.agentV2 creation)
  injective := by
    intro left right h
    have heq := @d.injective (left.1, .agentV2 left.2) (right.1, .agentV2 right.2) h
    have h1 : left.1 = right.1 := congrArg (fun p : NodeKey × DerivationDomain => p.1) heq
    have h2 : left.2 = right.2 := by
      have hd := congrArg (fun p : NodeKey × DerivationDomain => p.2) heq
      injection hd
    exact Prod.ext h1 h2

def DomainSeparatedDerivation.toPackDerivation
    (d : DomainSeparatedDerivation) : PackKeyDerivation where
  derive key coordinate nonce := d.derive key (.packV1 coordinate nonce)
  injective := by
    intro left right h
    have heq := @d.injective (left.1, .packV1 left.2.1 left.2.2)
      (right.1, .packV1 right.2.1 right.2.2) h
    have h1 : left.1 = right.1 := congrArg (fun p : NodeKey × DerivationDomain => p.1) heq
    have hd := congrArg (fun p : NodeKey × DerivationDomain => p.2) heq
    injection hd with h2 h3
    exact Prod.ext h1 (Prod.ext h2 h3)

/-- Inputs compared for cross-family domain separation. -/
structure DomainInput where
  nodeKey : NodeKey
  domain : DerivationDomain
  deriving DecidableEq, Repr

def sameDomainDid (left right : DomainInput) : Bool :=
  (left.nodeKey, left.domain) == (right.nodeKey, right.domain)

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
against the derived key is checked by `planVerifiedBinding` / resolution. -/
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

/-- Decides the structural pack identity binding to record during an install or
upgrade:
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

/-- Outcome of verified pack identity binding planning
(`plan_verified_pack_identity_binding`). -/
inductive VerifiedBindingOutcome where
  | keptRecorded
  | provisionedFresh
  | refusedInvalidCoordinate
  | refusedInvalidBinding
  | refusedDerivationUnavailable
  | refusedIdentityMismatch
  deriving DecidableEq, Repr

/-- Pure verified-binding decision for an install or upgrade:
1. Refuse invalid coordinates first.
2. When `recorded = some prior`, require structural validity (`validBinding`),
   then an exportable runtime derivation root, then equality between
   `prior.packDid` and the DID re-derived from `(node, coordinate, prior.installNonce)`.
   A mismatch is refused (`refusedIdentityMismatch`) rather than rotated.
3. When `recorded = none`, require an exportable root to allocate a fresh
   binding (`provisionedFresh`). -/
def planVerifiedBinding
    (coordinate : PackCoordinate)
    (recorded : Option PackBinding)
    (hasExportableRoot : Bool)
    (derivedMatchesRecorded : Bool) : VerifiedBindingOutcome :=
  if !validPackCoordinate coordinate then .refusedInvalidCoordinate
  else
    match recorded with
    | some prior =>
      if !validBinding coordinate prior then .refusedInvalidBinding
      else if !hasExportableRoot then .refusedDerivationUnavailable
      else if derivedMatchesRecorded then .keptRecorded
      else .refusedIdentityMismatch
    | none =>
      if hasExportableRoot then .provisionedFresh
      else .refusedDerivationUnavailable

/-- What a pack manifest declares that only DefraDB can hold: config documents
and the graph schemas whose collections an install publishes. A collection the
pack shares with a node that already had it is still declared here, so a
schema-only pack binds whether or not its install created the collections. -/
structure PackResources where
  hasDocuments : Bool
  hasCollections : Bool
  deriving DecidableEq, Repr

/-- Whether an install of this pack acts on DefraDB at all. -/
def PackResources.actsOnDefraDB (resources : PackResources) : Bool :=
  resources.hasDocuments || resources.hasCollections

/-- Outcome of the installation identity decision
(`plan_installation_identity`). -/
inductive InstallationIdentityOutcome where
  | keptRecorded
  | boundFresh
  | notApplicable
  | refusedInvalidCoordinate
  | refusedInvalidBinding
  | refusedDerivationUnavailable
  | refusedIdentityMismatch
  deriving DecidableEq, Repr

def VerifiedBindingOutcome.toInstallation : VerifiedBindingOutcome →
    InstallationIdentityOutcome
  | .keptRecorded => .keptRecorded
  | .provisionedFresh => .boundFresh
  | .refusedInvalidCoordinate => .refusedInvalidCoordinate
  | .refusedInvalidBinding => .refusedInvalidBinding
  | .refusedDerivationUnavailable => .refusedDerivationUnavailable
  | .refusedIdentityMismatch => .refusedIdentityMismatch

/-- What an install or upgrade records as the pack's own identity, decided
before it publishes any collection or commits any document:
1. An invalid coordinate is refused first, as everywhere else.
2. A recorded binding is kept when `planVerifiedBinding` keeps it, which is
   also what an upgrade whose new version drops every DefraDB resource does:
   an identity is never rotated by an upgrade.
3. With no recorded binding, a pack that declares no DefraDB resource records
   no binding (`notApplicable`) in any home, including one with no node: there
   is nothing for an identity to own.
4. Otherwise a binding is allocated, or the install is refused because the
   runtime holds no exportable root (a home with no node is that same refusal
   in production, which names which of the two it met). -/
def planInstallationIdentity
    (coordinate : PackCoordinate)
    (resources : PackResources)
    (recorded : Option PackBinding)
    (hasExportableRoot : Bool)
    (derivedMatchesRecorded : Bool) : InstallationIdentityOutcome :=
  if !validPackCoordinate coordinate then .refusedInvalidCoordinate
  else
    match recorded with
    | some _ =>
      (planVerifiedBinding coordinate recorded hasExportableRoot
        derivedMatchesRecorded).toInstallation
    | none =>
      if !resources.actsOnDefraDB then .notApplicable
      else (planVerifiedBinding coordinate none hasExportableRoot false).toInstallation

theorem pack_without_defradb_resources_never_binds (coordinate : PackCoordinate)
    (coordValid : validPackCoordinate coordinate = true) :
    planInstallationIdentity coordinate ⟨false, false⟩ none false false =
      .notApplicable := by
  simp [planInstallationIdentity, coordValid, PackResources.actsOnDefraDB]

theorem recorded_binding_survives_a_pack_that_drops_its_resources
    (coordinate : PackCoordinate) (prior : PackBinding)
    (coordValid : validPackCoordinate coordinate = true)
    (priorValid : validBinding coordinate prior = true) :
    planInstallationIdentity coordinate ⟨false, false⟩ (some prior) true true =
      .keptRecorded := by
  simp [planInstallationIdentity, coordValid, priorValid, planVerifiedBinding,
    VerifiedBindingOutcome.toInstallation]

theorem nonexportable_root_never_binds (coordinate : PackCoordinate)
    (resources : PackResources) :
    planInstallationIdentity coordinate resources none false false ≠ .boundFresh := by
  by_cases hCoord : validPackCoordinate coordinate = true
  · by_cases hActs : resources.actsOnDefraDB = true
    · simp [planInstallationIdentity, hCoord, hActs, planVerifiedBinding,
        VerifiedBindingOutcome.toInstallation]
    · simp [planInstallationIdentity, hCoord, hActs]
  · simp [planInstallationIdentity, hCoord]

theorem nonexportable_root_refuses_a_recorded_binding (coordinate : PackCoordinate)
    (prior : PackBinding) (resources : PackResources)
    (coordValid : validPackCoordinate coordinate = true)
    (priorValid : validBinding coordinate prior = true) :
    planInstallationIdentity coordinate resources (some prior) false false =
      .refusedDerivationUnavailable := by
  simp [planInstallationIdentity, coordValid, priorValid, planVerifiedBinding,
    VerifiedBindingOutcome.toInstallation]

/-- Verified-binding decision parameterized directly by a `PackKeyDerivation`
and an optional exportable runtime key (`none` models a non-exportable root). -/
def planVerifiedWithDerivation
    (derivation : PackKeyDerivation)
    (nodeKey : Option NodeKey)
    (coordinate : PackCoordinate)
    (recorded : Option PackBinding) : VerifiedBindingOutcome :=
  let derivedMatches :=
    match nodeKey, recorded with
    | some key, some prior =>
      derivation.derive key prior.coordinate prior.installNonce == prior.packDid
    | _, _ => false
  planVerifiedBinding coordinate recorded nodeKey.isSome derivedMatches

theorem pack_and_agent_salt_tags_distinct
    (coord : PackCoordinate) (packNonce : InstallNonce) (agentNonce : CreationId) :
    (DerivationDomain.packV1 coord packNonce).saltTag ≠
      (DerivationDomain.agentV2 agentNonce).saltTag := by
  simp [DerivationDomain.saltTag]

theorem pack_did_never_equals_agent_did (d : DomainSeparatedDerivation)
    (key : NodeKey) (coord : PackCoordinate)
    (packNonce : InstallNonce) (agentNonce : CreationId) :
    d.toPackDerivation.derive key coord packNonce ≠
      d.toAgentDerivation.derive key agentNonce := by
  intro same
  have inputs := @d.injective (key, .packV1 coord packNonce) (key, .agentV2 agentNonce) same
  have hd := congrArg Prod.snd inputs
  cases hd

theorem pack_did_never_equals_node_did (d : DomainSeparatedDerivation)
    (key : NodeKey) (coord : PackCoordinate) (nonce : InstallNonce) :
    d.toPackDerivation.derive key coord nonce ≠ d.derive key .nodeRoot := by
  intro same
  have inputs := @d.injective (key, .packV1 coord nonce) (key, .nodeRoot) same
  have hd := congrArg Prod.snd inputs
  cases hd

theorem sameDomainDid_matches_derivation (d : DomainSeparatedDerivation)
    (left right : DomainInput) :
    sameDomainDid left right = true ↔
      d.derive left.nodeKey left.domain = d.derive right.nodeKey right.domain := by
  simp only [sameDomainDid, beq_iff_eq]
  exact ⟨fun h => congrArg (fun input : NodeKey × DerivationDomain =>
      d.derive input.1 input.2) h,
    fun h => @d.injective (left.nodeKey, left.domain) (right.nodeKey, right.domain) h⟩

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

theorem verified_upgrade_keeps_matching_binding
    (derivation : PackKeyDerivation) (key : NodeKey)
    (coordinate : PackCoordinate) (prior : PackBinding)
    (coordValid : validPackCoordinate coordinate = true)
    (priorValid : validBinding coordinate prior = true)
    (matchesDerived : derivation.derive key prior.coordinate prior.installNonce = prior.packDid) :
    planVerifiedWithDerivation derivation (some key) coordinate (some prior) = .keptRecorded := by
  simp [planVerifiedWithDerivation, planVerifiedBinding, coordValid, priorValid, matchesDerived]

theorem mismatched_recorded_did_always_refused
    (derivation : PackKeyDerivation) (key : NodeKey)
    (coordinate : PackCoordinate) (prior : PackBinding)
    (coordValid : validPackCoordinate coordinate = true)
    (priorValid : validBinding coordinate prior = true)
    (mismatched : derivation.derive key prior.coordinate prior.installNonce ≠ prior.packDid) :
    planVerifiedWithDerivation derivation (some key) coordinate (some prior) =
      .refusedIdentityMismatch := by
  have hBeq : (derivation.derive key prior.coordinate prior.installNonce == prior.packDid) = false :=
    beq_false_of_ne mismatched
  simp [planVerifiedWithDerivation, planVerifiedBinding, coordValid, priorValid, hBeq]

theorem foreign_node_key_refuses_recorded_binding
    (derivation : PackKeyDerivation) (localKey foreignKey : NodeKey)
    (coordinate : PackCoordinate) (prior : PackBinding)
    (coordValid : validPackCoordinate coordinate = true)
    (priorValid : validBinding coordinate prior = true)
    (distinctKeys : localKey ≠ foreignKey)
    (fromForeign : derivation.derive foreignKey prior.coordinate prior.installNonce = prior.packDid) :
    planVerifiedWithDerivation derivation (some localKey) coordinate (some prior) =
      .refusedIdentityMismatch := by
  apply mismatched_recorded_did_always_refused derivation localKey coordinate prior coordValid priorValid
  rw [← fromForeign]
  exact different_node_key_different_did derivation localKey foreignKey prior.coordinate
    prior.installNonce distinctKeys

theorem missing_root_never_provisions_or_keeps
    (derivation : PackKeyDerivation) (coordinate : PackCoordinate)
    (recorded : Option PackBinding) :
    planVerifiedWithDerivation derivation none coordinate recorded ≠ .keptRecorded ∧
      planVerifiedWithDerivation derivation none coordinate recorded ≠ .provisionedFresh := by
  unfold planVerifiedWithDerivation planVerifiedBinding
  cases hCoord : validPackCoordinate coordinate
  · simp
  · cases recorded with
    | none => simp
    | some prior =>
      cases hValid : validBinding coordinate prior <;> simp [hValid]

theorem validInstallNonce_implies_length_64 (nonce : String)
    (h : validInstallNonce nonce = true) : nonce.length = 64 := by
  simp only [validInstallNonce, Bool.and_eq_true, beq_iff_eq] at h
  exact h.1

theorem validPackCoordinate_rejects_empty : validPackCoordinate "" = false := by
  native_decide

theorem validPackDid_rejects_non_did_key : validPackDid "not-a-did" = false := by
  native_decide

end Identity.PackIdentity
