import Proofs.P2P.Enrollment.State
import Proofs.Conformance.Family

namespace Conformance.EnrollmentCandidateSealingKey

open Lean

structure KeyInput where
  key : Option String
  kemKey : Option String
  deriving ToJson

@[conformance_family]
def fields : Conformance.Family KeyInput (List String) where
  inputs := [{ key := none, kemKey := none },
    { key := some "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a",
      kemKey := some "kem-key" }]
  model := fun i => Enrollment.candidateSealingKeyFields i.key ++
    Enrollment.candidateSealingKemKeyFields i.kemKey

end Conformance.EnrollmentCandidateSealingKey

namespace EnrollmentCandidateSealingKeys

@[conformance_function]
def valid (x25519 mlKem sealed : Bool) : Bool := Enrollment.sealingKeySetValid x25519 mlKem sealed

@[conformance_function]
def canOpen (x25519 mlKem requestMatches approvalMatches : Bool) : Bool :=
  Enrollment.canOpenSealedAnswer x25519 mlKem requestMatches approvalMatches

@[conformance_function]
def decisionValid (approved requestHasKeys decisionHasAnswer : Bool) : Bool :=
  Enrollment.sealedDecisionValid approved requestHasKeys decisionHasAnswer

end EnrollmentCandidateSealingKeys

namespace Enrollment

deriving instance Lean.ToJson for PairingStage, PairingSigner
attribute [conformance_function] pairingProgressSigner pairingProgressAdmitted

end Enrollment
