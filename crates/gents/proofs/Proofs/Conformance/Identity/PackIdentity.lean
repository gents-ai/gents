import Proofs.Store.Identity.PackIdentity
import Proofs.Conformance.Family

namespace Conformance.PackIdentity

open Lean Identity.PackIdentity

deriving instance ToJson for Identity.PackIdentity.DerivationInput
deriving instance ToJson for Identity.PackIdentity.PackBinding
deriving instance ToJson for Identity.PackIdentity.VerifiedBindingOutcome

def nonceA : String := String.mk (List.replicate 64 'a')
def nonceB : String := String.mk (List.replicate 64 'b')
def packDidA : String := "did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76"
def packDidB : String := "did:key:z6Mkeb6dsrBTX95vPgLiZAcgRr6XJthFm1czoqFEx34DQtRo"

structure DerivationCase where
  name : String
  left : DerivationInput
  right : DerivationInput
  deriving ToJson

structure DerivationOutput where
  sameDid : Bool
  deriving ToJson

def derivationCases : List DerivationCase :=
  [ { name := "upgrade-preserves-did"
      left := ⟨"runtime-a", "gents/notes", nonceA, "1.0.0"⟩
      right := ⟨"runtime-a", "gents/notes", nonceA, "2.0.0"⟩ }
  , { name := "reinstall-after-uninstall-has-new-did"
      left := ⟨"runtime-a", "gents/notes", nonceA, "1.0.0"⟩
      right := ⟨"runtime-a", "gents/notes", nonceB, "1.0.0"⟩ }
  , { name := "different-coordinate-has-new-did"
      left := ⟨"runtime-a", "gents/notes", nonceA, "1.0.0"⟩
      right := ⟨"runtime-a", "gents/calendar", nonceA, "1.0.0"⟩ }
  , { name := "different-namespace-has-new-did"
      left := ⟨"runtime-a", "gents/notes", nonceA, "1.0.0"⟩
      right := ⟨"runtime-a", "acme/notes", nonceA, "1.0.0"⟩ }
  , { name := "different-root-has-new-did"
      left := ⟨"runtime-a", "gents/notes", nonceA, "1.0.0"⟩
      right := ⟨"runtime-b", "gents/notes", nonceA, "1.0.0"⟩ }
  , { name := "rederive-for-signing-preserves-did"
      left := ⟨"runtime-a", "gents/notes", nonceA, "1.0.0"⟩
      right := ⟨"runtime-a", "gents/notes", nonceA, "1.0.0"⟩ } ]

@[conformance_family]
def derivation : Family DerivationCase DerivationOutput where
  inputs := derivationCases
  model := fun i => { sameDid := sameDerivedDid i.left i.right }

inductive PrincipalKind where
  | nodeRoot
  | agent
  | pack
  deriving ToJson

structure DomainPrincipal where
  nodeKey : String
  kind : PrincipalKind
  packCoordinate : Option String
  nonce : Option String
  deriving ToJson

def DomainPrincipal.toDomainInput (p : DomainPrincipal) : DomainInput :=
  let domain :=
    match p.kind with
    | .nodeRoot => .nodeRoot
    | .agent => .agentV2 (p.nonce.getD "")
    | .pack => .packV1 (p.packCoordinate.getD "") (p.nonce.getD "")
  { nodeKey := p.nodeKey, domain }

structure DomainSeparationCase where
  name : String
  left : DomainPrincipal
  right : DomainPrincipal
  deriving ToJson

