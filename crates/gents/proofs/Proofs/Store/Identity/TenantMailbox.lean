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
     On a custodian-owned `mailbox_items` object (never owned by `filingActor`!),
     explicit designated automated filings bind the native live entity-set relation
     `mailbox_items#designated_recipient -> tenants#mailbox_recipient` (so revoking
     `tenants#mailbox_recipient` immediately denies RAW DefraDB `allowed` AND
     `canReadFiledMailboxItem` with zero caller-chosen boolean flag!), while human
     sessions and sole-owner fallbacks pin direct `mailbox_items#recipient -> .actor`
     (so adding a second owner later never widens read access to prior items!).
-/

namespace Identity.TenantMailbox

open Identity (DID)
open Identity.Household (State Relation Subject)
open Identity.Tenant (TenantId allowed admittedCreate admittedCreateMailboxItem
  MailboxRoutingTarget admittedGrant admittedRevoke admittedDelete tenantActive
  objectTenantActive effectiveAccess resolveOwningTenant AdmittedStep ReachableWithoutDeleting
  no_post_create_mailbox_routing_or_second_receipt_workspace)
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
`boundSessionDocId`, physical `boundSessionIncarnation`, `boundSessionCreator`,
`boundFilingActor`, AND `boundSourceDoc`, with `claimCommitted` required for ALL
branches! Prevents substituting the filing actor or forging an unrelated readable
`sourceDoc` at filing time! -/
structure AuthenticatedLineage where
  lineage : List Hop
  boundAgentDocId : String
  boundSessionDocId : String
  boundSessionIncarnation : Nat
  boundSessionCreator : DID
  boundFilingActor : DID
  boundSourceDoc : Option (String × String)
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

/-- State-derived physical session incarnation store: tracks `acp` alongside
monotonic `sessionIncarnation` / `nextSessionIncarnation` via `createTrackedSession`
and `deleteTrackedSession`, so session incarnation is derived from state
transitions rather than a free caller oracle! -/
structure MailboxStoreState where
  acp : State
  sessionIncarnation : String → Option Nat
  nextSessionIncarnation : Nat

def createTrackedSession (ms : MailboxStoreState) (hostingNodeId : String)
    (creator : DID) (sessionDocId agentDocId : String) : MailboxStoreState :=
  let nextAcp := admittedCreate hostingNodeId ms.acp creator "sessions" sessionDocId "tenant_agents" agentDocId
  let created :=
    !(ms.acp.objects.any (fun o => o.resource == "sessions" && o.id == sessionDocId)) &&
    nextAcp.objects.any (fun o => o.resource == "sessions" && o.id == sessionDocId)
  if created then
    { acp := nextAcp
      sessionIncarnation := fun id =>
        if id == sessionDocId then some ms.nextSessionIncarnation else ms.sessionIncarnation id
      nextSessionIncarnation := ms.nextSessionIncarnation + 1 }
  else ms

def deleteTrackedSession (ms : MailboxStoreState) (hostingNodeId : String)
    (actor : DID) (sessionDocId : String) : MailboxStoreState :=
  let nextAcp := admittedDelete hostingNodeId 6 ms.acp actor "sessions" sessionDocId
  let deleted :=
    ms.acp.objects.any (fun o => o.resource == "sessions" && o.id == sessionDocId) &&
    !(nextAcp.objects.any (fun o => o.resource == "sessions" && o.id == sessionDocId))
  if deleted then
    { ms with
      acp := nextAcp
      sessionIncarnation := fun id =>
        if id == sessionDocId then none else ms.sessionIncarnation id }
  else ms

/-- Phase 2 (Atomic Filing Commit — Custodian-Owned, Native Live Designation,
Mandatory Source-Doc Verification for Automated Triggers, Physical Incarnation
Binding, No Replay!):
1. **Refuses ANY already-existing `itemId`** (no replay resurrection!).
2. Verifies `agentDocId == auth.boundAgentDocId` and `sessionMatchesLineage`.
3. **Mandatory source-document authorization for `.automatedTrigger`:**
   passing `sourceDoc = none` on an `.automatedTrigger` filing is REFUSED!
   When `sourceDoc = some (srcRes, srcId)`, verifies `objectTenantActive` AND
   `effectiveAccess` `"read"` for `filingActor` on `(srcRes, srcId)`!
4. Re-verifies `filingRecipient ... == some resolvedRecipient` in `sFile`.
5. Atomically creates `mailbox_items` `itemId` under `tenantCustodianDid tAg`
   (NEVER `filingActor`!) with its single routing edge via
   `admittedCreateMailboxItem`:
   - For `.automatedTrigger` when an explicit singleton `tenants#mailbox_recipient`
     exists: binds live entity-set `designated_recipient -> .entitySet "tenants"
     tAg "mailbox_recipient"` so revoking `tenants#mailbox_recipient` immediately
     denies RAW DefraDB `allowed`.
   - For sole-owner automated fallback AND human-session filings: pins direct
     `recipient -> .actor resolvedRecipient` so enrolling a second `tenant_owner`
     later NEVER expands access to historical sole-owner items! -/
