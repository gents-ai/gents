import Lean
import Proofs.Store.StoreMigration

/-!
Actor ownership preservation and deterministic managed-Agent DID derivation
across staged store migrations and policy-ID rotations.

External premise (`crates/gents-store/src/identity/agent.rs`, `derive_from_root`
and `is_valid_agent_creation_nonce`): a managed Agent's signing key and DID are
derived deterministically from the home's Node key (`node_key`) and the 32-byte
canonical lowercase hex `creation_nonce` stored on its `Agent` document. Because
`StoreMigration.changeRule .identityDerivationChange` is `.forbidden`, a staged
migration never changes `node_key` or the derivation function; therefore
re-deriving each managed Agent from `(node_key, creation_nonce)` recovers the
exact original `Agent` DID and signing key, enabling the migrator to recreate
every Agent-owned document as that exact Agent without forging ownership.

Every migrated document preserves both its native DefraDB owner DID and creator
DID. On a Local DAC home (`AcpProvider.local`), offline replay preserves any
authentic non-empty source owner DID (including approved Desktop/iOS/CLI client
principals or historical deleted Agents) verbatim in the local Zanzibar store
without re-homing to `nac_owner` or `node_did`, while still requiring the User's
migration authority and strict `deriveAgentKey` verification for every live
local `Agent` document. On a Vera home (`AcpProvider.vera`), consensus requires
each owner's cryptographic signature, so an `externalActor` whose private key
this home does not hold always fails closed under the default `failClosed`
policy rather than forging ownership or silently re-homing documents.
-/

namespace StoreMigration.Ownership

/-- The actor class that natively owns a document in DefraDB. -/
inductive ActorClass where
  | user
  | node
  | managedAgent
  | externalActor
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Outcome of checking whether the migration process holds cryptographic
custody to re-create a document as its exact original owner. -/
inductive CustodyVerdict where
  | signAsUser
  | signAsNode
  | signAsDerivedAgent
  | preserveLocalOwner
  | refuseUserCustodyUnavailable
  | refuseNodeKeyUnavailable
  | refuseInvalidAgentNonce
  | refuseAgentDerivationMismatch
  | refuseExternalOwnerUnreachable
  deriving BEq, DecidableEq, Repr, Lean.ToJson

def CustodyVerdict.admitted : CustodyVerdict → Bool
  | .signAsUser | .signAsNode | .signAsDerivedAgent | .preserveLocalOwner => true
  | _ => false

def CustodyVerdict.signingClass : CustodyVerdict → Option ActorClass
  | .signAsUser => some .user
  | .signAsNode => some .node
  | .signAsDerivedAgent => some .managedAgent
  | .preserveLocalOwner => some .externalActor
  | _ => none

/-- Decide whether the migrator may replay target-store writes for a document
owned by `actorClass` under `provider`.
- `user`: requires a held User key or valid short-lived native delegation.
- `node`: requires an available signing Node key.
- `managedAgent`: requires the Node key, a valid canonical `creation_nonce`
  recovered from the source `Agent` document (never fabricated), and exact
  equality between the re-derived DID and the recorded Agent DID.
- `externalActor`:
  - on `AcpProvider.local`: preserves the authentic source `ownerDid` verbatim
    in the local Zanzibar store when User migration custody is held (never
    re-homed to `user` or `node`).
  - on `AcpProvider.vera`: never forged; always refused because Vera consensus
    requires the external actor's signature. -/
def resolveOwnerCustody
    (provider : AcpProvider)
    (actorClass : ActorClass)
    (userCustodyHeld nodeKeyAvailable validCreationNonce derivedDidMatches : Bool) :
    CustodyVerdict :=
  match actorClass with
  | .user =>
    if userCustodyHeld then .signAsUser else .refuseUserCustodyUnavailable
  | .node =>
    if nodeKeyAvailable then .signAsNode else .refuseNodeKeyUnavailable
  | .managedAgent =>
    if !nodeKeyAvailable then .refuseNodeKeyUnavailable
    else if !validCreationNonce then .refuseInvalidAgentNonce
    else if !derivedDidMatches then .refuseAgentDerivationMismatch
    else .signAsDerivedAgent
  | .externalActor =>
    match provider with
    | .local =>
      if userCustodyHeld then .preserveLocalOwner else .refuseUserCustodyUnavailable
    | .vera =>
      .refuseExternalOwnerUnreachable

