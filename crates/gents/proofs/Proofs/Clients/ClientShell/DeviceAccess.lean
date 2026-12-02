/-! A node's device access as the desktop's Sharing page shows and decides it
(`hooks/deviceAccess.ts`).

The node records one access request per ask, so a device that asked again
holds several, and it keeps its access while any one of them is approved
(`Proofs.Store.Identity.EnrollmentGrant`: access stays held until the last
enrollment accounting for it is revoked). The page therefore shows a device,
not a request, and revoking a device decides every request it holds. -/

namespace DeviceAccess

abbrev DeviceId := Nat
abbrev RequestId := Nat

/-- `other` is any state the node may report that neither holds nor waits for
access; the page treats it as past. -/
inductive RequestState
  | pending | approved | rejected | revoked | other
  deriving DecidableEq, Repr

structure Request where
  id : RequestId
  device : DeviceId
  state : RequestState
  deriving DecidableEq, Repr

inductive Standing
  | waiting | admitted | past
  deriving DecidableEq, Repr

inductive Decision
  | approve | reject | revoke
  deriving DecidableEq, Repr

def requestsOf (rs : List Request) (d : DeviceId) : List Request :=
  rs.filter (·.device == d)

def isApproved (r : Request) : Bool := r.state == .approved
def isPending (r : Request) : Bool := r.state == .pending

/-- A device is admitted while any of its requests is approved, waiting while
none is and one is pending, and past otherwise. -/
def standing (rs : List Request) (d : DeviceId) : Standing :=
  let mine := requestsOf rs d
  if mine.any isApproved then .admitted
  else if mine.any isPending then .waiting
  else .past

/-- The devices in the order their first request was listed. -/
def firstSeen : List DeviceId → List DeviceId
  | [] => []
  | d :: ds => d :: (firstSeen ds).filter (· != d)

def devices (rs : List Request) : List DeviceId := firstSeen (rs.map (·.device))

/-- Approving a device approves one waiting request, since one approval is
access, and denies the others it has waiting, so none is left that a later
decision could approve as a second approval. A node stores every request a
device sends, a repeat while one is pending included. -/
def approval (rs : List Request) (d : DeviceId) : List (RequestId × Decision) :=
  match (requestsOf rs d).find? isPending with
  | some r =>
    (r.id, .approve) ::
      (((requestsOf rs d).filter isPending).filter (·.id != r.id)).map (·.id, .reject)
  | none => []

/-- Denying a device denies every request it has waiting. -/
def denial (rs : List Request) (d : DeviceId) : List (RequestId × Decision) :=
  ((requestsOf rs d).filter isPending).map (·.id, .reject)

/-- Revoking a device revokes every approval it holds and denies what it has
waiting, so no request of it is left that keeps or could restore access. -/
def revocation (rs : List Request) (d : DeviceId) : List (RequestId × Decision) :=
  ((requestsOf rs d).filter isApproved).map (·.id, .revoke) ++ denial rs d

/-- The node's answer to a decision about one request. -/
def decided (r : Request) : Decision → Request
  | .approve => if r.state = .pending then { r with state := .approved } else r
  | .reject => if r.state = .pending then { r with state := .rejected } else r
  | .revoke =>
    if r.state = .approved ∨ r.state = .pending then { r with state := .revoked } else r

/-- What a request comes to once its device's revocation lands: an approval
revoked, a waiting request denied. -/
def settledState : RequestState → RequestState
  | .approved => .revoked
  | .pending => .rejected
  | s => s

def settle (r : Request) : Request := { r with state := settledState r.state }

@[simp] theorem settle_device (r : Request) : (settle r).device = r.device := rfl

theorem settle_is_the_revocation_decision (r : Request) :
    settle r = if r.state = .approved then decided r .revoke else decided r .reject := by
  rcases r with ⟨id, device, state⟩
  cases state <;> simp [settle, settledState, decided]

/-- The node's requests once a device's revocation lands. -/
def revoked (rs : List Request) (d : DeviceId) : List Request :=
  rs.map fun r => if r.device = d then settle r else r

