import Proofs.Store.Identity.Tenant
import Proofs.Store.Identity.TenantEnrollment
import Proofs.Store.Identity.MailboxAccess

/-!
# Multi-Tenant Mailbox Routing (Order-Invariant Co-Owner Selection & Verified DID Binding)

Replaces the single-household `.automatedTrigger => nodeOwner` fallback in
`Identity.MailboxAccess.filingRecipient` with strict, ACP-authenticated,
order-invariant tenant-scoped recipient resolution:

1. **ACP-Verified Agent Document Binding (`resolveAgentDocFromAcp`):**
   Derives the trigger agent's physical `tenant_agents` document ID directly
   from live `tenant_agents#executor` relations in ACP (failing closed if
   unbound or ambiguous) before looking up `agentTenantInAcp s agentDocId`.
2. **Order-Invariant Canonical Co-Owner Resolution (`resolveTenantOwnerFromAcp`):**
   Collects ALL active `tenants#tenant_owner` DIDs for tenant `t`, removes
   duplicates, and selects the lexicographically minimum DID (`minDidOption`).
   Proven in `canonical_owner_invariant_under_relation_set`: two ACP states
   with the same objects and the exact same set of relation tuples ALWAYS
   select the exact same mailbox recipient — regranting an existing owner never
   changes the recipient!
3. **Uniform Tenant-Suspension Gate Across ALL Filing Branches:**
   - `.automatedTrigger`: derives tenant `t` from ACP (`resolveAgentDocFromAcp`
     -> `agentTenantInAcp`), checks `tenantActive s hostingNodeId t`, and
     resolves `resolveTenantOwnerFromAcp s t` (zero fallback to `nodeOwner` or
     sibling tenants).
   - `.clientSigned` and `.signed`: derive tenant `t` from the filing session's
     ACP parent chain (`resolveOwningTenant 6 s "sessions" sessionDocId`),
     require `tenantActive s hostingNodeId t` AND `allowed 5 s signer "tenants" t "read"`.
   Deleting `tenant_registrations` immediately yields `none` across ALL branches!
-/

namespace Identity.TenantMailbox

open Identity (DID)
open Identity.Household (State Relation Subject)
open Identity.Tenant (TenantId allowed admittedRevoke admittedDelete tenantActive resolveOwningTenant)
open Identity.MailboxAccess (Admission Hop LineageRoot lineageRoot continues)

/-- Derive the tenant `t` owning physical agent document `agentDocId` from its
verified immutable ACP `parent` relationship in `s`. -/
def agentTenantInAcp (s : State) (agentDocId : String) : Option TenantId :=
  match s.relations.find? (fun f =>
      f.resource == "tenant_agents" && f.id == agentDocId && f.relation == "parent" &&
      match f.subject with | .object "tenants" _ => true | _ => false) with
  | some ⟨_, _, _, .object "tenants" t⟩ => some t
  | _ => none

/-- Derive the unique live `tenant_agents` document ID whose ACP `executor`
relation names `agentDid` AND whose governing tenant admits `agentDid`
(`tenants#read`, preventing a foreign tenant from claiming `agentDid` as an
executor on its own agent document to DoS or hijack mailbox delivery). -/
def resolveAgentDocFromAcp (s : State) (agentDid : DID) : Option String :=
  let docs := (s.relations.filterMap fun f =>
    if f.resource == "tenant_agents" && f.relation == "executor" && f.subject == .actor agentDid then
      if s.objects.any (fun o => o.resource == "tenant_agents" && o.id == f.id) then
        match agentTenantInAcp s f.id with
        | some t => if allowed 5 s agentDid "tenants" t "read" then some f.id else none
        | none => none
      else none
    else none).eraseDups
  match docs with
  | [docId] => some docId
  | _ => none

/-- Decidable total lexicographic order on `List Nat` (used to give an
order- and duplicate-invariant canonical minimum over `DID = String`). -/
def lexLe : List Nat → List Nat → Bool
  | [], _ => true
  | _ :: _, [] => false
  | x :: xs, y :: ys =>
      if x < y then true else if x == y then lexLe xs ys else false

