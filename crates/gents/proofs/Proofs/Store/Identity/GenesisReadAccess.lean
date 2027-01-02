/-! What a node receiving a replicated document's genesis may read of it before
any relationship reaches it. Only an enrollment record, under this home's
Household policy, is read from its genesis, by the node it names as its first
reader.

External premise: DefraDB asks the runtime once per received genesis, with the
policy ID and resource of the receiving collection's own binding, and can take
no refusal from it; an absent answer leaves the genesis unread. -/

namespace Identity.GenesisReadAccess

/-- The receiving collection. Each enrollment record is listed; every other
collection is `other`. -/
inductive Collection where
  | networkEnrollmentRequest
  | networkEnrollmentDecision
  | networkAuthorizationRevision
  | networkEnrollmentRouteReceipt
  | enrollmentRenewalIntent
  | enrollmentRenewalOffer
  | other
  deriving DecidableEq, Repr

inductive Resource where
  | enrollmentRecords
  | other
  deriving DecidableEq, Repr

/-- Whether the collection's binding names this home's Household policy ID,
or any other policy. -/
inductive Binding where
  | homeHousehold
  | otherPolicy
  deriving DecidableEq, Repr

inductive Access where
  | none
  | addressedReceiver
  /-- A collection whose genesis this home reads is bound to a policy other
  than its Household policy. Since a policy's ID is the home's own, the
  bindings and the IDs disagree about which home this is; that is reported,
  never read as the absence of access. -/
  | policyMismatch
  deriving DecidableEq, Repr

def Collection.enrollmentRecord : Collection → Bool
  | .networkEnrollmentRequest | .networkEnrollmentDecision | .networkAuthorizationRevision
  | .networkEnrollmentRouteReceipt | .enrollmentRenewalIntent | .enrollmentRenewalOffer => true
  | _ => false

/-- The access the Household policy gives a genesis of this collection and
resource, whatever the binding. -/
def householdAccess (collection : Collection) (resource : Resource) : Access :=
  match resource with
  | .enrollmentRecords => if collection.enrollmentRecord then .addressedReceiver else .none
  | .other => .none

def receiverAccess (collection : Collection) (resource : Resource) (binding : Binding) : Access :=
  match householdAccess collection resource, binding with
  | .none, _ => .none
  | access, .homeHousehold => access
  | _, .otherPolicy => .policyMismatch

theorem only_the_home_household_policy_grants
    (collection : Collection) (resource : Resource)
    (h : receiverAccess collection resource .otherPolicy ≠ .none) :
    receiverAccess collection resource .otherPolicy = .policyMismatch := by
  cases collection <;> cases resource <;> simp_all [receiverAccess, householdAccess,
    Collection.enrollmentRecord]

theorem a_mismatch_is_reported_exactly_where_the_home_would_grant
    (collection : Collection) (resource : Resource) :
    (receiverAccess collection resource .otherPolicy = .policyMismatch)
      = (receiverAccess collection resource .homeHousehold ≠ .none) := by
  cases collection <;> cases resource <;> simp [receiverAccess, householdAccess,
    Collection.enrollmentRecord]

theorem only_an_enrollment_record_is_read_and_only_by_its_addressed_receiver :
    ∀ collection resource,
      (receiverAccess collection resource .homeHousehold ≠ .none ↔
        collection.enrollmentRecord = true ∧ resource = .enrollmentRecords) ∧
      (receiverAccess collection resource .homeHousehold ≠ .none →
        receiverAccess collection resource .homeHousehold = .addressedReceiver) := by
  intro collection resource
  cases collection <;> cases resource <;> simp [receiverAccess, householdAccess,
    Collection.enrollmentRecord]

end Identity.GenesisReadAccess