def domainSeparationCases : List DomainSeparationCase :=
  [ { name := "pack-differs-from-agent-with-same-root-and-nonce"
      left := ⟨"runtime-a", .pack, some "gents/notes", some nonceA⟩
      right := ⟨"runtime-a", .agent, none, some nonceA⟩ }
  , { name := "pack-differs-from-node-root"
      left := ⟨"runtime-a", .pack, some "gents/notes", some nonceA⟩
      right := ⟨"runtime-a", .nodeRoot, none, none⟩ }
  , { name := "agent-differs-from-node-root"
      left := ⟨"runtime-a", .agent, none, some nonceA⟩
      right := ⟨"runtime-a", .nodeRoot, none, none⟩ }
  , { name := "same-pack-inputs-match"
      left := ⟨"runtime-a", .pack, some "gents/notes", some nonceA⟩
      right := ⟨"runtime-a", .pack, some "gents/notes", some nonceA⟩ }
  , { name := "same-agent-inputs-match"
      left := ⟨"runtime-a", .agent, none, some nonceA⟩
      right := ⟨"runtime-a", .agent, none, some nonceA⟩ }
  , { name := "pack-different-coordinate-differs"
      left := ⟨"runtime-a", .pack, some "gents/notes", some nonceA⟩
      right := ⟨"runtime-a", .pack, some "gents/calendar", some nonceA⟩ } ]

@[conformance_family]
def domainSeparation : Family DomainSeparationCase DerivationOutput where
  inputs := domainSeparationCases
  model := fun i =>
    { sameDid := sameDomainDid i.left.toDomainInput i.right.toDomainInput }

structure ValidationInput where
  name : String
  coordinate : String
  installNonce : String
  deriving ToJson

structure ValidationOutput where
  valid : Bool
  deriving ToJson

def validationCases : List ValidationInput :=
  [ ⟨"valid-canonical", "gents/notes_v2", nonceA⟩
  , ⟨"empty-coordinate", "", nonceA⟩
  , ⟨"missing-slash", "notes", nonceA⟩
  , ⟨"extra-slash", "gents/notes/extra", nonceA⟩
  , ⟨"empty-namespace", "/notes", nonceA⟩
  , ⟨"empty-name", "gents/", nonceA⟩
  , ⟨"uppercase-coordinate", "Gents/notes", nonceA⟩
  , ⟨"hyphen-coordinate", "gents/my-notes", nonceA⟩
  , ⟨"leading-digit-name", "gents/1notes", nonceA⟩
  , ⟨"leading-underscore-name", "gents/_notes", nonceA⟩
  , ⟨"trailing-whitespace-coordinate", "gents/notes ", nonceA⟩
  , ⟨"empty-nonce", "gents/notes", ""⟩
  , ⟨"short-nonce", "gents/notes", String.mk (List.replicate 63 '0')⟩
  , ⟨"long-nonce", "gents/notes", String.mk (List.replicate 65 '0')⟩
  , ⟨"uppercase-hex-nonce", "gents/notes", String.mk (List.replicate 64 'A')⟩
  , ⟨"non-hex-nonce", "gents/notes", String.mk (List.replicate 64 'g')⟩
  , ⟨"mixed-valid-invalid-hex-nonce", "gents/notes", String.mk (List.replicate 63 'a' ++ ['z'])⟩
  , ⟨"non-ascii-64-char-nonce", "gents/notes", String.mk (List.replicate 64 'é')⟩ ]

@[conformance_family]
def inputValidation : Family ValidationInput ValidationOutput where
  inputs := validationCases
  model := fun i => { valid := validDerivationInputs i.coordinate i.installNonce }

structure BindingPlanInput where
  name : String
  coordinate : String
  recorded : Option PackBinding
  provisioned : Option PackBinding
  deriving ToJson

structure BindingPlanOutput where
  accepted : Bool
  selected : Option PackBinding
  deriving ToJson

def bindingA : PackBinding := ⟨"gents/notes", nonceA, packDidA⟩
def bindingB : PackBinding := ⟨"gents/notes", nonceB, packDidB⟩

