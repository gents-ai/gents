import Proofs.Store.Identity.PackIdentity
import Proofs.Conformance.Family

namespace Conformance.PackIdentity

open Lean Identity.PackIdentity

deriving instance ToJson for Identity.PackIdentity.DerivationInput
deriving instance ToJson for Identity.PackIdentity.PackBinding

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

end Conformance.PackIdentity