theorem every_approval_is_revoked (rs : List Request) (d : DeviceId) (r : Request)
    (hr : r ∈ requestsOf rs d) (ha : r.state = .approved) :
    (r.id, Decision.revoke) ∈ revocation rs d := by
  unfold revocation
  apply List.mem_append_left
  exact List.mem_map.mpr ⟨r, List.mem_filter.mpr ⟨hr, by simp [isApproved, ha]⟩, rfl⟩

theorem every_waiting_request_is_denied (rs : List Request) (d : DeviceId) (r : Request)
    (hr : r ∈ requestsOf rs d) (hp : r.state = .pending) :
    (r.id, Decision.reject) ∈ revocation rs d := by
  unfold revocation denial
  apply List.mem_append_right
  exact List.mem_map.mpr ⟨r, List.mem_filter.mpr ⟨hr, by simp [isPending, hp]⟩, rfl⟩

private theorem settled_holds_nothing (r : Request) :
    isApproved (settle r) = false ∧ isPending (settle r) = false := by
  rcases r with ⟨id, device, state⟩
  cases state <;> simp [settle, settledState, isApproved, isPending]

theorem a_revoked_device_holds_nothing (rs : List Request) (d : DeviceId) :
    standing (revoked rs d) d = .past := by
  have none_left : ∀ r ∈ requestsOf (revoked rs d) d,
      isApproved r = false ∧ isPending r = false := by
    intro r hr
    simp only [requestsOf, revoked, List.mem_filter, List.mem_map] at hr
    obtain ⟨⟨q, _, rfl⟩, hd⟩ := hr
    by_cases hq : q.device = d
    · simpa [hq] using settled_holds_nothing q
    · simp [hq] at hd
  have no_approved : (requestsOf (revoked rs d) d).any isApproved = false := by
    rw [List.any_eq_false]
    intro r hr
    simp [(none_left r hr).1]
  have no_pending : (requestsOf (revoked rs d) d).any isPending = false := by
    rw [List.any_eq_false]
    intro r hr
    simp [(none_left r hr).2]
  simp [standing, no_approved, no_pending]

theorem revoking_leaves_other_devices (rs : List Request) (d e : DeviceId) (h : e ≠ d) :
    requestsOf (revoked rs d) e = requestsOf rs e := by
  unfold requestsOf revoked
  induction rs with
  | nil => rfl
  | cons r rs ih =>
    by_cases hr : r.device = d
    · have he : ¬ r.device = e := fun he => h (he ▸ hr)
      have hde : ¬ d = e := fun x => h x.symm
      simp [List.filter_cons, hr, hde, ih]
    · simp [List.filter_cons, hr, ih]

theorem approving_a_waiting_device_admits_it (rs : List Request) (d : DeviceId)
    (h : standing rs d = .waiting) :
    ∃ r ∈ requestsOf rs d, r.state = .pending ∧
      (approval rs d).head? = some (r.id, .approve) := by
  have hp : (requestsOf rs d).any isPending = true := by
    cases ha : (requestsOf rs d).any isApproved <;>
      cases hq : (requestsOf rs d).any isPending <;> simp_all [standing]
  unfold approval
  cases hf : (requestsOf rs d).find? isPending with
  | none =>
    rw [List.find?_eq_none] at hf
    obtain ⟨r, hr, hrp⟩ := List.any_eq_true.mp hp
    exact absurd hrp (by simpa using hf r hr)
  | some r =>
    exact ⟨r, List.mem_of_find?_eq_some hf, by simpa [isPending] using List.find?_some hf,
      by simp⟩

theorem approval_denies_every_other_waiting_request (rs : List Request) (d : DeviceId)
    (r q : Request) (hf : (requestsOf rs d).find? isPending = some r)
    (hq : q ∈ requestsOf rs d) (hp : q.state = .pending) (hne : q.id ≠ r.id) :
    (q.id, Decision.reject) ∈ approval rs d := by
  unfold approval
  rw [hf]
  apply List.mem_cons_of_mem
  exact List.mem_map.mpr
    ⟨q, List.mem_filter.mpr ⟨List.mem_filter.mpr ⟨hq, by simp [isPending, hp]⟩,
      by simp [hne]⟩, rfl⟩

end DeviceAccess