def bindingPlanCases : List BindingPlanInput :=
  [ ⟨"fresh-install-uses-provisioned", "gents/notes", none, some bindingA⟩
  , ⟨"upgrade-keeps-recorded-without-provisioning", "gents/notes", some bindingA, none⟩
  , ⟨"upgrade-ignores-replacement-binding", "gents/notes", some bindingA, some bindingB⟩
  , ⟨"reinstall-after-uninstall-takes-fresh-binding", "gents/notes", none, some bindingB⟩
  , ⟨"fresh-install-missing-provisioned-refused", "gents/notes", none, none⟩
  , ⟨"invalid-coordinate-refused", "bad-coord", none, some ⟨"bad-coord", nonceA, packDidA⟩⟩
  , ⟨"provisioned-coordinate-mismatch-refused", "gents/notes", none,
      some ⟨"gents/other", nonceA, packDidA⟩⟩
  , ⟨"recorded-coordinate-mismatch-refused", "gents/notes",
      some ⟨"gents/other", nonceA, packDidA⟩, some bindingB⟩
  , ⟨"invalid-nonce-refused", "gents/notes", none, some ⟨"gents/notes", "short", packDidA⟩⟩
  , ⟨"empty-pack-did-refused", "gents/notes", none, some ⟨"gents/notes", nonceA, ""⟩⟩
  , ⟨"non-did-key-pack-did-refused", "gents/notes", none,
      some ⟨"gents/notes", nonceA, "not-a-did"⟩⟩ ]

@[conformance_family]
def bindingPlan : Family BindingPlanInput BindingPlanOutput where
  inputs := bindingPlanCases
  model := fun i =>
    let selected := planBinding i.coordinate i.recorded i.provisioned
    { accepted := selected.isSome, selected }

inductive RecordedBindingKind where
  | absent
  | matchingDerived
  | foreignNodeDerived
  | otherPackDerived
  | wrongCoordinate
  | invalidNonce
  | invalidDid
  deriving ToJson

structure VerifiedBindingInput where
  name : String
  coordinate : String
  hasExportableRoot : Bool
  recordedKind : RecordedBindingKind
  deriving ToJson

structure VerifiedBindingOutput where
  outcome : VerifiedBindingOutcome
  deriving ToJson

def verifiedBindingCases : List VerifiedBindingInput :=
  [ ⟨"fresh-install-provisions", "gents/notes", true, .absent⟩
  , ⟨"fresh-install-nonexportable-refused", "gents/notes", false, .absent⟩
  , ⟨"upgrade-matching-binding-kept", "gents/notes", true, .matchingDerived⟩
  , ⟨"upgrade-matching-binding-nonexportable-refused", "gents/notes", false, .matchingDerived⟩
  , ⟨"upgrade-foreign-node-did-refused", "gents/notes", true, .foreignNodeDerived⟩
  , ⟨"upgrade-other-pack-did-refused", "gents/notes", true, .otherPackDerived⟩
  , ⟨"upgrade-wrong-coordinate-refused", "gents/notes", true, .wrongCoordinate⟩
  , ⟨"upgrade-invalid-nonce-refused", "gents/notes", true, .invalidNonce⟩
  , ⟨"upgrade-invalid-did-refused", "gents/notes", true, .invalidDid⟩
  , ⟨"invalid-coordinate-refused-before-root-check", "bad-coord", false, .absent⟩ ]

def VerifiedBindingInput.model (i : VerifiedBindingInput) : VerifiedBindingOutput :=
  let (recorded, derivedMatches) : Option PackBinding × Bool :=
    match i.recordedKind with
    | .absent => (none, false)
    | .matchingDerived => (some ⟨i.coordinate, nonceA, packDidA⟩, true)
    | .foreignNodeDerived => (some ⟨i.coordinate, nonceA, packDidB⟩, false)
    | .otherPackDerived => (some ⟨i.coordinate, nonceA, packDidB⟩, false)
    | .wrongCoordinate => (some ⟨"gents/other", nonceA, packDidA⟩, false)
    | .invalidNonce => (some ⟨i.coordinate, "short", packDidA⟩, false)
    | .invalidDid => (some ⟨i.coordinate, nonceA, "not-a-did"⟩, false)
  { outcome := planVerifiedBinding i.coordinate recorded i.hasExportableRoot derivedMatches }

