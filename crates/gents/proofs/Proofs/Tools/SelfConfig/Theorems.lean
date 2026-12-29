import Proofs.Tools.SelfConfig.Apply

namespace SelfConfig

theorem applyEntry_protected (t : Target) (doc : Doc) (e : PatchEntry)
    (k : FieldKey) (hk : k ∉ writableFields t) :
    applyEntry t doc e k = doc k := by
  unfold applyEntry
  by_cases hw : e.key ∈ writableFields t
  · rw [if_pos hw]
    by_cases hke : k = e.key
    · exact absurd (hke ▸ hw) hk
    · simp [hke]
  · rw [if_neg hw]

theorem applyPatch_protected (t : Target) (doc : Doc) (p : Patch)
    (k : FieldKey) (hk : k ∉ writableFields t) :
    applyPatch t doc p k = doc k := by
  induction p generalizing doc with
  | nil => rfl
  | cons e rest ih =>
      show applyPatch t (applyEntry t doc e) rest k = doc k
      rw [ih (applyEntry t doc e)]
      exact applyEntry_protected t doc e k hk

theorem identity_immutable (t : Target) (doc : Doc) (p : Patch)
    (k : FieldKey) (hk : k ∈ protectedFields t) :
    applyPatch t doc p k = doc k := by
  apply applyPatch_protected
  have hmem := List.mem_filter.mp hk
  exact of_decide_eq_true hmem.2

theorem containment (t : Target) (doc : Doc) (p : Patch) (k : FieldKey)
    (h : applyPatch t doc p k ≠ doc k) :
    k ∈ writableFields t ∧ p.any (fun e => e.key == k) = true := by
  induction p generalizing doc with
  | nil => exact absurd rfl h
  | cons e rest ih =>
      have hcons : applyPatch t doc (e :: rest) k
          = applyPatch t (applyEntry t doc e) rest k := rfl
      by_cases he : applyEntry t doc e k = doc k
      · have hrest : applyPatch t (applyEntry t doc e) rest k
            ≠ applyEntry t doc e k := by
          rw [he]
          rw [hcons] at h
          exact h
        obtain ⟨hw, hp⟩ := ih (applyEntry t doc e) hrest
        refine ⟨hw, ?_⟩
        simp [List.any_cons, hp]
      · unfold applyEntry at he
        by_cases hw : e.key ∈ writableFields t
        · rw [if_pos hw] at he
          by_cases hke : k = e.key
          · subst hke
            refine ⟨hw, ?_⟩
            simp [List.any_cons]
          · simp [hke] at he
        · rw [if_neg hw] at he
          exact absurd rfl he

theorem step_accepts_wholesale (validate guard : Doc → Bool) (t : Target)
    (stored : Doc) (p : Patch) (merged : Doc)
    (h : step validate guard t stored p = some merged) :
    merged = applyPatch t stored p := by
  unfold step at h
  by_cases ha : admissible t p = true
  · rw [if_pos ha] at h
    by_cases hv : (validate (applyPatch t stored p)
        && guard (applyPatch t stored p)) = true
    · rw [if_pos hv] at h
      exact (Option.some.inj h).symm
    · rw [if_neg hv] at h
      exact Option.noConfusion h
  · rw [if_neg ha] at h
    exact Option.noConfusion h

theorem step_accept_validates (validate guard : Doc → Bool) (t : Target)
    (stored : Doc) (p : Patch) (merged : Doc)
    (h : step validate guard t stored p = some merged) :
    validate merged = true ∧ guard merged = true := by
  have hm := step_accepts_wholesale validate guard t stored p merged h
  unfold step at h
  by_cases ha : admissible t p = true
  · rw [if_pos ha] at h
    by_cases hv : (validate (applyPatch t stored p)
        && guard (applyPatch t stored p)) = true
    · rw [hm]
      simpa using hv
    · rw [if_neg hv] at h
      exact Option.noConfusion h
  · rw [if_neg ha] at h
    exact Option.noConfusion h