private lemma lexLe_refl (xs : List Nat) : lexLe xs xs = true := by
  induction xs with
  | nil => rfl
  | cons x rest ih => simp [lexLe, ih]

private lemma lexLe_total (xs ys : List Nat) : lexLe xs ys = true ∨ lexLe ys xs = true := by
  induction xs generalizing ys with
  | nil => exact Or.inl rfl
  | cons x xs ih =>
    cases ys with
    | nil => exact Or.inr rfl
    | cons y ys =>
      simp only [lexLe]
      by_cases hlt : x < y
      · simp [hlt]
      · by_cases heq : x = y
        · subst heq; simp [ih ys]
        · have hgt : y < x := by omega
          simp [hgt]

private lemma lexLe_trans (xs ys zs : List Nat)
    (h1 : lexLe xs ys = true) (h2 : lexLe ys zs = true) :
    lexLe xs zs = true := by
  induction xs generalizing ys zs with
  | nil => rfl
  | cons x xs ih =>
    cases ys with
    | nil => cases h1
    | cons y ys =>
      cases zs with
      | nil => cases h2
      | cons z zs =>
        simp only [lexLe] at h1 h2 ⊢
        by_cases hxy : x < y
        · by_cases hyz : y < z
          · have hxz : x < z := by omega
            simp [hxz]
          · simp only [hyz, ↓reduceIte] at h2
            split at h2
            · rename_i heq; simp only [beq_iff_eq] at heq
              have hxz : x < z := by omega
              simp [hxz]
            · cases h2
        · simp only [hxy, ↓reduceIte] at h1
          split at h1
          · rename_i heq; simp only [beq_iff_eq] at heq; subst heq
            by_cases hxz : x < z
            · simp [hxz]
            · simp only [hxz, ↓reduceIte] at h2 ⊢
              split at h2
              · rename_i hEq2; simp only [hEq2, ↓reduceIte]
                exact ih ys zs h1 h2
              · cases h2
          · cases h1

private lemma lexLe_antisymm (xs ys : List Nat)
    (h1 : lexLe xs ys = true) (h2 : lexLe ys xs = true) : xs = ys := by
  induction xs generalizing ys with
  | nil =>
    cases ys with
    | nil => rfl
    | cons _ _ => cases h2
  | cons x xs ih =>
    cases ys with
    | nil => cases h1
    | cons y ys =>
      simp only [lexLe] at h1 h2
      by_cases hxy : x < y
      · have hyx : ¬ y < x := by omega
        have hne : (y == x) = false := beq_false_of_ne (by omega)
        simp [hyx, hne] at h2
      · simp only [hxy, ↓reduceIte] at h1
        split at h1
        · rename_i heq; simp only [beq_iff_eq] at heq; subst heq
          simp only [lt_irrefl, ↓reduceIte, beq_self_eq_true] at h2
          exact congrArg (x :: ·) (ih ys h1 h2)
        · cases h1

def didKey (d : DID) : List Nat := d.data.map Char.toNat

private lemma didKey_injective {a b : DID} (h : didKey a = didKey b) : a = b := by
  have hData : a.data = b.data := by
    unfold didKey at h
    have hInj : Function.Injective Char.toNat := fun c₁ c₂ hc => by
      apply Char.eq_of_val_eq
      exact UInt32.eq_of_toBitVec_eq (BitVec.eq_of_toNat_eq (by simpa [Char.toNat] using hc))
    exact List.map_injective_iff.mpr hInj h
  exact String.ext hData

def didLe (a b : DID) : Bool := lexLe (didKey a) (didKey b)

/-- Deterministic minimum over a list of DIDs under total lexicographic order
(completely invariant to list order and duplicate entries!). -/
def minDid (a b : DID) : DID := if didLe a b then a else b

def minDidOption : List DID → Option DID
  | [] => none
  | d :: rest =>
      match minDidOption rest with
      | none => some d
      | some m => some (minDid d m)

private lemma minDid_le_left (a b : DID) : didLe (minDid a b) a = true := by
  unfold minDid
  split
  · exact lexLe_refl _
  · rename_i h
    rcases lexLe_total (didKey a) (didKey b) with h1 | h2
    · exact absurd h1 h
    · exact h2

