import Mathlib.Data.Finset.Basic
import Mathlib.Data.Finset.Card
import Mathlib.Data.Finset.Image

/-! Bounded broadcast topics, catch-up obligation, and rate-limited failure
summaries for P2P document replication (gents#4710).

DefraDB's `pinc` transport bounds its endpoint topic table (4096 entries) and
does not evict topic entries. Publishing every local document write on a
per-document topic exhausts the table after ~4096 distinct documents, after
which document-topic publishes and any newly introduced collection topics fail
with `TopicsFull`.

This module owns:
1. `decideBroadcastTarget`: skip transport publish when peerless, and in
   `collectionOnly` mode publish only on collection topics so the topic set is
   bounded by the collection set regardless of document count.
2. `decideCatchUp`: every failed broadcast with an active replication target
   schedules catch-up sync so committed documents are never silently left
   unreplicated.
3. `decideFailureLog` and `SummaryGateState`: failure logs emit at most one
   rate-limited summary per window while conserving the exact suppressed count. -/

namespace BroadcastTopics

/-- Whether local document broadcasts publish only on collection topics or also
on per-document topics. -/
inductive TopicPolicy where
  | collectionOnly
  | collectionAndDocument
  deriving DecidableEq, Repr

/-- Transport publish action for one committed local write. -/
inductive BroadcastTarget where
  | skip
  | collectionOnly
  | collectionAndDocument
  deriving DecidableEq, Repr

/-- Pure owner decision for which topics a committed write publishes to. -/
def decideBroadcastTarget
    (policy : TopicPolicy)
    (hasConnectedPeer : Bool)
    (hasDocId : Bool) : BroadcastTarget :=
  if !hasConnectedPeer then
    .skip
  else
    match policy with
    | .collectionOnly => .collectionOnly
    | .collectionAndDocument =>
        if hasDocId then .collectionAndDocument else .collectionOnly

theorem peerless_never_publishes (policy : TopicPolicy) (hasDocId : Bool) :
    decideBroadcastTarget policy false hasDocId = .skip := by
  simp [decideBroadcastTarget]

theorem collectionOnly_never_publishes_document_topic
    (hasConnectedPeer hasDocId : Bool) :
    decideBroadcastTarget .collectionOnly hasConnectedPeer hasDocId ≠ .collectionAndDocument := by
  cases hasConnectedPeer <;> simp [decideBroadcastTarget]

/-- Outcome of a local gossip broadcast attempt. -/
inductive BroadcastOutcome where
  | announced
  | noSubscribers
  | topicsFull
  | droppedBackpressure
  | transportFailed
  deriving DecidableEq, Repr

/-- Whether a broadcast outcome requires sync catch-up. -/
inductive CatchUpDecision where
  | none
  | scheduleCatchUp
  deriving DecidableEq, Repr

/-- Pure owner decision for catch-up obligation after a broadcast attempt.
A write with no subscriber at commit obeys Go audience semantics and needs no
gossip catch-up; any failed broadcast while a replication target exists must
schedule catch-up so the document is never silently left unreplicated. -/
def decideCatchUp
    (outcome : BroadcastOutcome)
    (hasReplicationTarget : Bool) : CatchUpDecision :=
  match outcome with
  | .announced | .noSubscribers => .none
  | .topicsFull | .droppedBackpressure | .transportFailed =>
      if hasReplicationTarget then .scheduleCatchUp else .none

theorem failed_broadcast_with_target_schedules_catchup
    (outcome : BroadcastOutcome)
    (hFail : outcome = .topicsFull ∨ outcome = .droppedBackpressure ∨ outcome = .transportFailed) :
    decideCatchUp outcome true = .scheduleCatchUp := by
  rcases hFail with rfl | rfl | rfl <;> rfl

theorem successful_or_unsubscribed_needs_no_catchup
    (hasReplicationTarget : Bool) :
    decideCatchUp .announced hasReplicationTarget = .none ∧
    decideCatchUp .noSubscribers hasReplicationTarget = .none := by
  exact ⟨rfl, rfl⟩

/-- Rate-limited logging action for a broadcast outcome. -/
inductive SummaryLogAction where
  | silent
  | emitSummary
  | suppress
  deriving DecidableEq, Repr

/-- Pure owner decision for rate-limited broadcast failure logging. -/
def decideFailureLog (isFailure windowElapsed : Bool) : SummaryLogAction :=
  if !isFailure then
    .silent
  else if windowElapsed then
    .emitSummary
  else
    .suppress

theorem within_window_failure_is_suppressed :
    decideFailureLog true false = .suppress := rfl

theorem elapsed_window_failure_emits_summary :
    decideFailureLog true true = .emitSummary := rfl

theorem non_failure_is_silent (windowElapsed : Bool) :
    decideFailureLog false windowElapsed = .silent := by
  cases windowElapsed <;> rfl

/-- Abstract transport topic namespace. -/
inductive Topic where
  | collection (id : String)
  | document (id : String)
  deriving DecidableEq, Repr

/-- Topics allocated by a single write under `policy`. -/
def writeTopics (policy : TopicPolicy) (collectionId docId : String) : Finset Topic :=
  match policy with
  | .collectionOnly => {Topic.collection collectionId}
  | .collectionAndDocument => {Topic.collection collectionId, Topic.document docId}

/-- Union of all topics allocated across a list of `(collectionId, docId)` writes. -/
def publishedTopics (policy : TopicPolicy) : List (String × String) → Finset Topic
  | [] => ∅
  | (col, doc) :: rest => writeTopics policy col doc ∪ publishedTopics policy rest

theorem collectionOnly_topics_subset_collections
    (collections : Finset String)
    (writes : List (String × String))
    (hCols : ∀ w ∈ writes, w.1 ∈ collections) :
    publishedTopics .collectionOnly writes ⊆ collections.image Topic.collection := by
  induction writes with
  | nil =>
      simp [publishedTopics]
  | cons hd tl ih =>
      rcases hd with ⟨col, doc⟩
      intro t ht
      simp only [publishedTopics, writeTopics, Finset.mem_union, Finset.mem_singleton] at ht
      rcases ht with rfl | hTail
      · exact Finset.mem_image.mpr ⟨col, hCols (col, doc) (by simp), rfl⟩
      · exact ih (fun w hw => hCols w (by simp [hw])) hTail

/-- Under `collectionOnly`, the total number of distinct topics ever allocated
is bounded by the number of collections, regardless of how many documents are
written (even when `writes.length` far exceeds the transport's topic limit). -/
theorem collectionOnly_topics_bounded
    (collections : Finset String)
    (writes : List (String × String))
    (hCols : ∀ w ∈ writes, w.1 ∈ collections) :
    (publishedTopics .collectionOnly writes).card ≤ collections.card := by
  have hSub := collectionOnly_topics_subset_collections collections writes hCols
  calc
    (publishedTopics .collectionOnly writes).card
        ≤ (collections.image Topic.collection).card := Finset.card_le_card hSub
    _ ≤ collections.card := Finset.card_image_le

theorem collectionAndDocument_contains_all_doc_topics
    (writes : List (String × String)) :
    (writes.map (fun w => Topic.document w.2)).toFinset ⊆
      publishedTopics .collectionAndDocument writes := by
  induction writes with
  | nil =>
      simp [publishedTopics]
  | cons hd tl ih =>
      rcases hd with ⟨col, doc⟩
      intro t ht
      simp only [List.map_cons, List.toFinset_cons, Finset.mem_insert] at ht
      simp only [publishedTopics, writeTopics, Finset.mem_union, Finset.mem_insert,
        Finset.mem_singleton]
      rcases ht with rfl | hTail
      · exact Or.inl (Or.inr rfl)
      · exact Or.inr (ih hTail)

/-- Under `collectionAndDocument`, writing `k` distinct documents allocates at
least `k` distinct topics, so any workload with more distinct documents than
`topicLimit` exceeds `topicLimit`. -/
theorem collectionAndDocument_exceeds_limit
    (writes : List (String × String))
    (topicLimit : Nat)
    (hMany : topicLimit < (writes.map (fun w => Topic.document w.2)).toFinset.card) :
    topicLimit < (publishedTopics .collectionAndDocument writes).card := by
  exact Nat.lt_of_lt_of_le hMany
    (Finset.card_le_card (collectionAndDocument_contains_all_doc_topics writes))

/-- Accounting state for the rate-limited broadcast-failure summary gate. -/
structure SummaryGateState where
  emitted : Nat
  suppressedPending : Nat
  suppressedReported : Nat
  deriving DecidableEq, Repr

def SummaryGateState.totalFailures (s : SummaryGateState) : Nat :=
  s.emitted + s.suppressedPending + s.suppressedReported

def SummaryGateState.recordFailure
    (s : SummaryGateState)
    (windowElapsed : Bool) : SummaryGateState :=
  match decideFailureLog true windowElapsed with
  | .emitSummary =>
      { emitted := s.emitted + 1
        suppressedPending := 0
        suppressedReported := s.suppressedReported + s.suppressedPending }
  | .suppress =>
      { s with suppressedPending := s.suppressedPending + 1 }
  | .silent => s

theorem recordFailure_conserves_total
    (s : SummaryGateState)
    (windowElapsed : Bool) :
    (s.recordFailure windowElapsed).totalFailures = s.totalFailures + 1 := by
  cases windowElapsed <;> simp [SummaryGateState.recordFailure, SummaryGateState.totalFailures,
    decideFailureLog] <;> omega

theorem recordFailure_within_window_does_not_emit
    (s : SummaryGateState) :
    (s.recordFailure false).emitted = s.emitted := by
  rfl

end BroadcastTopics