theorem step_inadmissible_rejects (validate guard : Doc → Bool) (t : Target)
    (stored : Doc) (p : Patch) (h : admissible t p = false) :
    step validate guard t stored p = none := by
  unfold step
  have hna : ¬(admissible t p = true) := by simp [h]
  rw [if_neg hna]

theorem runStep_reject_frame (validate guard : Doc → Bool) (t : Target)
    (s : Store) (p : Patch)
    (h : (runStep validate guard t s p).2 = false) :
    (runStep validate guard t s p).1 = s := by
  cases hstep : step validate guard t (s t) p with
  | none => simp [runStep, hstep]
  | some merged => simp [runStep, hstep] at h

theorem runStep_accept_frame (validate guard : Doc → Bool) (t : Target)
    (s : Store) (p : Patch) (t' : Target) (ht : t' ≠ t) :
    (runStep validate guard t s p).1 t' = s t' := by
  cases hstep : step validate guard t (s t) p with
  | none => simp [runStep, hstep]
  | some merged => simp [runStep, hstep, ht]

theorem runStep_accept_target (validate guard : Doc → Bool) (t : Target)
    (s : Store) (p : Patch)
    (h : (runStep validate guard t s p).2 = true) :
    (runStep validate guard t s p).1 t = applyPatch t (s t) p := by
  cases hstep : step validate guard t (s t) p with
  | none => simp [runStep, hstep] at h
  | some merged =>
      have hm := step_accepts_wholesale validate guard t (s t) p merged hstep
      simp [runStep, hstep, hm]