def admitMailboxFiling (sFile : State) (sessionIncarnation : String → Option Nat)
    (hostingNodeId : String) (filingActor : DID)
    (agentDocId sessionDocId itemId : String)
    (auth : AuthenticatedLineage) (resolvedRecipient : DID)
    (sourceDoc : Option (String × String) := none) : Option State :=
  let alreadyExists := sFile.objects.any (fun o => o.resource == "mailbox_items" && o.id == itemId)
  if alreadyExists || filingActor != auth.boundFilingActor ||
      sourceDoc != auth.boundSourceDoc ||
      agentDocId != auth.boundAgentDocId ||
      !sessionMatchesLineage sFile sessionIncarnation sessionDocId auth then
    none
  else if filingRecipient sFile sessionIncarnation hostingNodeId sessionDocId auth == some resolvedRecipient then
    match agentTenantInAcp sFile agentDocId, resolveOwningTenant 6 sFile "sessions" sessionDocId with
    | some tAg, some tSess =>
        let isAutoTrigger :=
          match verifiedClientSigner auth, lineageRoot auth.lineage with
          | none, .automatedTrigger => true
          | _, _ => false
        let sourceOk := match sourceDoc with
          | none => !isAutoTrigger
          | some (srcRes, srcId) =>
              objectTenantActive sFile hostingNodeId srcRes srcId &&
                effectiveAccess sFile hostingNodeId 6 filingActor (some tAg) srcRes srcId "read"
        if tAg == tSess && tenantActive sFile hostingNodeId tAg && sourceOk then
          let routingTarget : MailboxRoutingTarget :=
            if isAutoTrigger && !(designatedMailboxRecipientsFromAcp sFile tAg).isEmpty then
              .designated
            else
              .direct resolvedRecipient
          let sGranted := admittedCreateMailboxItem hostingNodeId sFile filingActor
            (some tAg) itemId agentDocId routingTarget
          if sGranted.objects.any (fun o => o.resource == "mailbox_items" && o.id == itemId) &&
              allowed 6 sGranted resolvedRecipient "mailbox_items" itemId "read" then
            some sGranted
          else none
        else none
    | _, _ => none
  else none

/-- State-derived filing entry point taking `MailboxStoreState` directly (so
`sessionIncarnation` comes strictly from tracked store transitions). -/
def admitMailboxFilingInStore (ms : MailboxStoreState) (hostingNodeId : String)
    (filingActor : DID) (agentDocId sessionDocId itemId : String)
    (auth : AuthenticatedLineage) (resolvedRecipient : DID)
    (sourceDoc : Option (String × String) := none) : Option MailboxStoreState :=
  (admitMailboxFiling ms.acp ms.sessionIncarnation hostingNodeId filingActor
    agentDocId sessionDocId itemId auth resolvedRecipient sourceDoc).map fun nextAcp =>
    { ms with acp := nextAcp }

/-- Phase 3 (Subsequent Read — Native DefraDB ACP Enforces Routing!):
No caller-supplied boolean flag! Designated automated items use a native
`designated_recipient` entity-set relation into `tenants#mailbox_recipient`
(so removing `tenants#mailbox_recipient` immediately denies RAW DefraDB
`allowed` and `effectiveAccess`), while human-session and sole-owner fallback
items pin direct `recipient -> .actor` (revocable on member removal and never
widened by future owners)! -/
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

/-- **Automated Trigger Must Name Its Source Document
(`automated_trigger_without_source_doc_refused`):**
An `.automatedTrigger` filing cannot omit `sourceDoc` (`none`) to skip
source-document read & active-tenant verification! -/
theorem automated_trigger_without_source_doc_refused
    (sFile : State) (sessionIncarnation : String → Option Nat)
    (hostingNodeId : String) (filingActor : DID)
    (agentDocId sessionDocId itemId : String) (auth : AuthenticatedLineage)
    (resolvedRecipient : DID)
    (hNoClient : verifiedClientSigner auth = none)
    (hAuto : lineageRoot auth.lineage = .automatedTrigger) :
    admitMailboxFiling sFile sessionIncarnation hostingNodeId filingActor
      agentDocId sessionDocId itemId auth resolvedRecipient none = none := by
  unfold admitMailboxFiling
  dsimp only
  split
  · rfl
  · split
    · cases agentTenantInAcp sFile agentDocId <;>
        cases resolveOwningTenant 6 sFile "sessions" sessionDocId <;>
        simp [hNoClient, hAuto]
    · rfl

/-- **Physical Lineage Filing-Actor & Source-Doc Binding
(`automated_trigger_lineage_source_binding`):**
Substituting a different `filingActor ≠ auth.boundFilingActor` OR a different
`sourceDoc ≠ auth.boundSourceDoc` (preventing a caller from swapping in an
unrelated readable doc at filing time!) is ALWAYS refused! -/
theorem automated_trigger_lineage_source_binding
    (sFile : State) (sessionIncarnation : String → Option Nat)
    (hostingNodeId : String) (filingActor : DID)
    (agentDocId sessionDocId itemId : String) (auth : AuthenticatedLineage)
    (resolvedRecipient : DID) (sourceDoc : Option (String × String))
    (hMismatch : filingActor ≠ auth.boundFilingActor ∨ sourceDoc ≠ auth.boundSourceDoc) :
    admitMailboxFiling sFile sessionIncarnation hostingNodeId filingActor
      agentDocId sessionDocId itemId auth resolvedRecipient sourceDoc = none := by
  rcases hMismatch with hAct | hSrc
  · have hBne : (filingActor != auth.boundFilingActor) = true := by simp [bne_iff_ne, hAct]
    simp [admitMailboxFiling, hBne]
  · have hBne : (sourceDoc != auth.boundSourceDoc) = true := by simp [bne_iff_ne, hSrc]
    simp [admitMailboxFiling, hBne]

