import Proofs.Store.Identity.Tenant
import Proofs.Store.Identity.TenantEnrollment
import Proofs.Store.Identity.MailboxAccess

/-!
# Multi-Tenant Mailbox Routing (Designated Recipient, Physical Lineage Binding, No Replay Resurrection & 3-Phase Revocation)

Replaces BOTH the single-household `.automatedTrigger => nodeOwner` fallback
AND min-DID owner capture with strict, ACP-authenticated, physically bound
3-phase mailbox routing:

1. **Physical Session & Agent Binding (`AuthenticatedLineage`):**
   `AuthenticatedLineage` binds the exact `boundSessionDocId` and
   `boundAgentDocId` (plus `claimCommitted = true` across ALL branches,
   including `.automatedTrigger`!). Both `filingRecipient` and
   `admitMailboxFiling` verify that `sessionDocId == auth.boundSessionDocId`,
   `agentDocId == auth.boundAgentDocId`, the session's ACP `"parent"` IS
   `.object "tenant_agents" agentDocId`, and on `.automatedTrigger` that
   `resolveAgentDocFromAcp s agentDid == some agentDocId`! Substituting a
   different session or agent in the same tenant is ALWAYS refused!
2. **Explicit Designated Recipient Relation (`tenants#mailbox_recipient`), Zero Key-Grinding Capture:**
   Uses set-invariant `uniqueDid`: if a unique active `tenants#mailbox_recipient`
   holding `tenants#read` exists, delivers to it; else if there is a unique sole
   active `tenants#tenant_owner`, delivers to it; else fails closed (`none`).
3. **3-Phase Revocation Lifecycle & No Duplicate-Filing Resurrection:**
   - Phase 1 (`filingRecipient`): resolves recipient in `sResolve`.
   - Phase 2 (`admitMailboxFiling`): refuses ANY already-existing `itemId`
     (so replaying/re-filing an existing item NEVER restores a previously
     revoked recipient!), re-verifies `filingRecipient` and exact physical
     parent bindings in `sFile`, and only then creates `mailbox_items` and
     grants `mailbox_items#recipient`.
   - Phase 3 (`canReadFiledMailboxItem`): checks `effectiveAccess` directly!
     Because automated filings use the native live entity-set relation
     `mailbox_items#designated_recipient -> tenants#mailbox_recipient` (or
     `tenants#tenant_owner`) on a custodian-owned `mailbox_items` object (never
     owned by `filingActor`!), revoking `tenants#mailbox_recipient` immediately
     denies RAW DefraDB `allowed` AND `canReadFiledMailboxItem` with zero
     caller-chosen boolean flag!
-/

namespace Identity.TenantMailbox

open Identity (DID)
open Identity.Household (State Relation Subject)
open Identity.Tenant (TenantId allowed admittedCreate admittedGrant admittedRevoke
  admittedDelete tenantActive objectTenantActive effectiveAccess resolveOwningTenant)
open Identity.MailboxAccess (Admission Hop LineageRoot lineageRoot continues)

def agentTenantInAcp (s : State) (agentDocId : String) : Option TenantId :=
  match s.relations.find? (fun f =>
      f.resource == "tenant_agents" && f.id == agentDocId && f.relation == "parent" &&
      match f.subject with | .object "tenants" _ => true | _ => false) with
  | some ⟨_, _, _, .object "tenants" t⟩ => some t
  | _ => none

def sessionParentAgentInAcp (s : State) (sessionDocId : String) : Option String :=
  match s.relations.find? (fun f =>
      f.resource == "sessions" && f.id == sessionDocId && f.relation == "parent" &&
      match f.subject with | .object "tenant_agents" _ => true | _ => false) with
  | some ⟨_, _, _, .object "tenant_agents" agId⟩ => some agId
  | _ => none

/-- Set-invariant unique-element extractor: returns `some d` IF AND ONLY IF all
elements of `ds` equal `d` (non-empty); returns `none` for `[]` or ≥2 distinct
elements! Completely invariant to list order and duplicates, with zero
lexicographic key-grinding bias. -/
def uniqueDid : List DID → Option DID
  | [] => none
  | d :: rest => if rest.all (· == d) then some d else none

