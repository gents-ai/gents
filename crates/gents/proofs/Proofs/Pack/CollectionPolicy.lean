/-!
# ACP policy admission for pack-declared collections

A pack may declare application document access policies (`manifest.policies`,
each an `Identity.ApplicationPolicy.Definition`) and bind its schema SDL
collections to them via `@policy(id: "$<policy_name>", resource: "<resource>")`.

Rules owned here:
1. A pack collection may never bind to a built-in runtime policy (`$household`,
   `$mailbox`, `$client_journal`, `$tool_file_change`, or any built-in runtime
   policy ID). Runtime policies govern runtime collections only; pack policies
   stay inside `Identity.ApplicationPolicy`.
2. A pack collection may never bind to an arbitrary literal `@policy(id: "...")`
   outside the pack's own declared `manifest.policies`. Every policy-bound pack
   collection must reference a `$<name>` policy declared by the pack, admitted by
   `Identity.ApplicationPolicy.admissible`, and declaring `<res>`.
3. A collection's schema contract includes its `@policy(id, resource)` binding:
   an unprotected live collection cannot satisfy a policy-protected declaration,
   and two declarations with different policy IDs or resources conflict
   (`policyContractMatches`).

Rust owners:
- `crates/gents-pack/src/pack/collection_policy.rs`
- `crates/gents-store/src/config_client/schema_contract.rs`
-/

namespace Pack.CollectionPolicy

/-- Classification of the `@policy(...)` directive on one pack-declared type. -/
inductive PolicyBindingKind where
  | unbound
  | builtInRef
  | declaredRef
  | concreteRef
  deriving DecidableEq, Repr

/-- Decision for admitting a collection's `@policy(...)` binding during pack
pre-publish validation. -/
inductive PolicyBindingOutcome where
  | admitUnbound
  | admitDeclared
  | refuseBuiltIn
  | refuseConcrete
  | refuseUndeclaredPolicy
  | refuseInvalidPolicy
  | refuseUndeclaredResource
  deriving DecidableEq, Repr

def PolicyBindingOutcome.admitted : PolicyBindingOutcome → Bool
  | .admitUnbound | .admitDeclared => true
  | .refuseBuiltIn | .refuseConcrete | .refuseUndeclaredPolicy | .refuseInvalidPolicy
  | .refuseUndeclaredResource => false

/-- Admission decision for a pack collection's `@policy(...)` binding. -/
def admitCollectionPolicy
    (kind : PolicyBindingKind)
    (policyDeclared policyAdmissible resourceDeclared : Bool) :
    PolicyBindingOutcome :=
  match kind with
  | .unbound => .admitUnbound
  | .builtInRef => .refuseBuiltIn
  | .concreteRef => .refuseConcrete
  | .declaredRef =>
    if !policyDeclared then .refuseUndeclaredPolicy
    else if !policyAdmissible then .refuseInvalidPolicy
    else if !resourceDeclared then .refuseUndeclaredResource
    else .admitDeclared

/-- Whether a live collection's `@policy(id, resource)` binding satisfies a
declared schema's policy binding. Both absent matches; if either side carries a
policy, both policy ID and resource name must match identically. -/
def policyContractMatches (declaredPresent livePresent sameId sameResource : Bool) : Bool :=
  match declaredPresent, livePresent with
  | false, false => true
  | true, true => sameId && sameResource
  | _, _ => false

theorem built_in_policy_always_refused
    (policyDeclared policyAdmissible resourceDeclared : Bool) :
    admitCollectionPolicy .builtInRef policyDeclared policyAdmissible resourceDeclared =
      .refuseBuiltIn := rfl

theorem concrete_policy_always_refused
    (policyDeclared policyAdmissible resourceDeclared : Bool) :
    admitCollectionPolicy .concreteRef policyDeclared policyAdmissible resourceDeclared =
      .refuseConcrete ∧
      (admitCollectionPolicy .concreteRef policyDeclared policyAdmissible resourceDeclared).admitted =
        false := by
  constructor <;> rfl

theorem undeclared_policy_refused (policyAdmissible resourceDeclared : Bool) :
    admitCollectionPolicy .declaredRef false policyAdmissible resourceDeclared =
      .refuseUndeclaredPolicy := rfl

theorem invalid_policy_refused (resourceDeclared : Bool) :
    admitCollectionPolicy .declaredRef true false resourceDeclared =
      .refuseInvalidPolicy := rfl

theorem undeclared_resource_refused :
    admitCollectionPolicy .declaredRef true true false =
      .refuseUndeclaredResource := rfl

theorem declared_valid_policy_admitted :
    admitCollectionPolicy .declaredRef true true true = .admitDeclared ∧
      (admitCollectionPolicy .declaredRef true true true).admitted = true := by
  decide

theorem unprotected_live_cannot_match_protected_declaration (sameId sameResource : Bool) :
    policyContractMatches true false sameId sameResource = false := rfl

theorem protected_live_cannot_match_unprotected_declaration (sameId sameResource : Bool) :
    policyContractMatches false true sameId sameResource = false := rfl

theorem different_policy_id_cannot_match (sameResource : Bool) :
    policyContractMatches true true false sameResource = false := rfl

theorem different_policy_resource_cannot_match (sameId : Bool) :
    policyContractMatches true true sameId false = false := by
  cases sameId <;> rfl

theorem identical_policy_binding_matches :
    policyContractMatches true true true true = true := rfl

end Pack.CollectionPolicy