theorem no_lockout_recoverable (decode : Doc → Option Control) (validate : Doc → Bool)
    (s : Store) (p : Patch)
    (h : (runStep validate (keepsControl decode (s .tools)) .tools s p).2 = true) :
    ∃ old new, decode (s .tools) = some old ∧
      decode ((runStep validate (keepsControl decode (s .tools)) .tools s p).1 .tools)
        = some new ∧
      new.selfConfig = true ∧ (old.agents = true → new.agents = true) ∧
      (old.noLockout = true → new.noLockout = true) ∧
      (old.toolsAuthority = true → new.toolsAuthority = true) := by
  cases hstep : step validate (keepsControl decode (s .tools)) .tools (s .tools) p with
  | none => simp [runStep, hstep] at h
  | some merged =>
      have hg := (step_accept_validates validate (keepsControl decode (s .tools)) .tools
        (s .tools) p merged hstep).2
      have hpost :
          (runStep validate (keepsControl decode (s .tools)) .tools s p).1 .tools = merged := by
        simp [runStep, hstep]
      rw [hpost]
      unfold keepsControl at hg
      cases ho : decode (s .tools) with
      | none => simp [ho] at hg
      | some old =>
        cases hn : decode merged with
        | none => simp [ho, hn] at hg
        | some new =>
          rw [ho, hn] at hg
          simp only [retained, Bool.and_eq_true, Bool.or_eq_true, Bool.not_eq_true'] at hg
          obtain ⟨⟨⟨hself, hagents⟩, hguard⟩, htools⟩ := hg
          refine ⟨old, new, rfl, rfl, hself, ?_, ?_, ?_⟩
          · intro ha; cases hagents <;> simp_all
          · intro ha; cases hguard <;> simp_all
          · intro ha; cases htools <;> simp_all

theorem self_config_disable_refused (decode : Doc → Option Control)
    (stored candidate : Doc) (old new : Control)
    (ho : decode stored = some old) (hn : decode candidate = some new)
    (hoff : new.selfConfig = false) :
    keepsControl decode stored candidate = false := by
  simp [keepsControl, ho, hn, hoff]

theorem agents_removal_refused (decode : Doc → Option Control)
    (stored candidate : Doc) (old new : Control)
    (ho : decode stored = some old) (hn : decode candidate = some new)
    (had : old.agents = true) (removed : new.agents = false) :
    keepsControl decode stored candidate = false := by
  simp [keepsControl, retained, ho, hn, had, removed]

theorem no_lockout_removal_refused (decode : Doc → Option Control)
    (stored candidate : Doc) (old new : Control)
    (ho : decode stored = some old) (hn : decode candidate = some new)
    (had : old.noLockout = true) (removed : new.noLockout = false) :
    keepsControl decode stored candidate = false := by
  simp [keepsControl, retained, ho, hn, had, removed]

theorem tools_authority_removal_refused (decode : Doc → Option Control)
    (stored candidate : Doc) (old new : Control)
    (ho : decode stored = some old) (hn : decode candidate = some new)
    (had : old.toolsAuthority = true) (removed : new.toolsAuthority = false) :
    keepsControl decode stored candidate = false := by
  simp [keepsControl, retained, ho, hn, had, removed]

theorem self_disable_refused (decode : Doc → Option Reach)
    (stored candidate : Doc) (old new : Reach)
    (ho : decode stored = some old) (hn : decode candidate = some new)
    (hoff : new.enabled = false) :
    keepsReach decode stored candidate = false := by
  simp [keepsReach, ho, hn, hoff]

theorem enabled_candidate_keeps_reach (decode : Doc → Option Reach)
    (stored candidate : Doc) (old new : Reach)
    (ho : decode stored = some old) (hn : decode candidate = some new)
    (hon : new.enabled = true) :
    keepsReach decode stored candidate = true := by
  simp [keepsReach, ho, hn, hon]

theorem retained_control_allowed (decode : Doc → Option Control)
    (stored candidate : Doc) (old new : Control)
    (ho : decode stored = some old) (hn : decode candidate = some new)
    (hon : new.selfConfig = true) (hagents : old.agents = true → new.agents = true)
    (hguard : old.noLockout = true → new.noLockout = true)
    (htools : old.toolsAuthority = true → new.toolsAuthority = true) :
    keepsControl decode stored candidate = true := by
  have r : ∀ a b : Bool, (a = true → b = true) → retained a b = true := by
    intro a b hab; cases a <;> cases b <;> simp_all [retained]
  simp [keepsControl, ho, hn, hon, r _ _ hagents, r _ _ hguard, r _ _ htools]

theorem runStep_identity_immutable (validate guard : Doc → Bool) (t : Target)
    (s : Store) (p : Patch) (k : FieldKey) (hk : k ∈ protectedFields t) :
    (runStep validate guard t s p).1 t k = s t k := by
  cases hstep : step validate guard t (s t) p with
  | none => simp [runStep, hstep]
  | some merged =>
      have hm := step_accepts_wholesale validate guard t (s t) p merged hstep
      have himm := identity_immutable t (s t) p k hk
      simp [runStep, hstep, hm, himm]

theorem Grants.le_refl (g : Grants) : g.le g = true := by
  cases h : g.packInstall <;> cases h2 : g.policy <;> cases h3 : g.packAuthority <;>
    simp [Grants.le, h, h2, h3]

theorem Grants.boundedBy_self (g held : Grants) : g.boundedBy g held = true := by
  cases h : g.packInstall <;> cases h2 : g.policy <;> cases h3 : g.packAuthority <;>
    simp [Grants.boundedBy, h, h2, h3] <;>
    exact fun _ hx => Or.inl hx

theorem Grants.boundedBy_of_le_stored {c s : Grants} (held : Grants)
    (h : c.le s = true) : c.boundedBy s held = true := by
  simp only [Grants.le, Grants.boundedBy, Bool.and_eq_true, Bool.or_eq_true,
    Bool.not_eq_true', List.all_eq_true] at h ⊢
  exact ⟨⟨⟨Or.inl h.1.1.1, Or.inl h.1.1.2⟩, Or.inl h.1.2⟩,
    fun x hx => Or.inl (h.2 x hx)⟩

theorem Grants.boundedBy_of_le_held {c held : Grants} (s : Grants)
    (h : c.le held = true) : c.boundedBy s held = true := by
  simp only [Grants.le, Grants.boundedBy, Bool.and_eq_true, Bool.or_eq_true,
    Bool.not_eq_true', List.all_eq_true] at h ⊢
  exact ⟨⟨⟨h.1.1.1.elim (fun l => Or.inl (Or.inl l)) Or.inr,
    h.1.1.2.elim (fun l => Or.inl (Or.inl l)) Or.inr⟩,
    h.1.2.elim (fun l => Or.inl (Or.inl l)) Or.inr⟩,
    fun x hx => Or.inr (h.2 x hx)⟩

theorem grant_widening_requires_held (decode : Doc → Option Grants) (held : Grants)
    (stored candidate : Doc) (s c : Grants)
    (hs : decode stored = some s) (hc : decode candidate = some c)
    (hcp : c.packInstall = true) (hsp : s.packInstall = false)
    (h : keepsGrants decode held stored candidate = true) :
    held.packInstall = true := by
  simp [keepsGrants, Grants.boundedBy, hs, hc, hcp, hsp] at h
  exact h.1.1.1

theorem authority_widening_requires_held (decode : Doc → Option Grants) (held : Grants)
    (stored candidate : Doc) (s c : Grants)
    (hs : decode stored = some s) (hc : decode candidate = some c)
    (hcp : c.packAuthority = true) (hsp : s.packAuthority = false)
    (h : keepsGrants decode held stored candidate = true) :
    held.packAuthority = true := by
  simp [keepsGrants, Grants.boundedBy, hs, hc, hcp, hsp] at h
  simp_all

/-- The policy category is held-bounded exactly like pack installation: a Tools
write that newly selects it needs the stored Tools or the invoker to hold it. -/
theorem policy_widening_requires_held (decode : Doc → Option Grants) (held : Grants)
    (stored candidate : Doc) (s c : Grants)
    (hs : decode stored = some s) (hc : decode candidate = some c)
    (hcp : c.policy = true) (hsp : s.policy = false)
    (h : keepsGrants decode held stored candidate = true) :
    held.policy = true := by
  simp [keepsGrants, Grants.boundedBy, hs, hc, hcp, hsp] at h
  exact h.1.1.2

theorem write_collections_cannot_be_self_widened (c s held : Grants) (col : String)
    (hmem : col ∈ c.writeCollections)
    (hnotStored : s.writeCollections.contains col = false)
    (hnotHeld : held.writeCollections.contains col = false) :
    c.boundedBy s held = false := by
  have hall :
      c.writeCollections.all
        (fun x => s.writeCollections.contains x || held.writeCollections.contains x) = false := by
    rw [List.all_eq_false]
    exact ⟨col, hmem, by rw [hnotStored, hnotHeld]; decide⟩
  rw [Grants.boundedBy, hall, Bool.and_false]

theorem unrelated_edit_preserves_grants (decode : Doc → Option Grants) (held : Grants)
    (stored candidate : Doc) (g : Grants)
    (hs : decode stored = some g) (hc : decode candidate = some g) :
    keepsGrants decode held stored candidate = true := by
  simp [keepsGrants, hs, hc, Grants.boundedBy_self]

theorem self_grant_without_held_refused (decode : Doc → Option Grants)
    (stored candidate : Doc)
    (hs : decode stored = some Grants.bot)
    (hc : decode candidate = some { Grants.bot with packInstall := true }) :
    keepsGrants decode Grants.bot stored candidate = false := by
  simp [keepsGrants, hs, hc, Grants.boundedBy, Grants.bot]

theorem accepted_tools_write_keeps_grants (decode : Doc → Option Grants) (held : Grants)
    (validate lockout : Doc → Bool) (stored : Doc) (p : Patch) (merged : Doc)
    (h : step validate
      (fun candidate => keepsGrants decode held stored candidate && lockout candidate)
      .tools stored p = some merged) :
    keepsGrants decode held stored merged = true := by
  have hg := (step_accept_validates validate _ .tools stored p merged h).2
  simp only [Bool.and_eq_true] at hg
  exact hg.1

theorem chain_widening_requires_held (decode : Doc → Option Grants) (held : Grants)
    (resolve : Doc → Option Doc) (stored candidate storedTools candidateTools : Doc)
    (s c : Grants)
    (hs : resolve stored = some storedTools) (hc : resolve candidate = some candidateTools)
    (hds : decode storedTools = some s) (hdc : decode candidateTools = some c)
    (hcp : c.packInstall = true) (hsp : s.packInstall = false)
    (h : chainKeepsGrants decode held resolve stored candidate = true) :
    held.packInstall = true := by
  simp only [chainKeepsGrants, reselectionKeepsGrants, hs, hc] at h
  exact grant_widening_requires_held decode held storedTools candidateTools s c hds hdc hcp hsp h

theorem chain_unchanged_selection_keeps_grants (decode : Doc → Option Grants)
    (held : Grants) (resolve : Doc → Option Doc) (stored candidate tools : Doc) (g : Grants)
    (hs : resolve stored = some tools) (hc : resolve candidate = some tools)
    (hd : decode tools = some g) :
    chainKeepsGrants decode held resolve stored candidate = true := by
  simp only [chainKeepsGrants, reselectionKeepsGrants, hs, hc]
  exact unrelated_edit_preserves_grants decode held tools tools g hd hd

theorem chain_without_tools_is_unconstrained (decode : Doc → Option Grants)
    (held : Grants) (resolve : Doc → Option Doc) (stored candidate : Doc)
    (hc : resolve candidate = none) :
    chainKeepsGrants decode held resolve stored candidate = true := by
  cases hs : resolve stored <;> simp [chainKeepsGrants, reselectionKeepsGrants, hs, hc]

theorem reselection_from_nothing_requires_held (decode : Doc → Option Grants)
    (held : Grants) (tools : Doc) (c : Grants)
    (hd : decode tools = some c) (hcp : c.packInstall = true)
    (h : reselectionKeepsGrants decode held none (some tools) = true) :
    held.packInstall = true := by
  simp [reselectionKeepsGrants, hd, Grants.boundedBy, Grants.bot, hcp] at h
  exact h.1.1.1

theorem pack_authority_admits_pack_introduced_collection :
    packAuthorityWriteCollectionAdmitted true false false false false = true := rfl

theorem pack_authority_admits_same_pack_exclusive_upgrade :
    packAuthorityWriteCollectionAdmitted true true true false false = true := rfl

theorem pack_write_collection_requires_pack_authority
    (preExisting ownedByThisPack ownedByOtherPack protectedOrManaged : Bool) :
    packAuthorityWriteCollectionAdmitted false preExisting
      ownedByThisPack ownedByOtherPack protectedOrManaged = false := rfl

theorem pack_write_collection_refuses_pre_existing_unowned
    (packAuthority ownedByOtherPack protectedOrManaged : Bool) :
    packAuthorityWriteCollectionAdmitted packAuthority true false
      ownedByOtherPack protectedOrManaged = false := by
  cases packAuthority <;> cases ownedByOtherPack <;> cases protectedOrManaged <;> rfl

theorem pack_write_collection_refuses_other_pack_owned
    (packAuthority preExisting ownedByThisPack protectedOrManaged : Bool) :
    packAuthorityWriteCollectionAdmitted packAuthority preExisting ownedByThisPack
      true protectedOrManaged = false := by
  cases packAuthority <;> cases preExisting <;> cases ownedByThisPack <;>
    cases protectedOrManaged <;> rfl

theorem pack_write_collection_refuses_protected_or_managed
    (packAuthority preExisting ownedByThisPack ownedByOtherPack : Bool) :
    packAuthorityWriteCollectionAdmitted packAuthority preExisting
      ownedByThisPack ownedByOtherPack true = false := by
  cases packAuthority <;> cases preExisting <;>
    cases ownedByThisPack <;> cases ownedByOtherPack <;> rfl

theorem derive_pack_collection_fact_undeclared_is_none
    (name : String) (i : PackCollectionInputs) (h : i.declaredByThisPack = false) :
    derivePackCollectionFact name i = none := by
  simp [derivePackCollectionFact, h]

theorem derive_pack_collection_fact_in_graph_other_pack_refused
    (name : String) (i : PackCollectionInputs) (f : PackCollectionFact)
    (packAuthority : Bool)
    (hother : i.publishedByOtherPackInSameGraph = true)
    (hderive : derivePackCollectionFact name i = some f) :
    packAuthorityWriteCollectionAdmitted packAuthority f.preExisting
      f.ownedByThisPack f.ownedByOtherPack f.protectedOrManaged = false := by
  unfold derivePackCollectionFact at hderive
  split at hderive
  · injection hderive with hf
    rw [← hf]
    simp [packAuthorityWriteCollectionAdmitted, hother]
  · exact Option.noConfusion hderive

theorem derive_pack_collection_fact_raced_schema_publish_refused
    (name : String) (i : PackCollectionInputs) (f : PackCollectionFact)
    (packAuthority : Bool)
    (hnotpub : i.publishedByThisPackInThisInstall = false)
    (hnotintro : i.recordedIntroducedByThisPack = false)
    (hderive : derivePackCollectionFact name i = some f) :
    packAuthorityWriteCollectionAdmitted packAuthority f.preExisting
      f.ownedByThisPack f.ownedByOtherPack f.protectedOrManaged = false := by
  unfold derivePackCollectionFact at hderive
  split at hderive
  · injection hderive with hf
    rw [← hf]
    simp [packAuthorityWriteCollectionAdmitted, hnotpub, hnotintro]
  · exact Option.noConfusion hderive

theorem derive_pack_collection_fact_share_owned_non_introducer_refused
    (name : String) (i : PackCollectionInputs) (f : PackCollectionFact)
    (packAuthority : Bool)
    (hlive : i.alreadyLiveBeforeInstall = true)
    (hnotintro : i.recordedIntroducedByThisPack = false)
    (hderive : derivePackCollectionFact name i = some f) :
    packAuthorityWriteCollectionAdmitted packAuthority f.preExisting
      f.ownedByThisPack f.ownedByOtherPack f.protectedOrManaged = false := by
  unfold derivePackCollectionFact at hderive
  split at hderive
  · injection hderive with hf
    rw [← hf]
    simp [packAuthorityWriteCollectionAdmitted, hlive, hnotintro]
  · exact Option.noConfusion hderive

theorem derive_pack_collection_fact_concurrent_other_pack_refused
    (name : String) (i : PackCollectionInputs) (f : PackCollectionFact)
    (packAuthority : Bool)
    (hother : i.recordedDeclaredByOtherPack = true)
    (hderive : derivePackCollectionFact name i = some f) :
    packAuthorityWriteCollectionAdmitted packAuthority f.preExisting
      f.ownedByThisPack f.ownedByOtherPack f.protectedOrManaged = false := by
  unfold derivePackCollectionFact at hderive
  split at hderive
  · injection hderive with hf
    rw [← hf]
    simp [packAuthorityWriteCollectionAdmitted, hother]
  · exact Option.noConfusion hderive

theorem Grants.forPackInstall_without_authority (held : Grants)
    (declared : List PackCollectionFact) (h : held.packAuthority = false) :
    held.forPackInstall declared = held := by
  simp [Grants.forPackInstall, h]

theorem Grants.forPackInstall_preserves_operator_flags (held : Grants)
    (declared : List PackCollectionFact) :
    (held.forPackInstall declared).packInstall = held.packInstall ∧
      (held.forPackInstall declared).policy = held.policy ∧
      (held.forPackInstall declared).packAuthority = held.packAuthority := by
  cases h : held.packAuthority <;> simp [Grants.forPackInstall, h]

theorem Grants.forPackInstall_admits_introduced (held : Grants)
    (declared : List PackCollectionFact) (f : PackCollectionFact)
    (hauth : held.packAuthority = true)
    (hmem : f ∈ declared)
    (hfresh : f.preExisting = false)
    (hother : f.ownedByOtherPack = false)
    (hunprot : f.protectedOrManaged = false) :
    ({ Grants.bot with writeCollections := [f.name] } : Grants).boundedBy
      Grants.bot (held.forPackInstall declared) = true := by
  simp only [Grants.boundedBy, Grants.bot, Grants.forPackInstall, hauth, ite_true,
    List.all_cons, List.all_nil, Bool.and_true, Bool.not_false, Bool.true_or,
    Bool.true_and, Bool.or_eq_true, List.contains_eq_mem, List.mem_append, List.mem_filterMap,
    decide_eq_true_eq]
  exact Or.inr (Or.inr ⟨f, hmem,
    by simp [packAuthorityWriteCollectionAdmitted, hfresh, hother, hunprot]⟩)

theorem Grants.forPackInstall_admits_same_pack_upgrade (held : Grants)
    (declared : List PackCollectionFact) (f : PackCollectionFact)
    (hauth : held.packAuthority = true)
    (hmem : f ∈ declared)
    (hpre : f.preExisting = true)
    (hown : f.ownedByThisPack = true)
    (hother : f.ownedByOtherPack = false)
    (hunprot : f.protectedOrManaged = false) :
    ({ Grants.bot with writeCollections := [f.name] } : Grants).boundedBy
      Grants.bot (held.forPackInstall declared) = true := by
  simp only [Grants.boundedBy, Grants.bot, Grants.forPackInstall, hauth, ite_true,
    List.all_cons, List.all_nil, Bool.and_true, Bool.not_false, Bool.true_or,
    Bool.true_and, Bool.or_eq_true, List.contains_eq_mem, List.mem_append, List.mem_filterMap,
    decide_eq_true_eq]
  exact Or.inr (Or.inr ⟨f, hmem,
    by simp [packAuthorityWriteCollectionAdmitted, hpre, hown, hother, hunprot]⟩)

theorem Grants.forPackInstall_refuses_disallowed_collection (c s held : Grants)
    (declared : List PackCollectionFact) (col : String)
    (hmem : col ∈ c.writeCollections)
    (hnotStored : s.writeCollections.contains col = false)
    (hnotHeld : held.writeCollections.contains col = false)
    (hdisallowed : ∀ f ∈ declared, f.name = col →
      packAuthorityWriteCollectionAdmitted held.packAuthority f.preExisting
        f.ownedByThisPack f.ownedByOtherPack f.protectedOrManaged = false) :
    c.boundedBy s (held.forPackInstall declared) = false := by
  apply write_collections_cannot_be_self_widened c s (held.forPackInstall declared) col hmem
    hnotStored
  cases hauth : held.packAuthority with
  | false =>
      rw [Grants.forPackInstall_without_authority held declared hauth]
      exact hnotHeld
  | true =>
      rw [Grants.forPackInstall, if_pos hauth]
      simp only [List.contains_eq_mem, List.mem_append, List.mem_filterMap,
        decide_eq_false_iff_not, not_or]
      refine ⟨?_, ?_⟩
      · simpa [List.contains_eq_mem] using hnotHeld
      · rintro ⟨f, hfmem, hfcond⟩
        have hbad := hdisallowed f hfmem
        rw [hauth] at hbad
        split at hfcond
        · rename_i hadm
          have hname : f.name = col := Option.some.inj hfcond
          have hcontra := hbad hname
          rw [hauth] at hadm
          rw [hadm] at hcontra
          exact Bool.noConfusion hcontra
        · exact Option.noConfusion hfcond


end SelfConfig