private lemma uniqueDid_spec {ds : List DID} {u : DID} (h : uniqueDid ds = some u) :
    u ∈ ds ∧ ∀ x ∈ ds, x = u := by
  cases ds with
  | nil => cases h
  | cons d rest =>
    simp only [uniqueDid] at h
    split at h
    · rename_i hAll
      injection h with hEq; subst hEq
      refine ⟨List.mem_cons_self _ _, ?_⟩
      intro x hx
      simp only [List.mem_cons] at hx
      rcases hx with rfl | hx'
      · rfl
      · rw [List.all_eq_true] at hAll
        exact beq_iff_eq.mp (hAll x hx')
    · cases h

private lemma uniqueDid_of_singleton_set {ds : List DID} {u : DID}
    (hMem : u ∈ ds) (hAll : ∀ x ∈ ds, x = u) :
    uniqueDid ds = some u := by
  cases ds with
  | nil => cases hMem
  | cons d rest =>
    have hd : d = u := hAll d (List.mem_cons_self _ _)
    subst hd
    simp only [uniqueDid]
    have hRestAll : rest.all (· == d) = true := by
      rw [List.all_eq_true]
      intro x hx
      exact beq_iff_eq.mpr (hAll x (List.mem_cons_of_mem _ hx))
    simp [hRestAll]

theorem uniqueDid_set_invariant {ds₁ ds₂ : List DID}
    (hSame : ∀ d, d ∈ ds₁ ↔ d ∈ ds₂) :
    uniqueDid ds₁ = uniqueDid ds₂ := by
  cases h₁ : uniqueDid ds₁ with
  | some u =>
    have ⟨hMem₁, hAll₁⟩ := uniqueDid_spec h₁
    have hMem₂ : u ∈ ds₂ := (hSame u).mp hMem₁
    have hAll₂ : ∀ x ∈ ds₂, x = u := fun x hx => hAll₁ x ((hSame x).mpr hx)
    exact (uniqueDid_of_singleton_set hMem₂ hAll₂).symm
  | none =>
    cases h₂ : uniqueDid ds₂ with
    | none => rfl
    | some u =>
      have ⟨hMem₂, hAll₂⟩ := uniqueDid_spec h₂
      have hMem₁ : u ∈ ds₁ := (hSame u).mpr hMem₂
      have hAll₁ : ∀ x ∈ ds₁, x = u := fun x hx => hAll₂ x ((hSame x).mp hx)
      have hSome := uniqueDid_of_singleton_set hMem₁ hAll₁
      rw [h₁] at hSome; cases hSome

def resolveAgentDocFromAcp (s : State) (agentDid : DID) : Option String :=
  uniqueDid (s.relations.filterMap fun f =>
    if f.resource == "tenant_agents" && f.relation == "executor" && f.subject == .actor agentDid then
      if s.objects.any (fun o => o.resource == "tenant_agents" && o.id == f.id) then
        match agentTenantInAcp s f.id with
        | some t => if allowed 5 s agentDid "tenants" t "read" then some f.id else none
        | none => none
      else none
    else none)

def designatedMailboxRecipientsFromAcp (s : State) (t : TenantId) : List DID :=
  if s.objects.any (fun o => o.resource == "tenants" && o.id == t) then
    s.relations.filterMap fun f =>
      if f.resource == "tenants" && f.id == t && f.relation == "mailbox_recipient" then
        match f.subject with
        | .actor recip =>
            if allowed 5 s recip "tenants" t "read" then some recip else none
        | _ => none
      else none
  else []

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

def resolveMailboxRecipientFromAcp (s : State) (t : TenantId) : Option DID :=
  let designated := designatedMailboxRecipientsFromAcp s t
  if designated.isEmpty then
    uniqueDid (activeTenantOwnersFromAcp s t)
  else
    uniqueDid designated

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

theorem designated_recipient_invariant_under_relation_set (s₁ s₂ : State) (t : TenantId)
    (hObjs : s₁.objects = s₂.objects)
    (hRels : ∀ r, r ∈ s₁.relations ↔ r ∈ s₂.relations) :
    resolveMailboxRecipientFromAcp s₁ t = resolveMailboxRecipientFromAcp s₂ t := by
  have hSameDesig : ∀ d, d ∈ designatedMailboxRecipientsFromAcp s₁ t ↔
      d ∈ designatedMailboxRecipientsFromAcp s₂ t := by
    intro d
    unfold designatedMailboxRecipientsFromAcp
    rw [hObjs]
    split
    · simp only [List.mem_filterMap]
      have hAllowEq : ∀ recip, allowed 5 s₁ recip "tenants" t "read" =
          allowed 5 s₂ recip "tenants" t "read" := fun recip =>
        allowedIn_set_invariant Identity.Tenant.tenantPolicy 5 s₁ s₂ hObjs hRels
          recip "tenants" t "read"
      constructor
      · rintro ⟨f, hfMem, hfEq⟩; exact ⟨f, (hRels f).mp hfMem, by simpa [hAllowEq] using hfEq⟩
      · rintro ⟨f, hfMem, hfEq⟩; exact ⟨f, (hRels f).mpr hfMem, by simpa [hAllowEq] using hfEq⟩
    · rfl
  have hSameOwners : ∀ d, d ∈ activeTenantOwnersFromAcp s₁ t ↔
      d ∈ activeTenantOwnersFromAcp s₂ t := by
    intro d
    unfold activeTenantOwnersFromAcp
    rw [hObjs]
    split
    · simp only [List.mem_filterMap]
      have hAllowEq : ∀ owner, allowed 5 s₁ owner "tenants" t "tenant_owner" =
          allowed 5 s₂ owner "tenants" t "tenant_owner" := fun owner =>
        allowedIn_set_invariant Identity.Tenant.tenantPolicy 5 s₁ s₂ hObjs hRels
          owner "tenants" t "tenant_owner"
      constructor
      · rintro ⟨f, hfMem, hfEq⟩; exact ⟨f, (hRels f).mp hfMem, by simpa [hAllowEq] using hfEq⟩
      · rintro ⟨f, hfMem, hfEq⟩; exact ⟨f, (hRels f).mpr hfMem, by simpa [hAllowEq] using hfEq⟩
    · rfl
  have hEmptyEq : (designatedMailboxRecipientsFromAcp s₁ t).isEmpty =
      (designatedMailboxRecipientsFromAcp s₂ t).isEmpty := by
    cases h1 : designatedMailboxRecipientsFromAcp s₁ t with
    | nil =>
      cases h2 : designatedMailboxRecipientsFromAcp s₂ t with
      | nil => rfl
      | cons x _ =>
        have hx := (hSameDesig x).mpr (by rw [h2]; exact List.mem_cons_self _ _)
        rw [h1] at hx; cases hx
    | cons x _ =>
      cases h2 : designatedMailboxRecipientsFromAcp s₂ t with
      | nil =>
        have hx := (hSameDesig x).mp (by rw [h1]; exact List.mem_cons_self _ _)
        rw [h2] at hx; cases hx
      | cons _ _ => rfl
  unfold resolveMailboxRecipientFromAcp
  dsimp only
  rw [hEmptyEq]
  split
  · exact uniqueDid_set_invariant hSameOwners
  · exact uniqueDid_set_invariant hSameDesig

/-- Authenticated request lineage physically bound to its exact `boundAgentDocId`,
`boundSessionDocId`, physical `boundSessionIncarnation`, AND `boundSessionCreator`,
with `claimCommitted` required for ALL branches! -/
structure AuthenticatedLineage where
  lineage : List Hop
  boundAgentDocId : String
  boundSessionDocId : String
  boundSessionIncarnation : Nat
  boundSessionCreator : DID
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

/-- Verify that `sessionDocId` matches the exact physical session incarnation
AND authenticated creator recorded when the claim was committed (so deleting and
recreating a session with the same ID NEVER reuses a stale lineage!). -/
def sessionMatchesLineage (s : State) (sessionIncarnation : String → Option Nat)
    (sessionDocId : String) (auth : AuthenticatedLineage) : Bool :=
  auth.claimCommitted &&
    sessionDocId == auth.boundSessionDocId &&
    sessionIncarnation sessionDocId == some auth.boundSessionIncarnation &&
    sessionParentAgentInAcp s sessionDocId == some auth.boundAgentDocId &&
    s.relations.any (fun f =>
      f.resource == "sessions" && f.id == sessionDocId &&
      f.relation == "creator" && f.subject == .actor auth.boundSessionCreator)

/-- Phase 1 (Resolution): Physically bound multi-tenant mailbox recipient
resolution across ALL branches:
- Enforces `sessionMatchesLineage` (exact `claimCommitted`, `boundSessionDocId`,
  `boundSessionIncarnation`, `boundAgentDocId`, AND `boundSessionCreator` —
  closing BOTH same-tenant substitution AND physical session replacement!).
- On `.automatedTrigger`: verifies `resolveAgentDocFromAcp s agentDid == some
  auth.boundAgentDocId`, verifies active tenant, and resolves via
  `resolveMailboxRecipientFromAcp` (designated recipient or sole owner). -/
def filingRecipient (s : State) (sessionIncarnation : String → Option Nat)
    (hostingNodeId : String) (sessionDocId : String)
    (auth : AuthenticatedLineage) : Option DID :=
  if !sessionMatchesLineage s sessionIncarnation sessionDocId auth then
    none
  else
    match verifiedClientSigner auth, lineageRoot auth.lineage with
    | some signer, _ =>
        match resolveOwningTenant 6 s "sessions" sessionDocId with
        | some t =>
            if tenantActive s hostingNodeId t &&
                allowed 5 s signer "tenants" t "read" &&
                allowed 5 s signer "sessions" sessionDocId "read" then
              some signer
            else none
        | none => none
    | none, .automatedTrigger =>
        match triggerRootAgent auth.lineage with
        | none => none
        | some agentDid =>
            if resolveAgentDocFromAcp s agentDid != some auth.boundAgentDocId then none
            else
              match agentTenantInAcp s auth.boundAgentDocId,
                    resolveOwningTenant 6 s "sessions" sessionDocId with
              | some t, some sessT =>
                  if t == sessT && tenantActive s hostingNodeId t then
                    resolveMailboxRecipientFromAcp s t
                  else none
              | _, _ => none
    | none, .signed signer =>
        if continues auth.lineage then
          match resolveOwningTenant 6 s "sessions" sessionDocId with
          | some t =>
              if tenantActive s hostingNodeId t &&
                  allowed 5 s signer "tenants" t "read" &&
                  allowed 5 s signer "sessions" sessionDocId "read" then
                some signer
              else none
          | none => none
        else none
    | none, .other => none

/-- Phase 2 (Atomic Filing Commit — Custodian-Owned, Native Live Designation,
Source-Doc Verification, Physical Incarnation Binding, No Replay!):
1. **Refuses ANY already-existing `itemId`** (no replay resurrection!).
2. Verifies `agentDocId == auth.boundAgentDocId` and `sessionMatchesLineage`.
3. If `sourceDoc = some (srcRes, srcId)` is provided (automated trigger firing
   from a source document), verifies `effectiveAccess` `"read"` for `filingActor`
   on `(srcRes, srcId)` AND `objectTenantActive` on the source document's tenant!
4. Re-verifies `filingRecipient ... == some resolvedRecipient` in `sFile`.
5. Creates `mailbox_items` `itemId` under `tenantCustodianDid tAg` (NEVER
   `filingActor`!) via `admittedCreate`.
6. Grants:
   - For `.automatedTrigger`: native live entity-set `designated_recipient`
     (`.entitySet "tenants" tAg "mailbox_recipient"` if designated, else
     `.entitySet "tenants" tAg "tenant_owner"`) so revoking
     `tenants#mailbox_recipient` IMMEDIATELY revokes RAW DefraDB `allowed`!
   - For human-session filings: `recipient -> .actor resolvedRecipient`. -/
def admitMailboxFiling (sFile : State) (sessionIncarnation : String → Option Nat)
    (hostingNodeId : String) (filingActor : DID)
    (agentDocId sessionDocId itemId : String)
    (auth : AuthenticatedLineage) (resolvedRecipient : DID)
    (sourceDoc : Option (String × String) := none) : Option State :=
  let alreadyExists := sFile.objects.any (fun o => o.resource == "mailbox_items" && o.id == itemId)
  if alreadyExists || agentDocId != auth.boundAgentDocId ||
      !sessionMatchesLineage sFile sessionIncarnation sessionDocId auth then
    none
  else if filingRecipient sFile sessionIncarnation hostingNodeId sessionDocId auth == some resolvedRecipient then
    match agentTenantInAcp sFile agentDocId, resolveOwningTenant 6 sFile "sessions" sessionDocId with
    | some tAg, some tSess =>
        let sourceOk := match sourceDoc with
          | none => true
          | some (srcRes, srcId) =>
              objectTenantActive sFile hostingNodeId srcRes srcId &&
                effectiveAccess sFile hostingNodeId 6 filingActor (some tAg) srcRes srcId "read"
        if tAg == tSess && tenantActive sFile hostingNodeId tAg && sourceOk then
          let sCreated := admittedCreate hostingNodeId sFile filingActor
            "mailbox_items" itemId "tenant_agents" agentDocId
          if sCreated.objects.any (fun o => o.resource == "mailbox_items" && o.id == itemId) then
            let grantRel : Relation :=
              match verifiedClientSigner auth, lineageRoot auth.lineage with
              | none, .automatedTrigger =>
                  let desigRel :=
                    if !(designatedMailboxRecipientsFromAcp sFile tAg).isEmpty then "mailbox_recipient"
                    else "tenant_owner"
                  ⟨"mailbox_items", itemId, "designated_recipient", .entitySet "tenants" tAg desigRel⟩
              | _, _ =>
                  ⟨"mailbox_items", itemId, "recipient", .actor resolvedRecipient⟩
            let sGranted := admittedGrant hostingNodeId 6 sCreated filingActor grantRel
            if allowed 6 sGranted resolvedRecipient "mailbox_items" itemId "read" then
              some sGranted
            else none
          else none
        else none
    | _, _ => none
  else none

/-- Phase 3 (Subsequent Read — Native DefraDB ACP Enforces Live Designation!):
No caller-supplied boolean flag! Because automated items use a native
`designated_recipient` entity-set relation into `tenants#mailbox_recipient` /
`tenants#tenant_owner`, removing `tenants#mailbox_recipient` immediately denies
RAW DefraDB `allowed` AND `effectiveAccess`! -/
def canReadFiledMailboxItem (sRead : State) (hostingNodeId : String)
    (actor : DID) (itemId : String) : Bool :=
  match resolveOwningTenant 6 sRead "mailbox_items" itemId with
  | some t =>
      effectiveAccess sRead hostingNodeId 6 actor (some t) "mailbox_items" itemId "read"
  | none => false

/-- **No Replay Resurrection (`duplicate_filing_never_restores_revoked_recipient`):** -/
theorem duplicate_filing_never_restores_revoked_recipient
    (sFile : State) (sessionIncarnation : String → Option Nat)
    (hostingNodeId : String) (filingActor : DID)
    (agentDocId sessionDocId itemId : String) (auth : AuthenticatedLineage)
    (resolvedRecipient : DID) (sourceDoc : Option (String × String))
    (hExists : sFile.objects.any (fun o => o.resource == "mailbox_items" && o.id == itemId) = true) :
    admitMailboxFiling sFile sessionIncarnation hostingNodeId filingActor
      agentDocId sessionDocId itemId auth resolvedRecipient sourceDoc = none := by
  simp [admitMailboxFiling, hExists]

/-- **Physical Session/Agent Substitution OR Session Replacement Refused
(`substituting_different_session_or_agent_refused`):**
Substituting a different `sessionDocId`, different `agentDocId`, OR a replaced
session with a different physical incarnation (`sessionIncarnation sessionDocId ≠
some auth.boundSessionIncarnation`) is ALWAYS refused! -/
theorem substituting_different_session_or_agent_refused
    (s : State) (sessionIncarnation : String → Option Nat)
    (hostingNodeId : String) (filingActor : DID)
    (agentDocId sessionDocId itemId : String) (auth : AuthenticatedLineage)
    (resolvedRecipient : DID) (sourceDoc : Option (String × String))
    (hMismatch : sessionDocId ≠ auth.boundSessionDocId ∨
      agentDocId ≠ auth.boundAgentDocId ∨
      sessionIncarnation sessionDocId ≠ some auth.boundSessionIncarnation) :
    admitMailboxFiling s sessionIncarnation hostingNodeId filingActor
      agentDocId sessionDocId itemId auth resolvedRecipient sourceDoc = none := by
  rcases hMismatch with hSess | hAg | hInc
  · have hF : sessionMatchesLineage s sessionIncarnation sessionDocId auth = false := by
      simp [sessionMatchesLineage, beq_false_of_ne hSess]
    simp [admitMailboxFiling, hF]
  · have hBne : (agentDocId != auth.boundAgentDocId) = true := by simp [bne_iff_ne, hAg]
    simp [admitMailboxFiling, hBne]
  · have hF : sessionMatchesLineage s sessionIncarnation sessionDocId auth = false := by
      simp [sessionMatchesLineage, beq_false_of_ne hInc]
    simp [admitMailboxFiling, hF]

/-- **Phase 1 -> Phase 2 Revocation Safety
(`revocation_between_resolution_and_filing_aborts_delivery`):** -/
theorem revocation_between_resolution_and_filing_aborts_delivery
    (sFile : State) (sessionIncarnation : String → Option Nat)
    (hostingNodeId : String) (filingActor : DID)
    (agentDocId sessionDocId itemId : String) (auth : AuthenticatedLineage)
    (resolvedRecipient : DID) (sourceDoc : Option (String × String))
    (hChanged : filingRecipient sFile sessionIncarnation hostingNodeId sessionDocId auth ≠ some resolvedRecipient) :
    admitMailboxFiling sFile sessionIncarnation hostingNodeId filingActor
      agentDocId sessionDocId itemId auth resolvedRecipient sourceDoc = none := by
  have hNe : (filingRecipient sFile sessionIncarnation hostingNodeId sessionDocId auth == some resolvedRecipient) = false :=
    beq_false_of_ne hChanged
  unfold admitMailboxFiling
  dsimp only
  split
  · rfl
  · simp [hNe]

/-- **Phase 2 -> Phase 3 Suspension & Membership Revocation Safety
(`revocation_or_suspension_after_filing_blocks_read`):** -/
theorem revocation_or_suspension_after_filing_blocks_read
    (sRead : State) (hostingNodeId : String) (actor : DID) (itemId : String) (t : TenantId)
    (hOwn : resolveOwningTenant 6 sRead "mailbox_items" itemId = some t)
    (hStopped : tenantActive sRead hostingNodeId t = false ∨
      allowed 6 sRead actor "tenants" t "read" = false) :
    canReadFiledMailboxItem sRead hostingNodeId actor itemId = false := by
  rcases hStopped with hSusp | hRev
  · simp [canReadFiledMailboxItem, hOwn, effectiveAccess, Identity.Tenant.actorTenantActive, hSusp]
  · simp [canReadFiledMailboxItem, hOwn, effectiveAccess, Identity.Tenant.actorTenantActive, hRev]

/-- **End-to-End Hardened Mailbox Witness (Closes Codex H11, H12 & Opus M7):**
1. Key-grinding co-owner `"000-attacker"` fails closed (`none`); designated
   `mailbox_recipient` routes cleanly.
2. Substituting same-tenant `"sess-spec"`/`"spec-a"` OR deleting & recreating
   `"sess-a"` with a new physical incarnation (`2`) is REFUSED!
3. Filing with an unreadable foreign `sourceDoc` (`tools-b`) is REFUSED!
4. Automated item filed to designated `"member-a"` is custodian-owned (`"eng-a"`
   has RAW `allowed = false` on `"mb-live"`!), AND removing
   `tenants#mailbox_recipient` from still-enrolled `"member-a"` IMMEDIATELY
   denies **RAW DefraDB `allowed 6 = false`** AND `canReadFiledMailboxItem = false`!
5. Duplicate `admitMailboxFiling` on `"mb-live"` returns `none`! -/
theorem no_key_grinding_and_three_phase_revocation_witness :
    let acp0 := Identity.Tenant.twoTenantWitness
    let inc0 : String → Option Nat := fun id =>
      if id == "sess-a" || id == "sess-b" || id == "sess-spec" then some 1 else none
    let incReplaced : String → Option Nat := fun id =>
      if id == "sess-a" then some 2 else inc0 id
    let trigA : AuthenticatedLineage := ⟨[⟨.automatedTrigger, "eng-a"⟩], "eng-a", "sess-a", 1, "user-a", true⟩
    let trigB : AuthenticatedLineage := ⟨[⟨.automatedTrigger, "eng-b"⟩], "eng-b", "sess-b", 1, "user-b", true⟩
    let acpGrind := admittedGrant "node-1" 6 acp0 "user-a"
      ⟨"tenants", "tenant-a", "tenant_owner", .actor "000-attacker"⟩
    let acpDesignated := admittedGrant "node-1" 6 acpGrind "user-a"
      ⟨"tenants", "tenant-a", "mailbox_recipient", .actor "user-a"⟩
    let acpMemDesig := admittedGrant "node-1" 6 acp0 "user-a"
      ⟨"tenants", "tenant-a", "mailbox_recipient", .actor "member-a"⟩
    let acpRevokedOwner := admittedRevoke "node-1" 6 acp0 "user-b"
      ⟨"tenants", "tenant-b", "tenant_owner", .actor "user-b"⟩
    let acpSuspA := admittedDelete "node-1" 6 acp0 "node-admin" "tenant_registrations" "tenant-a"
    filingRecipient acp0 inc0 "node-1" "sess-a" trigA = some "user-a" ∧
    filingRecipient acp0 inc0 "node-1" "sess-spec" trigA = none ∧
    filingRecipient acp0 incReplaced "node-1" "sess-a" trigA = none ∧
    filingRecipient acpGrind inc0 "node-1" "sess-a" trigA = none ∧
    filingRecipient acpDesignated inc0 "node-1" "sess-a" trigA = some "user-a" ∧
    admitMailboxFiling acp0 inc0 "node-1" "eng-a" "spec-a" "sess-a" "mb-sub" trigA "user-a" = none ∧
    admitMailboxFiling acp0 incReplaced "node-1" "eng-a" "eng-a" "sess-a" "mb-rep" trigA "user-a" = none ∧
    admitMailboxFiling acp0 inc0 "node-1" "eng-a" "eng-a" "sess-a" "mb-badsrc" trigA "user-a" (some ("tenant_configuration", "tools-b")) = none ∧
    admitMailboxFiling acpRevokedOwner inc0 "node-1" "eng-b" "eng-b" "sess-b" "mb-1" trigB "user-b" = none ∧
    admitMailboxFiling acpSuspA inc0 "node-1" "eng-a" "eng-a" "sess-a" "mb-2" trigA "user-a" = none ∧
    (match admitMailboxFiling acpMemDesig inc0 "node-1" "eng-a" "eng-a" "sess-a" "mb-live" trigA "member-a" (some ("tenant_configuration", "tools-a")) with
     | some sFiled =>
         let sDesigRemoved := admittedRevoke "node-1" 6 sFiled "user-a"
           ⟨"tenants", "tenant-a", "mailbox_recipient", .actor "member-a"⟩
         let sReplay := admitMailboxFiling sDesigRemoved inc0 "node-1" "eng-a" "eng-a" "sess-a" "mb-live" trigA "member-a"
         -- Filing actor eng-a is NOT owner & cannot read member-a's mailbox item!
         !allowed 6 sFiled "eng-a" "mailbox_items" "mb-live" "read" &&
         -- Designated member-a can read before revocation, and RAW DefraDB allowed = false after!
         canReadFiledMailboxItem sFiled "node-1" "member-a" "mb-live" &&
         !allowed 6 sDesigRemoved "member-a" "mailbox_items" "mb-live" "read" &&
         !canReadFiledMailboxItem sDesigRemoved "node-1" "member-a" "mb-live" &&
         sReplay.isNone
     | none => false) = true :=
  ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩

end Identity.TenantMailbox