/-- Canonical key-derivation identity for a locally managed Agent, abstracting
collision-free HKDF/Ed25519 derivation from `(nodeKey, creationNonce)`. -/
structure DerivedAgentKey where
  nodeKey : String
  creationNonce : String
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Deterministically derive a managed Agent's key identity from `(nodeKey,
creationNonce)`. Returns `none` whenever `nodeKey` is empty or `nonceValid` is
`false` (never fabricates a nonce). Independent of lineage, policy IDs, and
document migration order. -/
def deriveAgentKey (nodeKey creationNonce : String) (nonceValid : Bool) :
    Option DerivedAgentKey :=
  if nonceValid && !nodeKey.isEmpty then
    some { nodeKey, creationNonce }
  else
    none

/-- Source document ownership metadata exported before rebuilding the staged
store. Preserves `ownerDid` and `creatorDid` distinctly. -/
structure SourceDocumentOwner where
  docId : String
  provider : AcpProvider
  actorClass : ActorClass
  ownerDid : String
  creatorDid : String
  userCustodyHeld : Bool
  nodeKeyAvailable : Bool
  validCreationNonce : Bool
  derivedDidMatches : Bool
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- Target document ownership record emitted into the staged store. -/
structure MigratedDocumentOwner where
  sourceDocId : String
  targetDocId : String
  actorClass : ActorClass
  ownerDid : String
  creatorDid : String
  signerDid : String
  signingClass : ActorClass
  deriving BEq, DecidableEq, Repr, Lean.ToJson

/-- A migrated document is forged if its native owner changed, its recorded
creator changed, the signer was not the original owner, or the signing class
does not match the document's actor class. -/
def isForged (src : SourceDocumentOwner) (dst : MigratedDocumentOwner) : Bool :=
  dst.ownerDid != src.ownerDid ||
    dst.creatorDid != src.creatorDid ||
    dst.signerDid != src.ownerDid ||
    dst.signingClass != src.actorClass

/-- Attempt to re-home a single source document into the staged store under
`targetDocId`, preserving exact ownership and refusing whenever custody is
unavailable. -/
def migrateDocumentOwner (src : SourceDocumentOwner) (targetDocId : String) :
    Except CustodyVerdict MigratedDocumentOwner :=
  let verdict := resolveOwnerCustody src.provider src.actorClass src.userCustodyHeld
    src.nodeKeyAvailable src.validCreationNonce src.derivedDidMatches
  match verdict.signingClass with
  | some signingClass =>
    .ok { sourceDocId := src.docId
          targetDocId
          actorClass := src.actorClass
          ownerDid := src.ownerDid
          creatorDid := src.creatorDid
          signerDid := src.ownerDid
          signingClass }
  | none => .error verdict

/-- How a batch migration handles unreachable external owners.
- `failClosed` (default): any single unreachable owner refuses the entire
  migration before writing to the staged store.
- `quarantineExternal`: external-actor documents whose keys are absent are
  quarantined out of the target store (requiring explicit operator consent)
  rather than forged, while missing local `User`/`Node`/`ManagedAgent` custody
  still refuses the whole migration. -/
inductive UnreachableOwnerPolicy where
  | failClosed
  | quarantineExternal
  deriving BEq, DecidableEq, Repr, Lean.ToJson

structure BatchOwnershipOutcome where
  migrated : List MigratedDocumentOwner
  quarantined : List String
  deriving BEq, DecidableEq, Repr

/-- One step of batch ownership planning. -/
def planBatchStep (policy : UnreachableOwnerPolicy)
    (acc : BatchOwnershipOutcome) (entry : SourceDocumentOwner × String) :
    Except CustodyVerdict BatchOwnershipOutcome :=
  let (src, targetDocId) := entry
  match migrateDocumentOwner src targetDocId with
  | .ok dst => .ok { acc with migrated := acc.migrated ++ [dst] }
  | .error verdict =>
    match policy, verdict with
    | .quarantineExternal, .refuseExternalOwnerUnreachable =>
      .ok { acc with quarantined := acc.quarantined ++ [src.docId] }
    | _, _ => .error verdict

/-- Plan ownership preservation for every source document in a single pre-write
pass. Under `failClosed`, one unreachable owner refuses the whole batch; under
`quarantineExternal`, only unreachable `externalActor` rows may be quarantined
and never enter `migrated`. -/
def planBatchOwnership (policy : UnreachableOwnerPolicy)
    (docs : List (SourceDocumentOwner × String)) :
    Except CustodyVerdict BatchOwnershipOutcome :=
  docs.foldlM (planBatchStep policy) { migrated := [], quarantined := [] }

theorem admitted_custody_matches_exact_actor_class
    (p : AcpProvider) (c : ActorClass) (u n v m : Bool)
    (h : (resolveOwnerCustody p c u n v m).admitted = true) :
    (resolveOwnerCustody p c u n v m).signingClass = some c := by
  cases p <;> cases c <;> cases u <;> cases n <;> cases v <;> cases m <;>
    simp_all [resolveOwnerCustody, CustodyVerdict.admitted, CustodyVerdict.signingClass]

theorem managed_agent_custody_iff
    (p : AcpProvider) (u n v m : Bool) :
    resolveOwnerCustody p .managedAgent u n v m = .signAsDerivedAgent ↔
      n = true ∧ v = true ∧ m = true := by
  cases p <;> cases u <;> cases n <;> cases v <;> cases m <;> decide

theorem vera_external_actor_never_admitted
    (u n v m : Bool) :
    (resolveOwnerCustody .vera .externalActor u n v m).admitted = false := by
  cases u <;> cases n <;> cases v <;> cases m <;> rfl

theorem local_external_actor_preserves_owner_verbatim
    (n v m : Bool) :
    resolveOwnerCustody .local .externalActor true n v m = .preserveLocalOwner ∧
      (resolveOwnerCustody .local .externalActor true n v m).signingClass = some .externalActor := by
  cases n <;> cases v <;> cases m <;> decide

theorem local_external_actor_never_rehomed_to_user_or_node
    (u n v m : Bool) :
    (resolveOwnerCustody .local .externalActor u n v m).signingClass ≠ some .user ∧
      (resolveOwnerCustody .local .externalActor u n v m).signingClass ≠ some .node := by
  cases u <;> cases n <;> cases v <;> cases m <;> decide

theorem local_external_actor_requires_user_custody
    (n v m : Bool) :
    (resolveOwnerCustody .local .externalActor false n v m).admitted = false := by
  cases n <;> cases v <;> cases m <;> rfl

theorem user_doc_never_signed_without_user_custody
    (p : AcpProvider) (n v m : Bool) :
    (resolveOwnerCustody p .user false n v m).admitted = false := by
  cases p <;> cases n <;> cases v <;> cases m <;> rfl

theorem node_doc_never_signed_without_node_key
    (p : AcpProvider) (u v m : Bool) :
    (resolveOwnerCustody p .node u false v m).admitted = false := by
  cases p <;> cases u <;> cases v <;> cases m <;> rfl

theorem node_never_rehomed_to_agent_or_user
    (p : AcpProvider) (u n v m : Bool) :
    (resolveOwnerCustody p .node u n v m).signingClass ≠ some .managedAgent ∧
      (resolveOwnerCustody p .node u n v m).signingClass ≠ some .user := by
  cases p <;> cases u <;> cases n <;> cases v <;> cases m <;> decide

theorem agent_never_rehomed_to_node_or_user
    (p : AcpProvider) (u n v m : Bool) :
    (resolveOwnerCustody p .managedAgent u n v m).signingClass ≠ some .node ∧
      (resolveOwnerCustody p .managedAgent u n v m).signingClass ≠ some .user := by
  cases p <;> cases u <;> cases n <;> cases v <;> cases m <;> decide

theorem deriveAgentKey_injective
    (k1 n1 k2 n2 : String) (v1 v2 : Bool) (d : DerivedAgentKey)
    (h1 : deriveAgentKey k1 n1 v1 = some d)
    (h2 : deriveAgentKey k2 n2 v2 = some d) :
    k1 = k2 ∧ n1 = n2 := by
  unfold deriveAgentKey at h1 h2
  split at h1
  · cases h1
    split at h2
    · cases h2
      exact ⟨rfl, rfl⟩
    · cases h2
  · cases h1

theorem invalid_nonce_never_derives_agent_key (k n : String) :
    deriveAgentKey k n false = none := by
  simp [deriveAgentKey]

theorem empty_node_key_never_derives_agent_key (n : String) (v : Bool) :
    deriveAgentKey "" n v = none := by
  cases v <;> rfl

/-- Preserving `nodeKey` and a valid `creationNonce` across any policy-ID
rotation (`oldPolicyId → newPolicyId`) yields the identical derived Agent key,
because `StoreMigration.changeRule .identityDerivationChange` is `.forbidden`. -/
theorem agent_identity_invariant_across_policy_rotation
    (nodeKey creationNonce _oldPolicyId _newPolicyId : String)
    (hNonEmpty : nodeKey.isEmpty = false) :
    (StoreMigration.changeRule .identityDerivationChange).handling = .forbidden ∧
      deriveAgentKey nodeKey creationNonce true =
        some { nodeKey, creationNonce } := by
  refine ⟨by decide, ?_⟩
  simp [deriveAgentKey, hNonEmpty]

theorem migrateDocumentOwner_preserves_owner_and_never_forges
    (src : SourceDocumentOwner) (targetDocId : String) (dst : MigratedDocumentOwner)
    (h : migrateDocumentOwner src targetDocId = .ok dst) :
    isForged src dst = false ∧
      dst.ownerDid = src.ownerDid ∧
      dst.creatorDid = src.creatorDid ∧
      dst.signerDid = src.ownerDid ∧
      dst.signingClass = src.actorClass := by
  unfold migrateDocumentOwner at h
  generalize hv : resolveOwnerCustody src.provider src.actorClass src.userCustodyHeld
    src.nodeKeyAvailable src.validCreationNonce src.derivedDidMatches = v at h
  cases hs : v.signingClass with
  | none =>
    simp [hs] at h
  | some sc =>
    simp [hs] at h
    subst h
    have hAdmit : v.admitted = true := by
      cases v <;> simp_all [CustodyVerdict.signingClass, CustodyVerdict.admitted]
    have hClass : v.signingClass = some src.actorClass := by
      rw [← hv]
      exact admitted_custody_matches_exact_actor_class src.provider src.actorClass src.userCustodyHeld
        src.nodeKeyAvailable src.validCreationNonce src.derivedDidMatches (hv ▸ hAdmit)
    have hEq : sc = src.actorClass := Option.some.inj (hs.symm.trans hClass)
    subst hEq
    refine ⟨?_, rfl, rfl, rfl, rfl⟩
    unfold isForged
    cases src.actorClass <;> simp <;> decide

private theorem foldlM_failClosed_refuses_if_any_error
    (docs : List (SourceDocumentOwner × String))
    (acc : BatchOwnershipOutcome)
    (bad : SourceDocumentOwner × String)
    (hMem : bad ∈ docs)
    (v : CustodyVerdict)
    (hErr : migrateDocumentOwner bad.1 bad.2 = .error v) :
    ∃ e, docs.foldlM (planBatchStep .failClosed) acc = .error e := by
  induction docs generalizing acc with
  | nil => cases hMem
  | cons hd tl ih =>
    simp only [List.foldlM, planBatchStep]
    cases hHd : migrateDocumentOwner hd.1 hd.2 with
    | error e =>
      exact ⟨e, rfl⟩
    | ok dst =>
      rcases List.mem_cons.mp hMem with rfl | hTl
      · rw [hHd] at hErr; cases hErr
      · exact ih { acc with migrated := acc.migrated ++ [dst] } hTl

/-- Under `failClosed`, a single document with unreachable custody refuses the
entire migration batch with zero emitted writes. -/
theorem batch_fail_closed_on_any_unreachable_owner
    (docs : List (SourceDocumentOwner × String))
    (bad : SourceDocumentOwner × String)
    (hMem : bad ∈ docs)
    (hUnreachable : (resolveOwnerCustody bad.1.provider bad.1.actorClass bad.1.userCustodyHeld
      bad.1.nodeKeyAvailable bad.1.validCreationNonce bad.1.derivedDidMatches).admitted = false) :
    ∃ e, planBatchOwnership .failClosed docs = .error e := by
  have hErr : ∃ v, migrateDocumentOwner bad.1 bad.2 = .error v := by
    unfold migrateDocumentOwner
    generalize hv : resolveOwnerCustody bad.1.provider bad.1.actorClass bad.1.userCustodyHeld
      bad.1.nodeKeyAvailable bad.1.validCreationNonce bad.1.derivedDidMatches = v
    rw [hv] at hUnreachable
    cases v <;> simp_all [CustodyVerdict.admitted, CustodyVerdict.signingClass]
  obtain ⟨v, hv⟩ := hErr
  exact foldlM_failClosed_refuses_if_any_error docs { migrated := [], quarantined := [] }
    bad hMem v hv

private theorem foldlM_preserves_unforged
    (policy : UnreachableOwnerPolicy)
    (docs : List (SourceDocumentOwner × String))
    (acc : BatchOwnershipOutcome)
    (hAcc : ∀ d ∈ acc.migrated, ∃ s, s.docId = d.sourceDocId ∧ isForged s d = false)
    (out : BatchOwnershipOutcome)
    (hFold : docs.foldlM (planBatchStep policy) acc = .ok out) :
    ∀ d ∈ out.migrated, ∃ s, s.docId = d.sourceDocId ∧ isForged s d = false := by
  induction docs generalizing acc with
  | nil =>
    simp [List.foldlM, pure, Except.pure] at hFold
    subst hFold
    exact hAcc
  | cons hd tl ih =>
    simp only [List.foldlM, planBatchStep] at hFold
    cases hHd : migrateDocumentOwner hd.1 hd.2 with
    | ok dst =>
      simp only [hHd, bind, Except.bind] at hFold
      apply ih { acc with migrated := acc.migrated ++ [dst] } _ hFold
      intro d hdMem
      rcases List.mem_append.mp hdMem with hOld | hNew
      · exact hAcc d hOld
      · simp only [List.mem_singleton] at hNew
        have hOk := migrateDocumentOwner_preserves_owner_and_never_forges hd.1 hd.2 dst hHd
        have hSrcId : dst.sourceDocId = hd.1.docId := by
          unfold migrateDocumentOwner at hHd
          cases hsc : (resolveOwnerCustody hd.1.provider hd.1.actorClass hd.1.userCustodyHeld
            hd.1.nodeKeyAvailable hd.1.validCreationNonce hd.1.derivedDidMatches).signingClass <;>
            simp [hsc] at hHd
          cases hHd
          rfl
        rw [hNew]
        exact ⟨hd.1, hSrcId.symm, hOk.1⟩
    | error verdict =>
      simp only [hHd] at hFold
      cases policy with
      | failClosed =>
        simp [bind, Except.bind] at hFold
      | quarantineExternal =>
        cases verdict <;> simp [bind, Except.bind] at hFold
        exact ih { acc with quarantined := acc.quarantined ++ [hd.1.docId] } hAcc hFold

/-- Under every ownership policy (`failClosed` or `quarantineExternal`), no
forged document ever enters `out.migrated`. -/
theorem batch_ownership_never_emits_forged_document
    (policy : UnreachableOwnerPolicy)
    (docs : List (SourceDocumentOwner × String))
    (out : BatchOwnershipOutcome)
    (h : planBatchOwnership policy docs = .ok out) :
    ∀ d ∈ out.migrated, ∃ s, s.docId = d.sourceDocId ∧ isForged s d = false :=
  foldlM_preserves_unforged policy docs { migrated := [], quarantined := [] }
    (fun _ hNil => nomatch hNil) out h

end StoreMigration.Ownership
