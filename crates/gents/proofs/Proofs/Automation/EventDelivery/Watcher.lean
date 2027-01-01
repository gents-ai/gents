import Proofs.Session.SessionQueue.InterruptGeneration
import Proofs.Automation.EventDelivery.Contract
import Proofs.Automation.EventDelivery.Properties
import Proofs.Session.Identity.DelegatedPublicationCases

open EventDelivery

namespace EventDelivery.Watcher

def watcherSrc : SourceInstance :=
  { name := "Watcher"
  , dedupePolicy := .ttlCooldown
  , rescanBoundedBy := 1
  }

/-- A cooldown records the generation seen at dispatch. A new generation is a
new execution opportunity; the durable claim and lease owners still decide
whether it can run. -/
def generationMarkApplies (marked observed : Option Nat) : Bool := marked == observed

theorem changed_generation_releases_mark (marked observed : Option Nat)
    (h : marked ≠ observed) : generationMarkApplies marked observed = false := by
  simp [generationMarkApplies, h]

theorem watcher_pending_eventually_observed
    (w₀ : World) (d : DocId)
    (h_persisted : d ∈ w₀.persistentSet)
    (h_unprocessed : d ∉ w₀.processedSet) :
    ∃ (actions : List Action) (w' : World),
      TraceOf w₀ actions w' ∧
      Fair watcherSrc actions ∧
      d ∈ w'.handled :=
  D1_delivery_convergence watcherSrc w₀ d h_persisted h_unprocessed (by decide)

theorem watcher_cooldown_excludes_handle
    (w : World) (d : DocId) (a : Action) (w' : World)
    (h_processed : d ∈ w.processedSet)
    (h : Transition w a w') :
    a ≠ .handle d :=
  C1_processed_set_excludes_handle w d a w' h_processed h

/-- Delivering the selected head releases the other marks so a later rescan can
offer those requests again. The canonical claim owner still enforces queue order
and the pending-state CAS; releasing a local observation mark never admits a
request. -/
def releasedBy (session : DocId → String) (head d : DocId) : Prop :=
  d ≠ head ∧ session d = session head

/-- This exhibits one such trace; it is not a bound over every fair schedule. -/
theorem watcher_overtaken_request_redelivered_after_unblock
    (session : DocId → String) (w₀ : World) (head d : DocId)
    (h_released : releasedBy session head d)
    (h_pending : d ∈ w₀.persistentSet)
    (h_head : head ∈ w₀.persistentSet)
    (h_marked : d ∈ w₀.processedSet) :
    ∃ (w₂ w' : World),
      TraceOf w₀ [.release d, .depersist head] w₂ ∧
      TraceOf w₂ [.rescanTick, .handle d] w' ∧
      Fair watcherSrc [.rescanTick, .handle d] ∧
      d ∈ w'.handled := by
  let w₁ : World :=
    { w₀ with processedSet := w₀.processedSet.filter (fun x => x ≠ d) }
  let w₂ : World :=
    { w₁ with persistentSet := w₁.persistentSet.erase head }
  have h_unmarked : d ∉ w₂.processedSet := by
    show d ∉ w₀.processedSet.filter (fun x => x ≠ d)
    simp
  have h_still_pending : d ∈ w₂.persistentSet :=
    (List.mem_erase_of_ne h_released.1).mpr h_pending
  let w₃ : World :=
    { w₂ with subscriptionQueue :=
        (w₂.persistentSet.filter (fun x => x ∉ w₂.processedSet)) ++ w₂.subscriptionQueue }
  let w₄ : World :=
    { w₃ with handled := d :: w₃.handled
            , processedSet := d :: w₃.processedSet
            , subscriptionQueue := w₃.subscriptionQueue.erase d }
  have h_queued : d ∈ w₃.subscriptionQueue := by
    show d ∈ (w₂.persistentSet.filter (fun x => x ∉ w₂.processedSet)) ++ w₂.subscriptionQueue
    apply List.mem_append.mpr
    left
    apply List.mem_filter.mpr
    refine ⟨h_still_pending, ?_⟩
    simp [h_unmarked]
  refine ⟨w₂, w₄, ?_, ?_, ?_, ?_⟩
  · exact TraceOf.cons (Transition.release w₀ d h_marked)
      (TraceOf.cons (Transition.depersist w₁ head h_head) TraceOf.nil)
  · exact TraceOf.cons (Transition.rescanTick w₂)
      (TraceOf.cons (Transition.handle w₃ d h_queued h_unmarked) TraceOf.nil)
  · intro i h_window
    have h_len : ([Action.rescanTick, Action.handle d]).length = 2 := rfl
    have h_b : watcherSrc.rescanBoundedBy = 1 := rfl
    rw [h_len, h_b] at h_window
    have h_i : i = 0 := by omega
    subst h_i
    exact ⟨0, Nat.le_refl 0, by rw [h_b]; omega, rfl⟩
  · exact List.mem_cons_self _ _

theorem watcher_release_keeps_unrelated_marks
    (w : World) (d x : DocId) (w' : World)
    (h : Transition w (.release d) w')
    (h_other : x ≠ d)
    (h_marked : x ∈ w.processedSet) :
    x ∈ w'.processedSet := by
  cases h
  show x ∈ w.processedSet.filter (fun y => y ≠ d)
  simp [h_marked, h_other]

/-- The `relationships_pending` marker of a pending request row: `absent` on a
request no publication follows, `awaited` between a client-signed request's
commit and the detached publication of its native relationships, and
`published` once that publication has cleared it
(`Identity.DelegatedPublication.publish`). -/
inductive PublicationMarker where
  | absent
  | published
  | awaited
  deriving DecidableEq, Repr, Lean.ToJson

/-- Decision: a live pending request whose publication is awaited is not
offered, so it takes no cooldown mark. Its claim would read the marker and
leave it pending (`withheld_request_has_no_claim`), and the mark taken by that
delivery would hide the publication for the mark's lifetime. The request keeps
its place at the head of its session's queue. An expired request is offered
whatever its marker, because the claim owner settles expiry before it reads
the marker. External premise: clearing the marker updates the `AgentRequest`
document, which wakes the watcher's collection subscription
(`tla/PublicationWake.tla`). -/
def offersPending (expired : Bool) (marker : PublicationMarker) : Bool :=
  expired || marker != .awaited

theorem only_a_live_awaited_request_is_withheld (expired : Bool) (marker : PublicationMarker) :
    offersPending expired marker = false ↔ expired = false ∧ marker = .awaited := by
  cases expired <;> cases marker <;> decide

def markerOf (s : Identity.DelegatedPublication.Publication) : PublicationMarker :=
  if s.requestPending then .awaited else .published

/-- Withholding loses no claim: the claim owner refuses the same request as
unavailable for as long as the watcher withholds it. -/
theorem withheld_request_has_no_claim
    (s : Identity.DelegatedPublication.Publication) (committed : Bool)
    (h : offersPending false (markerOf s) = false) :
    Identity.DelegatedPublication.claim s committed = .unavailable := by
  have h_pending : s.requestPending = true := by
    cases h_marker : s.requestPending
    · simp [offersPending, markerOf, h_marker] at h
    · rfl
  simp [Identity.DelegatedPublication.claim, h_pending]

theorem published_request_is_offered
    (s : Identity.DelegatedPublication.Publication) (expired : Bool)
    (h : s.requestPending = false) :
    offersPending expired (markerOf s) = true := by
  cases expired <;> simp [offersPending, markerOf, h]

/-- Decision: the claim of a delivered request that an Agent delegated to
itself and whose session is published, by whether the request's own
publication is still awaited. The claim owner reads the marker in its own
transaction (`Identity.DelegatedPublication.claim`), so a delivery the watcher
should have withheld leaves the request pending. -/
def deliveredClaim (awaited : Bool) : Bool :=
  let published := Identity.DelegatedPublication.Cases.sameAgentBinding
    |> Identity.DelegatedPublication.Cases.initial false
    |> ([Identity.DelegatedPublication.Cases.good, Identity.DelegatedPublication.Cases.observed,
        Identity.DelegatedPublication.Cases.grant].foldl Identity.DelegatedPublication.Cases.step)
  Identity.DelegatedPublication.claim { published with requestPending := awaited } true == .claimed

theorem delivered_claim_follows_the_offer (awaited : Bool) :
    deliveredClaim awaited = offersPending false (if awaited then .awaited else .published) := by
  cases awaited <;> native_decide

/-- A committed client's request and session can become visible before its
interrupt marker's parent grant. External premise: a Vera node can still owe
that exact add to the provider when the request is readable. The watcher
observes the grant first, then the marker as the Agent. If the grant settled
between those reads, the marker is already readable. If it is still missing,
the next access change wakes the watcher. A live request waiting for the
grant keeps its place without taking a cooldown mark. Expiry always reaches
settlement. The claim makes the same decision and still requires its own
marker read by id. A missing marker without an outstanding grant reaches
the ordinary refusal. -/
def waitsForInterruptGrant (expired parentOwed markerVisible : Bool) : Bool :=
  !offersPending expired (if parentOwed && !markerVisible then .awaited else .published)

inductive MarkerObservation where
  | found | noSession | unreadable
  deriving DecidableEq, Repr, Lean.ToJson

inductive InterruptAdmission where
  | defer | uncovered | record
  deriving DecidableEq, Repr, Lean.ToJson

open SessionQueue.InterruptGeneration in
/-- A live claim samples the session owner's outstanding grant before reading
the marker. Expiry has already been settled. The generation is recorded by
`claimRecord`; its value does not affect admission. External premise: once
the provider drops the owed entry for a settled grant, a subsequent marker
read reflects the grant. -/
def interruptClaim (parentOwed : Bool) (read : MarkerObservation) (createsSession : Bool) :
    InterruptAdmission :=
  if waitsForInterruptGrant false parentOwed (read != .unreadable) then .defer
  else
    let marker := match read with
      | .found => MarkerRead.found 0
      | .noSession => MarkerRead.noSession
      | .unreadable => MarkerRead.unreadable
    if (claimRecord marker createsSession).isSome then .record else .uncovered

theorem only_owed_unreadable_waits (owed createsSession : Bool) :
    interruptClaim owed .unreadable createsSession =
      (if owed then .defer else .uncovered) := by
  cases owed <;> rfl

open SessionQueue.InterruptGeneration in
theorem recording_requires_a_generation (owed createsSession : Bool) (read : MarkerRead) :
    interruptClaim owed (match read with
      | .found _ => .found | .noSession => .noSession | .unreadable => .unreadable)
      createsSession = .record ↔ (claimRecord read createsSession).isSome = true := by
  cases read <;> cases owed <;> cases createsSession <;>
    simp [interruptClaim, waitsForInterruptGrant, offersPending, claimRecord]

theorem awaiting_marker_withholds_live_request :
    waitsForInterruptGrant false true false = true := rfl

theorem visible_marker_needs_no_wait (expired parentOwed : Bool) :
    waitsForInterruptGrant expired parentOwed true = false := by
  cases expired <;> cases parentOwed <;> rfl

theorem no_owed_grant_reaches_claim (expired markerVisible : Bool) :
    waitsForInterruptGrant expired false markerVisible = false := by
  cases expired <;> rfl

theorem expired_requests_reach_expiry (parentOwed markerVisible : Bool) :
    waitsForInterruptGrant true parentOwed markerVisible = false := rfl

theorem mark_is_taken_only_by_handle
    (w : World) (d : DocId) (a : Action) (w' : World)
    (h : Transition w a w')
    (h_unmarked : d ∉ w.processedSet)
    (h_marked : d ∈ w'.processedSet) :
    a = .handle d := by
  cases h with
  | handle x _ _ =>
      rcases List.mem_cons.mp h_marked with h_same | h_prior
      · rw [h_same]
      · exact absurd h_prior h_unmarked
  | release x _ => exact absurd (List.mem_filter.mp h_marked).1 h_unmarked
  | _ => exact absurd h_marked h_unmarked

/-- A withheld request is outside the offered set and unmarked
(`mark_is_taken_only_by_handle`). Its publication adds it, and the scan that
follows delivers it with no release and no mark expiry. -/
theorem watcher_published_request_delivered_without_release
    (w₀ : World) (d : DocId)
    (h_withheld : d ∉ w₀.persistentSet)
    (h_unmarked : d ∉ w₀.processedSet) :
    ∃ (w' : World),
      TraceOf w₀ [.persist d, .rescanTick, .handle d] w' ∧
      d ∈ w'.handled := by
  let w₁ : World := { w₀ with persistentSet := d :: w₀.persistentSet }
  let w₂ : World :=
    { w₁ with subscriptionQueue :=
        (w₁.persistentSet.filter (fun x => x ∉ w₁.processedSet)) ++ w₁.subscriptionQueue }
  let w₃ : World :=
    { w₂ with handled := d :: w₂.handled
            , processedSet := d :: w₂.processedSet
            , subscriptionQueue := w₂.subscriptionQueue.erase d }
  have h_queued : d ∈ w₂.subscriptionQueue := by
    show d ∈ (w₁.persistentSet.filter (fun x => x ∉ w₁.processedSet)) ++ w₁.subscriptionQueue
    apply List.mem_append.mpr
    left
    apply List.mem_filter.mpr
    refine ⟨List.mem_cons_self _ _, ?_⟩
    simpa using h_unmarked
  refine ⟨w₃, ?_, List.mem_cons_self _ _⟩
  exact TraceOf.cons (Transition.persist w₀ d h_withheld)
    (TraceOf.cons (Transition.rescanTick w₁)
      (TraceOf.cons (Transition.handle w₂ d h_queued h_unmarked) TraceOf.nil))

/-- Availability governs dispatch, while configured enabled agents with
verified local signing identities remain scan actors so their requests can be
rejected. A disabled agent is not one: DefraDB answers its request scan
without AgentRequest rows, so scanning as it fails on every pass and observes
nothing. A core pack that is not enabled leaves its agents disabled
(`Pack.CorePacks.initWiring`). -/
structure ActorCandidate where
  did : String
  configured : Bool
  identityResolved : Bool
  enabled : Bool
  available : Bool
  deriving BEq, DecidableEq, Repr

def scanActors (candidates : List ActorCandidate) : List String :=
  (candidates.filter (fun c => c.configured && c.identityResolved && c.enabled)).map (·.did)

theorem unavailable_resolved_agent_is_scanned :
    scanActors [⟨"agent", true, true, true, false⟩] = ["agent"] := by decide

theorem disabled_agent_is_not_scanned :
    scanActors [⟨"agent", true, true, false, false⟩] = [] := by decide

theorem unresolved_agent_is_not_scanned :
    scanActors [⟨"agent", true, false, true, false⟩] = [] := by decide

structure ScopedRow where
  docId : String
  selectedAgent : String
  deriving BEq, DecidableEq, Repr

inductive ScopedView where
  | denied | missingRoot | rows (rows : List ScopedRow)
  deriving Repr

structure ScopedScan where
  actor : String
  view : ScopedView
  deriving Repr

structure ScopedFailure where
  actor : String
  reason : String
  deriving BEq, DecidableEq, Repr

structure ScopedBatch where
  rows : List ScopedRow := []
  failures : List ScopedFailure := []
  deriving BEq, DecidableEq, Repr

/-- Each view is the result of a native ACP query authenticated as the named
agent. A missing root or denied query is not an empty authorized result. Rows
selected for a different agent do not become work for this actor even if it can
read them. The caller supplies configured agents with verified resolved
signing identities, including unavailable enabled agents; an unresolved or disabled agent is not scanned. This does not fence a
configuration change racing a native scan already in progress. -/
def collectScoped : List String → List ScopedScan → ScopedBatch
  | [], _ => {}
  | actor :: rest, scans =>
      let tail := collectScoped rest scans
      match scans.find? (fun scan => scan.actor == actor) with
      | none => { tail with failures := ⟨actor, "missing_scan"⟩ :: tail.failures }
      | some scan =>
        match scan.view with
        | .denied => { tail with failures := ⟨actor, "denied"⟩ :: tail.failures }
        | .missingRoot => { tail with failures := ⟨actor, "missing_root"⟩ :: tail.failures }
        | .rows rows => { tail with rows := rows.filter (fun row => row.selectedAgent == actor) ++ tail.rows }

def uniqueScopedRows (rows : List ScopedRow) : List ScopedRow :=
  rows.foldl (fun retained row =>
    if retained.any (fun prior => prior.docId == row.docId) then retained else retained ++ [row]) []

/-- `arrivalOrder` is the native global ordering of the successfully observed
physical documents, including comparable cursor positions obtained as each
agent. No order is asserted relative to unobservable requests. The
legacy order is the prior created-at/request-id order, used only for rows with
no native arrival. This is a model of the merge, not an authorization check or
an assertion that detached observations form one transaction. -/
def orderScopedRows (rows : List ScopedRow) (legacyOrder arrivalOrder : List String) : List ScopedRow :=
  let unique := uniqueScopedRows rows
  let legacyIds := (legacyOrder ++ unique.map (·.docId)).eraseDups
  let beforeJournal := legacyIds.filterMap (fun id =>
    if arrivalOrder.contains id then none else unique.find? (fun row => row.docId == id))
  let journaled := arrivalOrder.eraseDups.filterMap (fun id => unique.find? (fun row => row.docId == id))
  beforeJournal ++ journaled

def scopedCandidates (activeAgents : List String) (scans : List ScopedScan)
    (legacyOrder arrivalOrder : List String) : ScopedBatch :=
  let collected := collectScoped activeAgents.eraseDups scans
  { collected with rows := orderScopedRows collected.rows legacyOrder arrivalOrder }

/-- Failures remain available to the existing watcher wake and fallback scan;
their presence does not prevent the successful actors from making progress. -/
def scopedNeedsRescan (batch : ScopedBatch) : Bool := !batch.failures.isEmpty

theorem missing_scoped_root_is_not_empty :
    (scopedCandidates ["agent"] [⟨"agent", .missingRoot⟩] [] []).failures =
      [⟨"agent", "missing_root"⟩] := by decide

theorem denied_scoped_root_is_not_empty :
    (scopedCandidates ["agent"] [⟨"agent", .denied⟩] [] []).failures =
      [⟨"agent", "denied"⟩] := by decide

theorem inactive_agent_scan_is_not_used :
    (scopedCandidates [] [⟨"old", .rows [⟨"old-doc", "old"⟩]⟩] [] ["old-doc"]).rows = [] := by decide

theorem scoped_merge_preserves_native_global_arrival :
    (scopedCandidates ["a", "b"]
      [⟨"a", .rows [⟨"late", "a"⟩]⟩, ⟨"b", .rows [⟨"early", "b"⟩]⟩] [] ["early", "late"]).rows =
      [⟨"early", "b"⟩, ⟨"late", "a"⟩] := by decide

theorem denied_actor_does_not_block_healthy_actor :
    let batch := scopedCandidates ["a", "b"]
      [⟨"a", .denied⟩, ⟨"b", .rows [⟨"healthy", "b"⟩]⟩] [] ["healthy"]
    batch.rows = [⟨"healthy", "b"⟩] ∧ batch.failures = [⟨"a", "denied"⟩] ∧
      scopedNeedsRescan batch = true := by decide

end EventDelivery.Watcher