/-- **General Designated-Recipient Exclusivity (`mailbox_designated_recipient_exclusivity`):**
For ANY custodian-owned `mailbox_items` item whose ONLY access edge is
`designated_recipient := .entitySet "tenants" t "mailbox_recipient"` (enforced
write-once by `linkAllowed`) where `tenants#mailbox_recipient` designates a
single actor `r` (enforced singleton by `linkAllowed`), EVERY non-custodian
actor `actor ≠ r` has RAW DefraDB `allowed 6 s actor "mailbox_items" itemId "read" = false`! -/
theorem mailbox_designated_recipient_exclusivity
    (s : State) (t : TenantId) (itemId : String) (r actor : DID)
    (hNe : actor ≠ r)
    (hItemOwner : ∀ o ∈ s.objects, o.resource = "mailbox_items" → o.id = itemId → o.owner ≠ actor)
    (hTenOwner : ∀ o ∈ s.objects, o.resource = "tenants" → o.id = t → o.owner ≠ actor)
    (hNoRecip : ∀ f ∈ s.relations, f.resource = "mailbox_items" → f.id = itemId → f.relation ≠ "recipient")
    (hDesig : ∀ f ∈ s.relations, f.resource = "mailbox_items" → f.id = itemId →
      f.relation = "designated_recipient" → f.subject = .entitySet "tenants" t "mailbox_recipient")
    (hSingleton : ∀ f ∈ s.relations, f.resource = "tenants" → f.id = t →
      f.relation = "mailbox_recipient" → f.subject = .actor r) :
    allowed 6 s actor "mailbox_items" itemId "read" = false := by
  have hTenMrFalse : Identity.Household.allowedIn Identity.Tenant.tenantPolicy 5 s actor "tenants" t "mailbox_recipient" = false := by
    unfold Identity.Household.allowedIn
    cases hTF : s.objects.find? (fun o => o.resource == "tenants" && o.id == t) with
    | none => rfl
    | some tobj =>
      have hTMem := List.mem_of_find?_eq_some hTF
      have hTEq : tobj.resource = "tenants" ∧ tobj.id = t := by
        simpa [Bool.and_eq_true, beq_iff_eq] using List.find?_some hTF
      have hTOwnNe : (tobj.owner == actor) = false := beq_false_of_ne (hTenOwner tobj hTMem hTEq.1 hTEq.2)
      have hNoPerm : (Identity.Tenant.tenantPolicy.find? (·.name == "tenants")).bind
          (fun r => r.permissions.find? (·.name == "mailbox_recipient")) = none := rfl
      rw [hNoPerm]
      dsimp only
      have hNeOwn : ("mailbox_recipient" == "owner") = false := rfl
      rw [hNeOwn]
      simp only [Bool.false_eq_true, ↓reduceIte, Bool.and_eq_false_iff]
      right
      rw [List.any_eq_false]
      intro f hf
      by_cases hM : f.resource == "tenants" && f.id == t && f.relation == "mailbox_recipient"
      · simp only [Bool.and_eq_true, beq_iff_eq] at hM
        simp only [hM.1.1, hM.1.2, hM.2, beq_self_eq_true, Bool.and_self, Bool.true_and]
        rw [hSingleton f hf hM.1.1 hM.1.2 hM.2]
        simp [beq_false_of_ne (Ne.symm hNe)]
      · simp only [Bool.not_eq_true] at hM; simp [hM]
  unfold allowed Identity.Household.allowedIn
  cases hIF : s.objects.find? (fun o => o.resource == "mailbox_items" && o.id == itemId) with
  | none => rfl
  | some iobj =>
    have hIMem := List.mem_of_find?_eq_some hIF
    have hIEq : iobj.resource = "mailbox_items" ∧ iobj.id = itemId := by
      simpa [Bool.and_eq_true, beq_iff_eq] using List.find?_some hIF
    have hIOwnNe : (iobj.owner == actor) = false := beq_false_of_ne (hItemOwner iobj hIMem hIEq.1 hIEq.2)
    have hDef : (Identity.Tenant.tenantPolicy.find? (·.name == "mailbox_items")).bind
        (fun r => r.permissions.find? (·.name == "read")) =
        some (Identity.Household.permission "read" ["recipient", "designated_recipient"] []) := rfl
    rw [hDef]
    dsimp only [Identity.Household.permission]
    simp only [hIOwnNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
    constructor
    · rw [List.any_eq_false]
      intro f hf
      by_cases hM : f.resource == "mailbox_items" && f.id == itemId && f.relation == "recipient"
      · simp only [Bool.and_eq_true, beq_iff_eq] at hM
        exact absurd hM.2 (hNoRecip f hf hM.1.1 hM.1.2)
      · simp only [Bool.not_eq_true] at hM; simp [hM]
    · rw [List.any_eq_false]
      intro f hf
      by_cases hM : f.resource == "mailbox_items" && f.id == itemId && f.relation == "designated_recipient"
      · simp only [Bool.and_eq_true, beq_iff_eq] at hM
        simp only [hM.1.1, hM.1.2, hM.2, beq_self_eq_true, Bool.and_self, Bool.true_and]
        rw [hDesig f hf hM.1.1 hM.1.2 hM.2]
        simp [hTenMrFalse]
      · simp only [Bool.not_eq_true] at hM; simp [hM]

/-- **General Direct-Recipient Exclusivity (`mailbox_direct_recipient_exclusivity`):**
For ANY custodian-owned `mailbox_items` item filed with a pinned direct
`recipient := .actor r` (human-session filing OR sole-owner fallback, with zero
`designated_recipient` edges), EVERY non-owner actor `actor ≠ r` has RAW DefraDB
`read = false` AND `update = false` — even after additional `tenant_owner`s are
enrolled! -/
theorem mailbox_direct_recipient_exclusivity
    (s : State) (itemId : String) (r actor : DID)
    (hNe : actor ≠ r)
    (hItemOwner : ∀ o ∈ s.objects, o.resource = "mailbox_items" → o.id = itemId → o.owner ≠ actor)
    (hRecipOnly : ∀ f ∈ s.relations, f.resource = "mailbox_items" → f.id = itemId →
      f.relation = "recipient" → f.subject = .actor r)
    (hNoDesig : ∀ f ∈ s.relations, f.resource = "mailbox_items" → f.id = itemId →
      f.relation ≠ "designated_recipient") :
    allowed 6 s actor "mailbox_items" itemId "read" = false ∧
    allowed 6 s actor "mailbox_items" itemId "update" = false := by
  have hPerm : ∀ perm, (perm = "read" ∨ perm = "update") →
      allowed 6 s actor "mailbox_items" itemId perm = false := by
    intro perm hP
    unfold allowed Identity.Household.allowedIn
    cases hIF : s.objects.find? (fun o => o.resource == "mailbox_items" && o.id == itemId) with
    | none => rfl
    | some iobj =>
      have hIMem := List.mem_of_find?_eq_some hIF
      have hIEq : iobj.resource = "mailbox_items" ∧ iobj.id = itemId := by
        simpa [Bool.and_eq_true, beq_iff_eq] using List.find?_some hIF
      have hIOwnNe : (iobj.owner == actor) = false := beq_false_of_ne (hItemOwner iobj hIMem hIEq.1 hIEq.2)
      have hDef : (Identity.Tenant.tenantPolicy.find? (·.name == "mailbox_items")).bind
          (fun r => r.permissions.find? (·.name == perm)) =
          some (Identity.Household.permission perm ["recipient", "designated_recipient"] []) := by
        rcases hP with rfl | rfl <;> rfl
      rw [hDef]
      dsimp only [Identity.Household.permission]
      simp only [hIOwnNe, List.any_cons, List.any_nil, Bool.false_or, Bool.or_false, Bool.or_eq_false_iff]
      constructor
      · rw [List.any_eq_false]
        intro f hf
        by_cases hM : f.resource == "mailbox_items" && f.id == itemId && f.relation == "recipient"
        · simp only [Bool.and_eq_true, beq_iff_eq] at hM
          simp only [hM.1.1, hM.1.2, hM.2, beq_self_eq_true, Bool.and_self, Bool.true_and]
          rw [hRecipOnly f hf hM.1.1 hM.1.2 hM.2]
          simp [beq_false_of_ne (Ne.symm hNe)]
        · simp only [Bool.not_eq_true] at hM; simp [hM]
      · rw [List.any_eq_false]
        intro f hf
        by_cases hM : f.resource == "mailbox_items" && f.id == itemId && f.relation == "designated_recipient"
        · simp only [Bool.and_eq_true, beq_iff_eq] at hM
          exact absurd hM.2 (hNoDesig f hf hM.1.1 hM.1.2)
        · simp only [Bool.not_eq_true] at hM; simp [hM]
  exact ⟨hPerm "read" (Or.inl rfl), hPerm "update" (Or.inr rfl)⟩

/-- **Routing-Binding Preservation & Exclusivity Across All Reachable Steps
(`mailbox_routing_exclusivity_preserved_across_reachable`):**
Once `mailbox_items` `itemId` exists in `s.objects`, across ANY
`ReachableWithoutDeleting hostingNodeId "mailbox_items" itemId s s'` execution:
1. NO `AdmittedStep` (not even by `TenantEngineer` or `tenant_owner`!) can EVER
   replace `itemId`'s native `owner` or add any new `recipient` or
   `designated_recipient` edge to `itemId`!
2. Therefore BOTH `mailbox_direct_recipient_exclusivity` (pinned direct / sole-owner
   items) AND `mailbox_designated_recipient_exclusivity` (singleton designated items)
   remain inductively preserved across ALL reachable states! -/
theorem mailbox_routing_exclusivity_preserved_across_reachable
    {hostingNodeId itemId : String} {s s' : State}
    (hExists : s.objects.any (fun o => o.resource == "mailbox_items" && o.id == itemId) = true)
    (hTrace : ReachableWithoutDeleting hostingNodeId "mailbox_items" itemId s s') :
    (∀ o ∈ s'.objects, o.resource = "mailbox_items" → o.id = itemId → o ∈ s.objects) ∧
    (∀ f ∈ s'.relations, f.resource = "mailbox_items" → f.id = itemId →
      (f.relation = "recipient" ∨ f.relation = "designated_recipient") → f ∈ s.relations) := by
  induction hTrace with
  | refl _ => exact ⟨fun _ h _ _ => h, fun _ h _ _ _ => h⟩
  | @step _ s₁ s₂ s₃ hStep hSurv _ ih =>
    obtain ⟨hObjRest, hRelRest⟩ := ih hSurv
    have hObjStep : ∀ o ∈ s₂.objects, o.resource = "mailbox_items" → o.id = itemId → o ∈ s₁.objects := by
      cases hStep with
      | create _ _ _ res _ _ _ _ _ hNotMb _ _ _ _ _ _ _ _ _ =>
        intro o ho hR _
        rcases List.mem_cons.mp ho with rfl | ho'
        · exact absurd hR hNotMb
        · exact ho'
      | createSourceReceipt _ _ _ _ _ _ _ _ _ _ =>
        intro o ho hR _
        rcases List.mem_cons.mp ho with rfl | ho'
        · simp at hR
        · exact ho'
      | createMailboxItem _ _ _ id' _ _ _ _ _ hFresh _ _ _ _ _ _ =>
        intro o ho hR hI
        rcases List.mem_cons.mp ho with rfl | ho'
        · exfalso
          dsimp only at hI
          rw [hI] at hFresh
          rw [hFresh] at hExists; cases hExists
        · exact ho'
      | createTenant _ _ _ _ _ _ _ _ _ _ =>
        intro o ho hR _
        rcases List.mem_cons.mp ho with rfl | ho'
        · simp at hR
        · exact ho'
      | createSecret _ _ _ _ res _ _ _ hSec _ _ _ _ _ _ _ _ _ _ _ _ =>
        intro o ho hR _
        rcases List.mem_cons.mp ho with rfl | ho'
        · dsimp only at hR; rw [hR] at hSec; simp [Identity.Tenant.isSecretResource] at hSec
        · exact ho'
      | grant _ _ _ _ _ _ _ _ _ => intro _ ho _ _; exact ho
      | revoke _ _ _ _ _ _ => intro _ ho _ _; exact ho
      | delete _ _ _ _ _ => intro _ ho _ _; exact (List.mem_filter.mp ho).1
    have hRelStep : ∀ f ∈ s₂.relations, f.resource = "mailbox_items" → f.id = itemId →
        (f.relation = "recipient" ∨ f.relation = "designated_recipient") → f ∈ s₁.relations := by
      intro f hf hR hI hRel
      by_cases hIn : f ∈ s₁.relations
      · exact hIn
      · exfalso
        have hNoNew := (no_post_create_mailbox_routing_or_second_receipt_workspace hStep).1
          f hf hIn hR hRel
        rw [hI] at hNoNew
        rw [hNoNew] at hExists; cases hExists
    exact ⟨fun o ho hR hI => hObjStep o (hObjRest o ho hR hI) hR hI,
           fun f hf hR hI hRel => hRelStep f (hRelRest f hf hR hI hRel) hR hI hRel⟩

/-- **Staged Trace Without Deleting `(res, id)`:** -/
inductive StagedReachableWithoutDeleting (hostingNodeId res id : String) :
    Identity.TenantEnrollment.StagedWorld → Identity.TenantEnrollment.StagedWorld → Prop where
  | refl (sw : Identity.TenantEnrollment.StagedWorld) :
      StagedReachableWithoutDeleting hostingNodeId res id sw sw
  | step {sw₁ sw₂ sw₃ : Identity.TenantEnrollment.StagedWorld}
      (hStep : Identity.TenantEnrollment.StagedStep hostingNodeId sw₁ sw₂)
      (hSurv : sw₂.joint.acp.objects.any (fun o => o.resource == res && o.id == id) = true)
      (hRest : StagedReachableWithoutDeleting hostingNodeId res id sw₂ sw₃) :
      StagedReachableWithoutDeleting hostingNodeId res id sw₁ sw₃

/-- **Write-Once, Revocable, Never-Replaceable Mailbox Routing Across the FULL
Staged Lifecycle (`mailbox_routing_write_once_never_replaceable_across_staged_reachable`):**
Across ANY `StagedReachableWithoutDeleting` trace (including `admitLive`,
`stageApproval`, `commitApproval`, `stageWithdrawal`, `suspend`, `reactivate`,
`revokeMember` stripping a departed recipient's edge, `revokeRel`, `recoverOwner`,
`purgeSecret`, `cleanup`, and `deleteObj`), a surviving `mailbox_items#itemId`:
1. NEVER acquires any new `Object` entry or replaced native `owner`, AND
2. NEVER acquires any `recipient` or `designated_recipient` edge (in EITHER
   live ACP OR quarantine) outside its original routing edges!
Member removal may permanently retire a recipient's edge, and NO subsequent
staged action can ever replace it with another recipient! -/
theorem mailbox_routing_write_once_never_replaceable_across_staged_reachable
    {hostingNodeId itemId : String}
    {sw sw' : Identity.TenantEnrollment.StagedWorld}
    (hExists : sw.joint.acp.objects.any (fun o => o.resource == "mailbox_items" && o.id == itemId) = true)
    (hTrace : StagedReachableWithoutDeleting hostingNodeId "mailbox_items" itemId sw sw') :
    (∀ o ∈ sw'.joint.acp.objects, o.resource = "mailbox_items" → o.id = itemId → o ∈ sw.joint.acp.objects) ∧
    (∀ f ∈ (Identity.TenantEnrollment.combinedAcp sw').relations,
      f.resource = "mailbox_items" → f.id = itemId →
      (f.relation = "recipient" ∨ f.relation = "designated_recipient") →
      f ∈ (Identity.TenantEnrollment.combinedAcp sw).relations) := by
  induction hTrace with
  | refl _ => exact ⟨fun _ h _ _ => h, fun _ h _ _ _ => h⟩
  | @step sw₁ sw₂ sw₃ hStep hSurv _ ih =>
    obtain ⟨hObjRest, hRelRest⟩ := ih hSurv
    have hStepProps :
        (∀ o ∈ sw₂.joint.acp.objects, o.resource = "mailbox_items" → o.id = itemId → o ∈ sw₁.joint.acp.objects) ∧
        (∀ f ∈ (Identity.TenantEnrollment.combinedAcp sw₂).relations,
          f.resource = "mailbox_items" → f.id = itemId →
          (f.relation = "recipient" ∨ f.relation = "designated_recipient") →
          f ∈ (Identity.TenantEnrollment.combinedAcp sw₁).relations) := by
      cases hStep with
      | admitLive actor acp' hAdm _ _ _ _ =>
        have hSingle := mailbox_routing_exclusivity_preserved_across_reachable hExists
          (.step hAdm hSurv (.refl acp'))
        refine ⟨hSingle.1, ?_⟩
        intro f hf hR hI hRel
        dsimp only [Identity.TenantEnrollment.combinedAcp] at hf ⊢
        rcases List.mem_append.mp hf with hL | hQ
        · exact List.mem_append_left _ (hSingle.2 f hL hR hI hRel)
        · exact List.mem_append_right _ hQ
      | stageApproval approver req member target =>
        have hP := Identity.TenantEnrollment.stageApproval_preserves_joint_and_q
          sw₁ hostingNodeId approver req member target
        unfold Identity.TenantEnrollment.combinedAcp
        rw [hP.1, hP.2]
        exact ⟨fun _ h _ _ => h, fun _ h _ _ _ => h⟩
      | commitApproval req =>
        unfold Identity.TenantEnrollment.commitApprovalGrant
        cases sw₁.pendingApprovals.find? (·.request == req) with
        | none => exact ⟨fun _ h _ _ => h, fun _ h _ _ _ => h⟩
        | some pa =>
          dsimp only
          split
          · exact ⟨fun _ h _ _ => h, fun _ h _ _ _ => h⟩
          · cases pa.target with
            | tenant tId role =>
              have ⟨_, hObj, hRels⟩ := Identity.TenantEnrollment.jointEnrollTenant_acp_step_or_noop
                sw₁.joint hostingNodeId pa.approver pa.request pa.member tId role
              refine ⟨fun o ho _ _ => by dsimp only at ho; rw [hObj] at ho; exact ho, ?_⟩
              intro f hf hR _ _
              dsimp only [Identity.TenantEnrollment.combinedAcp] at hf ⊢
              rcases List.mem_append.mp hf with hL | hQ
              · rcases hRels f hL with hOld | hNew
                · exact List.mem_append_left _ hOld
                · rw [hNew] at hR; simp [Identity.TenantEnrollment.enrollmentAcpRelation] at hR
              · exact List.mem_append_right _ hQ
            | node nId =>
              have ⟨_, hObj, hRels⟩ := Identity.TenantEnrollment.jointEnrollNode_acp_step_or_noop
                sw₁.joint hostingNodeId pa.approver pa.request pa.member nId
              refine ⟨fun o ho _ _ => by dsimp only at ho; rw [hObj] at ho; exact ho, ?_⟩
              intro f hf hR _ _
              dsimp only [Identity.TenantEnrollment.combinedAcp] at hf ⊢
              rcases List.mem_append.mp hf with hL | hQ
              · rcases hRels f hL with hOld | hNew
                · exact List.mem_append_left _ hOld
                · rw [hNew] at hR; simp at hR
              · exact List.mem_append_right _ hQ
      | stageWithdrawal _ _ =>
        unfold Identity.TenantEnrollment.stageWithdrawal
        split
        · exact ⟨fun _ h _ _ => h, fun _ h _ _ _ => h⟩
        · cases Identity.TenantEnrollment.liveReceipt sw₁.joint.enroll _ with
          | some _ => dsimp only; split <;> exact ⟨fun _ h _ _ => h, fun _ h _ _ _ => h⟩
          | none =>
            cases sw₁.pendingApprovals.find? _ with
            | some _ => dsimp only; split <;> exact ⟨fun _ h _ _ => h, fun _ h _ _ _ => h⟩
            | none => exact ⟨fun _ h _ _ => h, fun _ h _ _ _ => h⟩
      | suspend nodeOp t =>
        unfold Identity.TenantEnrollment.suspendTenantStaged
        split
        · rename_i hCond
          simp only [Bool.and_eq_true] at hCond
          refine ⟨?_, ?_⟩
          · intro o ho _ _
            dsimp only [Identity.Tenant.suspendTenantAcpRelations, admittedDelete] at ho
            simp only [hCond.2, ↓reduceIte, List.mem_filter] at ho
            exact ho.1
          · intro f hf _ _ _
            dsimp only [Identity.TenantEnrollment.combinedAcp,
              Identity.Tenant.suspendTenantAcpRelations, admittedDelete] at hf
            simp only [hCond.2, ↓reduceIte, List.mem_append, List.mem_filter] at hf
            rcases hf with hKept | hQ | hOldQ
            · exact List.mem_append_left _ hKept.1.1
            · exact List.mem_append_left _ hQ.1.1
            · exact List.mem_append_right _ hOldQ
        · exact ⟨fun _ h _ _ => h, fun _ h _ _ _ => h⟩
      | reactivate nodeOp t useCust =>
        have hClean := Identity.TenantEnrollment.cleanupWithdrawalFold_sub_live sw₁.joint.enroll
          hostingNodeId (if useCust then some nodeOp else none) sw₁.pendingWithdrawals
          (sw₁.joint.acp, sw₁.quarantinedRelations, [])
        generalize hEqR : Identity.TenantEnrollment.reactivateTenant sw₁ hostingNodeId nodeOp t useCust = swR
        cases useCust <;>
        · unfold Identity.TenantEnrollment.reactivateTenant at hEqR
          simp only [Bool.false_eq_true, ↓reduceIte] at hClean hEqR
          split at hEqR
          · split at hEqR
            · subst hEqR
              dsimp only [Identity.TenantEnrollment.completeWithdrawalCleanup,
                Identity.TenantEnrollment.combinedAcp] at hClean ⊢
              refine ⟨fun o ho _ _ => by rw [hClean.1] at ho; exact ho, ?_⟩
              intro f hf _ _ _
              rcases List.mem_append.mp hf with hL | hQ
              · exact List.mem_append_left _ (hClean.2.1 f hL)
              · exact List.mem_append_right _ (hClean.2.2 f hQ)
            · subst hEqR
              dsimp only [Identity.TenantEnrollment.completeWithdrawalCleanup,
                Identity.TenantEnrollment.combinedAcp] at hClean ⊢
              refine ⟨?_, ?_⟩
              · intro o ho hR _
                rcases List.mem_cons.mp ho with rfl | ho'
                · simp at hR
                · rw [hClean.1] at ho'; exact ho'
              · intro f hf hR _ _
                simp only [List.mem_append, List.mem_cons, List.mem_filter] at hf
                rcases hf with ((hRest | rfl | hLive) | hRemQ)
                · exact List.mem_append_right _ (hClean.2.2 f hRest.1.1)
                · simp at hR
                · exact List.mem_append_left _ (hClean.2.1 f hLive)
                · exact List.mem_append_right _ (hClean.2.2 f hRemQ.1)
          · subst hEqR; exact ⟨fun _ h _ _ => h, fun _ h _ _ _ => h⟩
      | revokeMember _ _ _ =>
        unfold Identity.TenantEnrollment.revokeMemberStaged; dsimp only
        split
        · refine ⟨fun _ h _ _ => h, ?_⟩
          intro f hf _ _ _
          dsimp only [Identity.TenantEnrollment.combinedAcp,
            Identity.Tenant.stripMemberRelationsInTenant] at hf
          rcases List.mem_append.mp hf with hL | hQ
          · exact List.mem_append_left _ (List.mem_filter.mp hL).1
          · exact List.mem_append_right _ (List.mem_filter.mp hQ).1
        · exact ⟨fun _ h _ _ => h, fun _ h _ _ _ => h⟩
      | revokeRel _ _ =>
        unfold Identity.TenantEnrollment.revokeRelationStaged; dsimp only
        split
        · refine ⟨fun _ h _ _ => h, ?_⟩
          intro f hf _ _ _
          dsimp only [Identity.TenantEnrollment.combinedAcp] at hf
          rcases List.mem_append.mp hf with hL | hQ
          · exact List.mem_append_left _ (List.mem_filter.mp hL).1
          · exact List.mem_append_right _ (List.mem_filter.mp hQ).1
        · exact ⟨fun _ h _ _ => h, fun _ h _ _ _ => h⟩
      | recoverOwner _ _ _ =>
        unfold Identity.TenantEnrollment.recoverOrphanedTenantOwnerStaged; dsimp only
        split
        · split
          · refine ⟨fun _ h _ _ => h, ?_⟩
            intro f hf hR _ _
            dsimp only [Identity.TenantEnrollment.combinedAcp] at hf ⊢
            rcases List.mem_append.mp hf with hL | hQ
            · rcases List.mem_cons.mp hL with rfl | hL'
              · simp at hR
              · exact List.mem_append_left _ hL'
            · exact List.mem_append_right _ hQ
          · refine ⟨fun _ h _ _ => h, ?_⟩
            intro f hf hR _ _
            dsimp only [Identity.TenantEnrollment.combinedAcp] at hf ⊢
            rcases List.mem_append.mp hf with hL | hQ
            · exact List.mem_append_left _ hL
            · rcases List.mem_cons.mp hQ with rfl | hQ'
              · simp at hR
              · exact List.mem_append_right _ hQ'
        · exact ⟨fun _ h _ _ => h, fun _ h _ _ _ => h⟩
      | purgeSecret _ _ _ =>
        unfold Identity.TenantEnrollment.purgeSuspendedSecretStaged; dsimp only
        split
        · refine ⟨fun _ h _ _ => (List.mem_filter.mp h).1, ?_⟩
          intro f hf _ _ _
          dsimp only [Identity.TenantEnrollment.combinedAcp] at hf ⊢
          rcases List.mem_append.mp hf with hL | hQ
          · exact List.mem_append_left _ (List.mem_filter.mp hL).1
          · exact List.mem_append_right _ (List.mem_filter.mp hQ).1
        · exact ⟨fun _ h _ _ => h, fun _ h _ _ _ => h⟩
      | cleanup custOp =>
        unfold Identity.TenantEnrollment.completeWithdrawalCleanup; dsimp only
        have hClean := Identity.TenantEnrollment.cleanupWithdrawalFold_sub_live sw₁.joint.enroll
          hostingNodeId custOp sw₁.pendingWithdrawals (sw₁.joint.acp, sw₁.quarantinedRelations, [])
        dsimp only [Identity.TenantEnrollment.combinedAcp]
        refine ⟨fun o ho _ _ => by rw [hClean.1] at ho; exact ho, ?_⟩
        intro f hf _ _ _
        rcases List.mem_append.mp hf with hL | hQ
        · exact List.mem_append_left _ (hClean.2.1 f hL)
        · exact List.mem_append_right _ (hClean.2.2 f hQ)
      | deleteObj _ _ _ =>
        unfold Identity.TenantEnrollment.deleteStagedObject; dsimp only
        split
        · rename_i hCond
          simp only [Bool.and_eq_true] at hCond
          refine ⟨?_, ?_⟩
          · intro o ho _ _
            dsimp only [admittedDelete] at ho
            simp only [hCond.2, ↓reduceIte, List.mem_filter] at ho
            exact ho.1
          · intro f hf _ _ _
            dsimp only [Identity.TenantEnrollment.combinedAcp, admittedDelete] at hf
            simp only [hCond.2, ↓reduceIte, List.mem_append, List.mem_filter] at hf
            rcases hf with hL | hQ
            · exact List.mem_append_left _ hL.1
            · exact List.mem_append_right _ hQ.1
        · exact ⟨fun _ h _ _ => h, fun _ h _ _ _ => h⟩
    exact ⟨fun o ho hR hI => hStepProps.1 o (hObjRest o ho hR hI) hR hI,
           fun f hf hR hI hRel => hStepProps.2 f (hRelRest f hf hR hI hRel) hR hI hRel⟩

/-- **End-to-End Hardened Mailbox Witness:**
1. Key-grinding co-owner `"000-attacker"` fails closed (`none`); designated
   `mailbox_recipient` routes cleanly, AND singleton enforcement blocks adding a
   second `tenants#mailbox_recipient` while one is active.
2. Substituting same-tenant `"sess-spec"`/`"spec-a"`, mismatched `filingActor`,
   mismatched `sourceDoc`, OR running `deleteTrackedSession` + `createTrackedSession`
   (bumping incarnation 1 -> 2) is refused.
3. Automated triggers must pass their bound readable same-tenant `sourceDoc`
   (`none` and foreign `tools-b` are both refused).
4. Sole-owner automated fallback (`mb-sole`) pins direct `recipient -> "user-a"`:
   subsequently enrolling a second owner `"co-owner-a"` NEVER grants `"co-owner-a"`
   read or update on historical `"mb-sole"`.
5. Automated item filed to designated `"member-a"` is custodian-owned with
   immutable routing (`"eng-a"` cannot read, cannot revoke `designated_recipient`,
   and cannot grant itself `recipient`!), while removing `tenants#mailbox_recipient`
   immediately denies RAW DefraDB `allowed = false` and `canReadFiledMailboxItem = false`.
6. Duplicate `admitMailboxFiling` on `"mb-live"` returns `none`. -/
theorem no_key_grinding_and_three_phase_revocation_witness :
    let acp0 := Identity.Tenant.twoTenantWitness
    let inc0 : String → Option Nat := fun id =>
      if id == "sess-a" || id == "sess-b" || id == "sess-spec" then some 1 else none
    let ms0 : MailboxStoreState := ⟨acp0, inc0, 2⟩
    let msDeleted := deleteTrackedSession ms0 "node-1" "user-a" "sess-a"
    let msRecreated := createTrackedSession msDeleted "node-1" "user-a" "sess-a" "eng-a"
    let trigA : AuthenticatedLineage :=
      ⟨[⟨.automatedTrigger, "eng-a"⟩], "eng-a", "sess-a", 1, "user-a", "eng-a", some ("tenant_configuration", "tools-a"), true⟩
    let trigANoSrc : AuthenticatedLineage :=
      ⟨[⟨.automatedTrigger, "eng-a"⟩], "eng-a", "sess-a", 1, "user-a", "eng-a", none, true⟩
    let trigABadSrc : AuthenticatedLineage :=
      ⟨[⟨.automatedTrigger, "eng-a"⟩], "eng-a", "sess-a", 1, "user-a", "eng-a", some ("tenant_configuration", "tools-b"), true⟩
    let trigB : AuthenticatedLineage :=
      ⟨[⟨.automatedTrigger, "eng-b"⟩], "eng-b", "sess-b", 1, "user-b", "eng-b", some ("tenant_configuration", "tools-b"), true⟩
    let acpGrind := admittedGrant "node-1" 6 acp0 "user-a"
      ⟨"tenants", "tenant-a", "tenant_owner", .actor "000-attacker"⟩
    let acpDesignated := admittedGrant "node-1" 6 acpGrind "user-a"
      ⟨"tenants", "tenant-a", "mailbox_recipient", .actor "user-a"⟩
    let acpMemDesig := admittedGrant "node-1" 6 acp0 "user-a"
      ⟨"tenants", "tenant-a", "mailbox_recipient", .actor "member-a"⟩
    let acpTrySecondDesig := admittedGrant "node-1" 6 acpMemDesig "user-a"
      ⟨"tenants", "tenant-a", "mailbox_recipient", .actor "eng-a"⟩
    let acpRevokedOwner := admittedRevoke "node-1" 6 acp0 "user-b"
      ⟨"tenants", "tenant-b", "tenant_owner", .actor "user-b"⟩
    let acpSuspA := admittedDelete "node-1" 6 acp0 "node-admin" "tenant_registrations" "tenant-a"
    filingRecipient acp0 inc0 "node-1" "sess-a" trigA = some "user-a" ∧
    filingRecipient acp0 inc0 "node-1" "sess-spec" trigA = none ∧
    msRecreated.sessionIncarnation "sess-a" = some 2 ∧
    filingRecipient msRecreated.acp msRecreated.sessionIncarnation "node-1" "sess-a" trigA = none ∧
    filingRecipient acpGrind inc0 "node-1" "sess-a" trigA = none ∧
    filingRecipient acpDesignated inc0 "node-1" "sess-a" trigA = some "user-a" ∧
    -- Singleton mailbox_recipient enforcement: second grant while member-a is designated is REFUSED!
    filingRecipient acpTrySecondDesig inc0 "node-1" "sess-a" trigA = some "member-a" ∧
    admitMailboxFiling acp0 inc0 "node-1" "user-a" "eng-a" "sess-a" "mb-badact" trigA "user-a" (some ("tenant_configuration", "tools-a")) = none ∧
    admitMailboxFiling acp0 inc0 "node-1" "eng-a" "spec-a" "sess-a" "mb-sub" trigA "user-a" (some ("tenant_configuration", "tools-a")) = none ∧
    admitMailboxFilingInStore msRecreated "node-1" "eng-a" "eng-a" "sess-a" "mb-rep" trigA "user-a" (some ("tenant_configuration", "tools-a")) = none ∧
    admitMailboxFiling acp0 inc0 "node-1" "eng-a" "eng-a" "sess-a" "mb-nosrc" trigANoSrc "user-a" none = none ∧
    admitMailboxFiling acp0 inc0 "node-1" "eng-a" "eng-a" "sess-a" "mb-badsrc" trigABadSrc "user-a" (some ("tenant_configuration", "tools-b")) = none ∧
    admitMailboxFiling acpRevokedOwner inc0 "node-1" "eng-b" "eng-b" "sess-b" "mb-1" trigB "user-b" (some ("tenant_configuration", "tools-b")) = none ∧
    admitMailboxFiling acpSuspA inc0 "node-1" "eng-a" "eng-a" "sess-a" "mb-2" trigA "user-a" (some ("tenant_configuration", "tools-a")) = none ∧
    -- Sole-owner automated fallback pins direct recipient "user-a": enrolling a 2nd owner NEVER expands access!
    (match admitMailboxFiling acp0 inc0 "node-1" "eng-a" "eng-a" "sess-a" "mb-sole" trigA "user-a" (some ("tenant_configuration", "tools-a")) with
     | some sSole =>
         let sCoOwner := admittedGrant "node-1" 6 sSole "user-a"
           ⟨"tenants", "tenant-a", "tenant_owner", .actor "co-owner-a"⟩
         allowed 6 sCoOwner "user-a" "mailbox_items" "mb-sole" "read" &&
         !allowed 6 sCoOwner "co-owner-a" "mailbox_items" "mb-sole" "read" &&
         !allowed 6 sCoOwner "co-owner-a" "mailbox_items" "mb-sole" "update"
     | none => false) = true ∧
    (match admitMailboxFiling acpMemDesig inc0 "node-1" "eng-a" "eng-a" "sess-a" "mb-live" trigA "member-a" (some ("tenant_configuration", "tools-a")) with
     | some sFiled =>
         let sEngTryRevoke := admittedRevoke "node-1" 6 sFiled "eng-a"
           ⟨"mailbox_items", "mb-live", "designated_recipient", .entitySet "tenants" "tenant-a" "mailbox_recipient"⟩
         let sEngTryHijack := admittedGrant "node-1" 6 sEngTryRevoke "eng-a"
           ⟨"mailbox_items", "mb-live", "recipient", .actor "eng-a"⟩
         let sDesigRemoved := admittedRevoke "node-1" 6 sFiled "user-a"
           ⟨"tenants", "tenant-a", "mailbox_recipient", .actor "member-a"⟩
         let sReplay := admitMailboxFiling sDesigRemoved inc0 "node-1" "eng-a" "eng-a" "sess-a" "mb-live" trigA "member-a" (some ("tenant_configuration", "tools-a"))
         -- Filing actor eng-a cannot read, cannot revoke designated_recipient, and cannot hijack recipient!
         !allowed 6 sFiled "eng-a" "mailbox_items" "mb-live" "read" &&
         !allowed 6 sEngTryHijack "eng-a" "mailbox_items" "mb-live" "read" &&
         allowed 6 sEngTryHijack "member-a" "mailbox_items" "mb-live" "read" &&
         -- Designated member-a can read before revocation, and RAW DefraDB allowed = false after!
         canReadFiledMailboxItem sFiled "node-1" "member-a" "mb-live" &&
         !allowed 6 sDesigRemoved "member-a" "mailbox_items" "mb-live" "read" &&
         !canReadFiledMailboxItem sDesigRemoved "node-1" "member-a" "mb-live" &&
         sReplay.isNone
     | none => false) = true :=
  ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩

end Identity.TenantMailbox