@[conformance_family]
def verifiedBindingPlan : Family VerifiedBindingInput VerifiedBindingOutput where
  inputs := verifiedBindingCases
  model := VerifiedBindingInput.model

deriving instance ToJson for Identity.PackIdentity.PackResources
deriving instance ToJson for Identity.PackIdentity.InstallationIdentityOutcome

structure InstallationIdentityInput where
  name : String
  coordinate : String
  hasDocuments : Bool
  hasCollections : Bool
  hasExportableRoot : Bool
  recordedKind : RecordedBindingKind
  deriving ToJson

structure InstallationIdentityOutput where
  outcome : InstallationIdentityOutcome
  deriving ToJson

def installationIdentityCases : List InstallationIdentityInput :=
  [ ⟨"fresh-documents-pack-binds", "gents/notes", true, true, true, .absent⟩
  , ⟨"fresh-schema-only-pack-binds", "gents/notes", false, true, true, .absent⟩
  , ⟨"assets-only-pack-records-none", "gents/notes", false, false, true, .absent⟩
  , ⟨"assets-only-pack-in-a-home-without-a-node-records-none", "gents/notes",
      false, false, false, .absent⟩
  , ⟨"upgrade-keeps-a-matching-binding", "gents/notes", true, true, true, .matchingDerived⟩
  , ⟨"upgrade-keeps-the-binding-when-the-new-version-drops-its-resources",
      "gents/notes", false, false, true, .matchingDerived⟩
  , ⟨"upgrade-refuses-a-foreign-node-did", "gents/notes", true, true, true,
      .foreignNodeDerived⟩
  , ⟨"upgrade-refuses-another-packs-did", "gents/notes", true, true, true,
      .otherPackDerived⟩
  , ⟨"upgrade-refuses-a-wrong-coordinate", "gents/notes", true, true, true,
      .wrongCoordinate⟩
  , ⟨"upgrade-refuses-an-invalid-nonce", "gents/notes", true, true, true, .invalidNonce⟩
  , ⟨"upgrade-refuses-an-invalid-did", "gents/notes", true, true, true, .invalidDid⟩
  , ⟨"nonexportable-root-refuses-before-binding", "gents/notes", true, true, false,
      .absent⟩
  , ⟨"nonexportable-root-refuses-a-recorded-binding", "gents/notes", true, true, false,
      .matchingDerived⟩
  , ⟨"invalid-coordinate-refused", "bad-coord", true, true, true, .absent⟩ ]

def InstallationIdentityInput.recorded : InstallationIdentityInput → Option PackBinding
  | i =>
    match i.recordedKind with
    | .absent => none
    | .matchingDerived => some ⟨i.coordinate, nonceA, packDidA⟩
    | .foreignNodeDerived => some ⟨i.coordinate, nonceA, packDidB⟩
    | .otherPackDerived => some ⟨i.coordinate, nonceA, packDidB⟩
    | .wrongCoordinate => some ⟨"gents/other", nonceA, packDidA⟩
    | .invalidNonce => some ⟨i.coordinate, "short", packDidA⟩
    | .invalidDid => some ⟨i.coordinate, nonceA, "not-a-did"⟩

def InstallationIdentityInput.derivedMatches : InstallationIdentityInput → Bool
  | i =>
    match i.recordedKind with
    | .matchingDerived => true
    | _ => false

def InstallationIdentityInput.model (i : InstallationIdentityInput) :
    InstallationIdentityOutput :=
  { outcome := planInstallationIdentity i.coordinate
      ⟨i.hasDocuments, i.hasCollections⟩ i.recorded i.hasExportableRoot
      i.derivedMatches }

@[conformance_family]
def installationIdentity : Family InstallationIdentityInput InstallationIdentityOutput where
  inputs := installationIdentityCases
  model := InstallationIdentityInput.model

end Conformance.PackIdentity