private lemma minDid_le_right (a b : DID) : didLe (minDid a b) b = true := by
  unfold minDid
  split
  · rename_i h; exact h
  · exact lexLe_refl _

private lemma minDidOption_mem {ds : List DID} {m : DID} (h : minDidOption ds = some m) :
    m ∈ ds := by
  induction ds generalizing m with
  | nil => cases h
  | cons d rest ih =>
    simp only [minDidOption] at h
    cases hR : minDidOption rest with
    | none =>
      rw [hR] at h; injection h with hEq; subst hEq; exact List.mem_cons_self _ _
    | some r =>
      rw [hR] at h; injection h with hEq; subst hEq
      unfold minDid
      split
      · exact List.mem_cons_self _ _
      · exact List.mem_cons_of_mem _ (ih hR)

private lemma minDidOption_none_iff {ds : List DID} :
    minDidOption ds = none ↔ ds = [] := by
  cases ds with
  | nil => simp [minDidOption]
  | cons d rest =>
    simp only [minDidOption]
    cases minDidOption rest <;> simp

private lemma minDidOption_le_all {ds : List DID} {m : DID} (h : minDidOption ds = some m) :
    ∀ x ∈ ds, didLe m x = true := by
  induction ds generalizing m with
  | nil => cases h
  | cons d rest ih =>
    simp only [minDidOption] at h
    cases hR : minDidOption rest with
    | none =>
      have hNil : rest = [] := minDidOption_none_iff.mp hR
      subst hNil
      rw [hR] at h; injection h with hEq; subst hEq
      intro x hx
      simp only [List.mem_singleton] at hx
      subst hx; exact lexLe_refl _
    | some r =>
      rw [hR] at h; injection h with hEq; subst hEq
      intro x hx
      simp only [List.mem_cons] at hx
      rcases hx with rfl | hx'
      · exact minDid_le_left x r
      · exact lexLe_trans _ _ _ (minDid_le_right d r) (ih hR x hx')

/-- **Set-Equivalence Invariance of `minDidOption`:** Any two lists containing
the exact same set of DIDs (regardless of order or duplicates!) produce the
exact same `minDidOption`! -/
theorem minDidOption_set_invariant {ds₁ ds₂ : List DID}
    (hSame : ∀ d, d ∈ ds₁ ↔ d ∈ ds₂) :
    minDidOption ds₁ = minDidOption ds₂ := by
  cases h₁ : minDidOption ds₁ with
  | none =>
    have hNil₁ := minDidOption_none_iff.mp h₁
    have hNil₂ : ds₂ = [] := by
      cases ds₂ with
      | nil => rfl
      | cons x xs =>
        have hx := (hSame x).mpr (List.mem_cons_self _ _)
        rw [hNil₁] at hx; cases hx
    rw [hNil₂]; rfl
  | some m₁ =>
    have hm₁In₂ : m₁ ∈ ds₂ := (hSame m₁).mp (minDidOption_mem h₁)
    cases h₂ : minDidOption ds₂ with
    | none =>
      have hNil₂ := minDidOption_none_iff.mp h₂
      rw [hNil₂] at hm₁In₂; cases hm₁In₂
    | some m₂ =>
      have hm₂In₁ : m₂ ∈ ds₁ := (hSame m₂).mpr (minDidOption_mem h₂)
      have hLe₁ : didLe m₁ m₂ = true := minDidOption_le_all h₁ m₂ hm₂In₁
      have hLe₂ : didLe m₂ m₁ = true := minDidOption_le_all h₂ m₁ hm₁In₂
      exact congrArg some (didKey_injective (lexLe_antisymm _ _ hLe₁ hLe₂))

/-- All active `tenants#tenant_owner` actor DIDs for tenant `t` in ACP state `s`. -/
def activeTenantOwnersFromAcp (s : State) (t : TenantId) : List DID :=
  if s.objects.any (fun o => o.resource == "tenants" && o.id == t) then
    s.relations.filterMap fun f =>
      if f.resource == "tenants" && f.id == t && f.relation == "tenant_owner" then
        match f.subject with
        | .actor owner =>
            if allowed 5 s owner "tenants" t "tenant_owner" then some owner else none
        | _ => none
      else none
  else []

/-- Order-invariant canonical active `tenants#tenant_owner` for tenant `t`.
Returns `none` if the tenant has no active `tenant_owner` tuple, or the
lexicographically minimum active `tenant_owner` DID across all co-owners. -/
def resolveTenantOwnerFromAcp (s : State) (t : TenantId) : Option DID :=
  minDidOption (activeTenantOwnersFromAcp s t)

private lemma allowedIn_set_invariant (defs : List Identity.Household.ResourceDefinition)
    (fuel : Nat) (s₁ s₂ : State)
    (hObjs : s₁.objects = s₂.objects)
    (hRels : ∀ r, r ∈ s₁.relations ↔ r ∈ s₂.relations)
    (actor res id perm : String) :
    Identity.Household.allowedIn defs fuel s₁ actor res id perm =
      Identity.Household.allowedIn defs fuel s₂ actor res id perm := by
  cases h₁ : Identity.Household.allowedIn defs fuel s₁ actor res id perm with
  | true =>
    exact (Identity.Household.allowedIn_mono defs fuel s₁ s₂ hObjs
      (fun r hr => (hRels r).mp hr) actor res id perm h₁).symm
  | false =>
    cases h₂ : Identity.Household.allowedIn defs fuel s₂ actor res id perm with
    | false => rfl
    | true =>
      have hBack := Identity.Household.allowedIn_mono defs fuel s₂ s₁ hObjs.symm
        (fun r hr => (hRels r).mpr hr) actor res id perm h₂
      rw [h₁] at hBack; cases hBack

/-- **Order- and Duplicate-Invariance Theorem (`canonical_owner_invariant_under_relation_set`):**
For ANY two ACP states `s₁, s₂` with the same objects and the same set of
relation tuples (regardless of list order or duplicate re-grants!),
`resolveTenantOwnerFromAcp s₁ t = resolveTenantOwnerFromAcp s₂ t`! -/
theorem canonical_owner_invariant_under_relation_set (s₁ s₂ : State) (t : TenantId)
    (hObjs : s₁.objects = s₂.objects)
    (hRels : ∀ r, r ∈ s₁.relations ↔ r ∈ s₂.relations) :
    resolveTenantOwnerFromAcp s₁ t = resolveTenantOwnerFromAcp s₂ t := by
  unfold resolveTenantOwnerFromAcp
  apply minDidOption_set_invariant
  intro d
  unfold activeTenantOwnersFromAcp
  rw [hObjs]
  split
  · simp only [List.mem_filterMap]
    constructor
    · rintro ⟨f, hfMem, hfEq⟩
      refine ⟨f, (hRels f).mp hfMem, ?_⟩
      have hAllowEq : ∀ owner, allowed 5 s₁ owner "tenants" t "tenant_owner" =
          allowed 5 s₂ owner "tenants" t "tenant_owner" := fun owner =>
        allowedIn_set_invariant Identity.Tenant.tenantPolicy 5 s₁ s₂ hObjs hRels
          owner "tenants" t "tenant_owner"
      simpa [hAllowEq] using hfEq
    · rintro ⟨f, hfMem, hfEq⟩
      refine ⟨f, (hRels f).mpr hfMem, ?_⟩
      have hAllowEq : ∀ owner, allowed 5 s₁ owner "tenants" t "tenant_owner" =
          allowed 5 s₂ owner "tenants" t "tenant_owner" := fun owner =>
        allowedIn_set_invariant Identity.Tenant.tenantPolicy 5 s₁ s₂ hObjs hRels
          owner "tenants" t "tenant_owner"
      simpa [hAllowEq] using hfEq
  · rfl

structure AuthenticatedLineage where
  lineage : List Hop
  claimCommitted : Bool
  deriving DecidableEq, Repr

def triggerRootAgent : List Hop → Option DID
  | [] => none
  | ⟨.localControl, _⟩ :: parents => triggerRootAgent parents
  | ⟨.automatedTrigger, agent⟩ :: _ => some agent
  | ⟨.client, _⟩ :: _ => none
  | ⟨.other, _⟩ :: _ => none

def verifiedClientSigner (auth : AuthenticatedLineage) : Option DID :=
  match auth.lineage with
  | ⟨.client, signer⟩ :: _ => if auth.claimCommitted then some signer else none
  | _ => none

/-- Multi-tenant mailbox filing recipient decision:
- `.clientSigned` / `.signed` branches derive the session's owning tenant `t`
  from ACP (`resolveOwningTenant 6 s "sessions" sessionDocId`), require
  `tenantActive s hostingNodeId t = true`, AND verify `signer` holds
  `tenants#read` on `t`.
- `.automatedTrigger` branch derives the trigger agent's physical document from
  ACP (`resolveAgentDocFromAcp`), derives its tenant `t` (`agentTenantInAcp`),
  requires `tenantActive s hostingNodeId t = true`, and selects the
  order-invariant canonical `resolveTenantOwnerFromAcp s t`.
A suspended tenant yields `none` on EVERY branch! -/
def filingRecipient (s : State) (hostingNodeId : String) (sessionDocId : String)
    (auth : AuthenticatedLineage) : Option DID :=
  match verifiedClientSigner auth, lineageRoot auth.lineage with
  | some signer, _ =>
      match resolveOwningTenant 6 s "sessions" sessionDocId with
      | some t =>
          if tenantActive s hostingNodeId t && allowed 5 s signer "tenants" t "read" then
            some signer
          else none
      | none => none
  | none, .automatedTrigger =>
      match triggerRootAgent auth.lineage with
      | none => none
      | some agentDid =>
          match resolveAgentDocFromAcp s agentDid with
          | none => none
          | some agentDocId =>
              match agentTenantInAcp s agentDocId, resolveOwningTenant 6 s "sessions" sessionDocId with
              | some t, some sessT =>
                  if t == sessT && tenantActive s hostingNodeId t then
                    resolveTenantOwnerFromAcp s t
                  else none
              | _, _ => none
  | none, .signed signer =>
      if continues auth.lineage then
        match resolveOwningTenant 6 s "sessions" sessionDocId with
        | some t =>
            if tenantActive s hostingNodeId t && allowed 5 s signer "tenants" t "read" then
              some signer
            else none
        | none => none
      else none
  | none, .other => none

private lemma verifiedClientSigner_none_of_automated (auth : AuthenticatedLineage)
    (hAuto : lineageRoot auth.lineage = .automatedTrigger) :
    verifiedClientSigner auth = none := by
  cases hL : auth.lineage with
  | nil => simp [verifiedClientSigner, hL]
  | cons hd tl =>
    rcases hd with ⟨adm, sig⟩
    cases adm with
    | client => simp [hL, lineageRoot] at hAuto
    | automatedTrigger => simp [verifiedClientSigner, hL]
    | localControl => simp [verifiedClientSigner, hL]
    | other => simp [verifiedClientSigner, hL]

/-- **Theorem (`filing_recipient_always_requires_active_tenant_in_all_branches`):**
For ANY lineage (`.clientSigned`, `.signed`, OR `.automatedTrigger`), if
`filingRecipient` returns `some recipient`, then the governing tenant is active
on `hostingNodeId` AND `recipient` belongs to that tenant! -/
theorem filing_recipient_always_requires_active_tenant_in_all_branches
    (s : State) (hostingNodeId : String) (sessionDocId : String)
    (auth : AuthenticatedLineage) (recipient : DID)
    (hDeliv : filingRecipient s hostingNodeId sessionDocId auth = some recipient) :
    ∃ t : TenantId,
      tenantActive s hostingNodeId t = true ∧
      (allowed 5 s recipient "tenants" t "read" = true ∨
       allowed 5 s recipient "tenants" t "tenant_owner" = true) := by
  unfold filingRecipient at hDeliv
  cases hClient : verifiedClientSigner auth with
  | some signer =>
    simp only [hClient] at hDeliv
    cases hTen : resolveOwningTenant 6 s "sessions" sessionDocId with
    | none => simp [hTen] at hDeliv
    | some t =>
      simp only [hTen] at hDeliv
      split at hDeliv
      · rename_i hCond
        simp only [Bool.and_eq_true] at hCond
        injection hDeliv with hEq; subst hEq
        exact ⟨t, hCond.1, Or.inl hCond.2⟩
      · cases hDeliv
  | none =>
    simp only [hClient] at hDeliv
    cases hRoot : lineageRoot auth.lineage with
    | other => simp [hRoot] at hDeliv
    | signed signer =>
      simp only [hRoot] at hDeliv
      split at hDeliv
      · cases hTen : resolveOwningTenant 6 s "sessions" sessionDocId with
        | none => simp [hTen] at hDeliv
        | some t =>
          simp only [hTen] at hDeliv
          split at hDeliv
          · rename_i hCond
            simp only [Bool.and_eq_true] at hCond
            injection hDeliv with hEq; subst hEq
            exact ⟨t, hCond.1, Or.inl hCond.2⟩
          · cases hDeliv
      · cases hDeliv
    | automatedTrigger =>
      simp only [hRoot] at hDeliv
      cases hAg : triggerRootAgent auth.lineage with
      | none => simp [hAg] at hDeliv
      | some agentDid =>
        simp only [hAg] at hDeliv
        cases hDoc : resolveAgentDocFromAcp s agentDid with
        | none => simp [hDoc] at hDeliv
        | some agentDocId =>
          simp only [hDoc] at hDeliv
          cases hTen : agentTenantInAcp s agentDocId with
          | none => simp [hTen] at hDeliv
          | some t =>
            simp only [hTen] at hDeliv
            cases hSess : resolveOwningTenant 6 s "sessions" sessionDocId with
            | none => simp [hSess] at hDeliv
            | some sessT =>
              simp only [hSess] at hDeliv
              split at hDeliv
              · rename_i hCond
                simp only [Bool.and_eq_true] at hCond
                have hMem := minDidOption_mem hDeliv
                unfold activeTenantOwnersFromAcp at hMem
                split at hMem
                · rw [List.mem_filterMap] at hMem
                  rcases hMem with ⟨f, _, hfEq⟩
                  split at hfEq
                  · cases hSubj : f.subject with
                    | actor owner =>
                      simp only [hSubj] at hfEq
                      split at hfEq
                      · rename_i hAllow
                        injection hfEq with hEq; subst hEq
                        exact ⟨t, hCond.2, Or.inr hAllow⟩
                      · cases hfEq
                    | wildcard | object _ _ | entitySet _ _ _ =>
                      rw [hSubj] at hfEq; cases hfEq
                  · cases hfEq
                · cases hMem
              · cases hDeliv

/-- **Theorem (`automated_trigger_delivers_only_to_trigger_agents_tenant_owner`):**
Whenever an automated trigger files a mailbox item for `some recipient`, there
exist a verified trigger agent DID, its ACP-authenticated `tenant_agents`
document ID, and its active ACP parent tenant `t` matching the filing session's
owning tenant (`resolveOwningTenant 6 s "sessions" sessionDocId = some t`) such
that `recipient` holds `tenants#tenant_owner` on `t` in `s`. -/
theorem automated_trigger_delivers_only_to_trigger_agents_tenant_owner
    (s : State) (hostingNodeId : String) (sessionDocId : String)
    (auth : AuthenticatedLineage) (recipient : DID)
    (hAuto : lineageRoot auth.lineage = .automatedTrigger)
    (hDeliv : filingRecipient s hostingNodeId sessionDocId auth = some recipient) :
    ∃ (agentDid : DID) (agentDocId : String) (t : TenantId),
      triggerRootAgent auth.lineage = some agentDid ∧
      resolveAgentDocFromAcp s agentDid = some agentDocId ∧
      agentTenantInAcp s agentDocId = some t ∧
      resolveOwningTenant 6 s "sessions" sessionDocId = some t ∧
      tenantActive s hostingNodeId t = true ∧
      allowed 5 s recipient "tenants" t "tenant_owner" = true := by
  have hNoClient := verifiedClientSigner_none_of_automated auth hAuto
  simp only [filingRecipient, hNoClient, hAuto] at hDeliv
  cases hAg : triggerRootAgent auth.lineage with
  | none => simp [hAg] at hDeliv
  | some agentDid =>
    simp only [hAg] at hDeliv
    cases hDoc : resolveAgentDocFromAcp s agentDid with
    | none => simp [hDoc] at hDeliv
    | some agentDocId =>
      simp only [hDoc] at hDeliv
      cases hTen : agentTenantInAcp s agentDocId with
      | none => simp [hTen] at hDeliv
      | some t =>
        simp only [hTen] at hDeliv
        cases hSess : resolveOwningTenant 6 s "sessions" sessionDocId with
        | none => simp [hSess] at hDeliv
        | some sessT =>
          simp only [hSess] at hDeliv
          split at hDeliv
          · rename_i hCond
            simp only [Bool.and_eq_true, beq_iff_eq] at hCond
            rcases hCond with ⟨hEqT, hActive⟩
            subst hEqT
            have hMem := minDidOption_mem hDeliv
            unfold activeTenantOwnersFromAcp at hMem
            split at hMem
            · rw [List.mem_filterMap] at hMem
              rcases hMem with ⟨f, _, hfEq⟩
              split at hfEq
              · cases hSubj : f.subject with
                | actor owner =>
                  simp only [hSubj] at hfEq
                  split at hfEq
                  · rename_i hAllow
                    injection hfEq with hEq
                    subst hEq
                    exact ⟨agentDid, agentDocId, t, rfl, hDoc, hTen, rfl, hActive, hAllow⟩
                  · cases hfEq
                | wildcard | object _ _ | entitySet _ _ _ =>
                  rw [hSubj] at hfEq; cases hfEq
              · cases hfEq
            · cases hMem
          · cases hDeliv

theorem missing_or_revoked_tenant_owner_yields_none
    (s : State) (hostingNodeId : String) (sessionDocId : String)
    (auth : AuthenticatedLineage)
    (hAuto : lineageRoot auth.lineage = .automatedTrigger) :
    (∀ agentDid, triggerRootAgent auth.lineage = some agentDid →
      resolveAgentDocFromAcp s agentDid = none →
      filingRecipient s hostingNodeId sessionDocId auth = none) ∧
    (∀ agentDid agentDocId, triggerRootAgent auth.lineage = some agentDid →
      resolveAgentDocFromAcp s agentDid = some agentDocId →
      agentTenantInAcp s agentDocId = none →
      filingRecipient s hostingNodeId sessionDocId auth = none) ∧
    (∀ agentDid agentDocId t, triggerRootAgent auth.lineage = some agentDid →
      resolveAgentDocFromAcp s agentDid = some agentDocId →
      agentTenantInAcp s agentDocId = some t →
      (resolveOwningTenant 6 s "sessions" sessionDocId ≠ some t ∨
       tenantActive s hostingNodeId t = false ∨
       resolveTenantOwnerFromAcp s t = none) →
      filingRecipient s hostingNodeId sessionDocId auth = none) := by
  have hNoClient := verifiedClientSigner_none_of_automated auth hAuto
  refine ⟨?_, ?_, ?_⟩
  · intro agentDid hAg hNoDoc
    simp [filingRecipient, hNoClient, hAuto, hAg, hNoDoc]
  · intro agentDid agentDocId hAg hDoc hNoT
    simp [filingRecipient, hNoClient, hAuto, hAg, hDoc, hNoT]
  · intro agentDid agentDocId t hAg hDoc hT hStop
    rcases hStop with hSessNe | hSusp | hNoOwn
    · simp only [filingRecipient, hNoClient, hAuto, hAg, hDoc, hT]
      cases hSess : resolveOwningTenant 6 s "sessions" sessionDocId with
      | none => rfl
      | some sessT =>
        have hNe : t ≠ sessT := fun hEq => hSessNe (by rw [hSess, hEq])
        have hNeB : (t == sessT) = false := beq_false_of_ne hNe
        simp [hNeB]
    · simp only [filingRecipient, hNoClient, hAuto, hAg, hDoc, hT]
      cases resolveOwningTenant 6 s "sessions" sessionDocId <;> simp [hSusp]
    · simp only [filingRecipient, hNoClient, hAuto, hAg, hDoc, hT]
      cases resolveOwningTenant 6 s "sessions" sessionDocId <;> simp [hNoOwn]

theorem automated_trigger_never_leaks_to_foreign_or_node_owner
    (s : State) (hostingNodeId : String) (sessionDocId : String)
    (auth : AuthenticatedLineage)
    (agentDid : DID) (agentDocId : String) (t : TenantId) (other : DID)
    (hAuto : lineageRoot auth.lineage = .automatedTrigger)
    (hAg : triggerRootAgent auth.lineage = some agentDid)
    (hDoc : resolveAgentDocFromAcp s agentDid = some agentDocId)
    (hT : agentTenantInAcp s agentDocId = some t)
    (hNotOwner : allowed 5 s other "tenants" t "tenant_owner" = false) :
    filingRecipient s hostingNodeId sessionDocId auth ≠ some other := by
  intro hEq
  have ⟨ag', doc', t', hAg', hDoc', hT', _, _, hAllow⟩ :=
    automated_trigger_delivers_only_to_trigger_agents_tenant_owner s hostingNodeId sessionDocId auth other hAuto hEq
  rw [hAg] at hAg'; injection hAg' with hAgEq; subst hAgEq
  rw [hDoc] at hDoc'; injection hDoc' with hDocEq; subst hDocEq
  rw [hT] at hT'; injection hT' with hTEq; subst hTEq
  rw [hNotOwner] at hAllow; cases hAllow

/-- Revocation + registration-suspension + cross-tenant session & foreign
executor rejection witness across ALL branches (`.automatedTrigger`,
`.clientSigned`, `.signed`). -/
theorem revoking_tenant_owner_relation_in_acp_yields_none :
    let acp0 := Identity.Tenant.twoTenantWitness
    let acpRevoked := admittedRevoke "node-1" 6 acp0 "user-b"
      ⟨"tenants", "tenant-b", "tenant_owner", .actor "user-b"⟩
    let acpSuspA := admittedDelete "node-1" 6 acp0 "node-admin" "tenant_registrations" "tenant-a"
    let acpForeignExec : State :=
      { acp0 with relations := ⟨"tenant_agents", "eng-b", "executor", .actor "eng-a"⟩ :: acp0.relations }
    let trigB : AuthenticatedLineage := ⟨[⟨.automatedTrigger, "eng-b"⟩], false⟩
    let contB : AuthenticatedLineage := ⟨[⟨.localControl, "eng-b"⟩, ⟨.automatedTrigger, "eng-b"⟩], false⟩
    let trigA : AuthenticatedLineage := ⟨[⟨.automatedTrigger, "eng-a"⟩], false⟩
    let clientA : AuthenticatedLineage := ⟨[⟨.client, "user-a"⟩], true⟩
    let signedA : AuthenticatedLineage := ⟨[⟨.localControl, "eng-a"⟩, ⟨.client, "user-a"⟩], false⟩
    filingRecipient acp0 "node-1" "sess-b" trigB = some "user-b" ∧
    filingRecipient acp0 "node-1" "sess-b" contB = some "user-b" ∧
    filingRecipient acp0 "node-1" "sess-a" trigA = some "user-a" ∧
    filingRecipient acp0 "node-1" "sess-a" clientA = some "user-a" ∧
    filingRecipient acp0 "node-1" "sess-a" signedA = some "user-a" ∧
    filingRecipient acp0 "node-1" "sess-b" clientA = none ∧
    filingRecipient acp0 "node-1" "sess-a" trigB = none ∧
    filingRecipient acpSuspA "node-1" "sess-a" trigB = none ∧
    filingRecipient acpForeignExec "node-1" "sess-a" trigA = some "user-a" ∧
    filingRecipient acpRevoked "node-1" "sess-b" trigB = none ∧
    filingRecipient acpRevoked "node-1" "sess-b" contB = none ∧
    filingRecipient acpRevoked "node-1" "sess-a" trigA = some "user-a" ∧
    filingRecipient acpSuspA "node-1" "sess-a" trigA = none ∧
    filingRecipient acpSuspA "node-1" "sess-a" clientA = none ∧
    filingRecipient acpSuspA "node-1" "sess-a" signedA = none ∧
    filingRecipient acpSuspA "node-1" "sess-b" trigB = some "user-b" := by
  decide

end Identity.TenantMailbox
