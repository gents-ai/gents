import Lean
import Proofs.Session.Request.State

/-!
Desktop and terminal shell chat submission: a standard optimistic send.

The client picks the request identity when the person sends, shows the
message as pending at once and keeps its payload. It sends one signed create.
A reply confirms it; a refusal, or no reply by the client's deadline (the
reply was lost, the runtime restarted, the app closed), shows it as failed
with Retry, unless the runtime denied this client (`view`). Retry resends the same payload under the same identity. The
runtime treats a repeat of that identity as the same request, so a retry after
a lost reply never makes a second turn. The payload is released only once the
message is confirmed or the person discards it.

Code owners of each action:
* `create` is `gents::request::lifecycle::send_client_request`. It requires
  the create's `retry_key` to be `client_request_key` of its signer and
  request identity (`AgentRequest.retry_key` is `@index(unique: true)`, so two
  concurrent creates of one identity commit once), returns the request the
  runtime already holds under that `request_id` before it validates anything
  else (`held_client_request`, which also finds requests committed before the
  key existed), and `stage_client_request_in_txn` refuses any client create
  whose `request_id` is already held. `AgentRequest.request_id` itself is only
  `@index`; these three checks are what make the identity idempotent.
* `refuse` is a runtime refusal (a closed question, an unavailable Agent). It
  never applies to an identity the runtime holds: the held lookup runs before
  the mailbox cause or any other admission check
  (`gents_desktop_core` `submit_request`), so a resend of a held identity
  confirms (`held_resend_never_refused`).
* `drop` is the transport failing before the create reaches the runtime.
* `save` is the desktop bridge keeping a create on this device for a runtime
  it cannot reach and saying so (`ChatPublication::Retained`, kept as
  `ChatDraft.locallyRetained` with no `pendingUntil`). The create leaves the
  wire for this device's outbox, whose delivery `ClientAuthoredOutbox` owns;
  the message waits for its runtime, pending with no deadline. `resend` is
  the desktop sending a saved message again when its runtime connects
  (`retry` in `chatDelivery.ts`): the same payload under the same identity,
  with a deadline like any send (`resent_saved_times_out`).
* `timeout` is the client deadline `CHAT_SEND_DEADLINE_MS`
  (`apps/gents-desktop/src/hooks/chatDelivery.ts`). Each send persists its
  deadline with the kept payload (`ChatDraft.pendingUntil`), so every window
  derives the same status from the shared draft and a closed or crashed
  window's send also fails at its deadline. A window's in-memory state never
  decides the status. The terminal shell's deadline is `SEND_DEADLINE`
  (`gents-shell` `app::sent`), held in memory with its send: one shell is the
  only view of its sends, and its own lines end with it, so no other view
  derives their status.
* `receive true` marks the message confirmed before the view applies the
  reply; a failure to update the view is reported as such and never shows a
  confirmed message as failed.
* `observe` is the client reading the selected session
  (`observeLandedChatSends` in `chatDelivery.ts`): a failed message whose
  identity the session holds is confirmed. A pending one waits for its reply
  or deadline, so the reply still updates the view that sent it.

Decisions (#3538, user):
* No receipt journal, no reconcile of an unknown outcome and no
  "unretained" state: every state the person sees is pending (progressing),
  confirmed, failed with Retry and Discard, or discarded.
* Duplicates are impossible by construction (`turns_nodup`), not by
  reconciling evidence about delivery: the identity is fixed at compose time
  and the owner's create is idempotent on it.
* A late reply is still applied: a confirmed reply after a client timeout
  confirms the message, because the runtime holds it.
* Chat sends never block the composer. An answer to a question does while it
  is pending, failed or confirmed: a second answer to one question is a new
  authored answer, not a retry, and a confirmed answer stays shown until the
  question is observed settled (`answerRetires`): its answer document present,
  or the question withdrawn by its asker. One whose node holds no such
  question is released (`answerReleased`): nothing could ever settle it.
* `compose` moves the authored text out of the composer into the kept
  message, which shows it with Retry and Discard. The composer therefore never
  holds text that a second send would author again under a fresh identity
  (TLA RED `RetryFreshId`), whether the first send is pending, failed after a
  slow commit, or confirmed late.

TLA `ClientSubmissionContention` checks the same flow with the runtime's
conflict rebuild, and its REDs show that a retry under a fresh identity
duplicates the turn and that a failed message without its payload is stuck.

The terminal shell keeps each message as an `app::sent::Sent` and draws its
own line (`ownLine`) until the session's row of the same identity takes its
place (`land` is `Tab::put`, `reopen` is `Tab::reopen`); `working` decides
whether its tab shows the agent working, `replyOf` what the source tells it
when the runtime holds a send, and `followsTurn` which turns are its own. TLA
`ShellOptimisticLine` checks the shell's interleavings with its source and
the runtime.
-/

namespace ClientOptimisticSend
open Lean

inductive Status where
  | pending
  | confirmed
  | failed
  | discarded
  deriving DecidableEq, Repr

/-- One authored message on the client. `id` is the request identity the
client picked at compose time; `payload` is whether the client still holds the
authored input it would resend; `saved` is whether a pending message waits on
this device for its runtime, with no deadline. -/
structure Message where
  id : Nat
  status : Status
  payload : Bool
  saved : Bool
  deriving DecidableEq, Repr

/-- `wire` holds creates on their way to the runtime or still committing
there; `replies` holds the runtime's answers on their way back (`true` is a
committed create); `turns` holds the runtime's `AgentRequest` rows by request
identity. -/
structure State where
  messages : List Message
  wire : List Nat
  replies : List (Nat × Bool)
  turns : List Nat
  deriving DecidableEq, Repr

def init : State := ⟨[], [], [], []⟩

/-- The runtime's create, idempotent on the request identity. -/
def create (turns : List Nat) (id : Nat) : List Nat :=
  if id ∈ turns then turns else turns ++ [id]

def update (messages : List Message) (id : Nat) (f : Message → Message) : List Message :=
  messages.map fun message => if message.id = id then f message else message

def statusOf (messages : List Message) (id : Nat) : Option Status :=
  (messages.find? fun message => message.id = id).map (·.status)

inductive Action where
  /-- The person sends: the client picks `id`, shows it pending and sends. -/
  | compose (id : Nat)
  /-- The runtime commits a create and replies. -/
  | commit (id : Nat)
  /-- The runtime refuses a create of an identity it does not hold. -/
  | refuse (id : Nat)
  /-- The transport fails before the create reaches the runtime. -/
  | drop (id : Nat)
  /-- This device keeps a create for its runtime and says so. -/
  | save (id : Nat)
  /-- A reply is lost on its way back. -/
  | loseReply (id : Nat) (ok : Bool)
  /-- The client receives a reply. -/
  | receive (id : Nat) (ok : Bool)
  /-- The client's deadline passes with no reply. -/
  | timeout (id : Nat)
  /-- The person retries a failed message: the same payload, the same id. -/
  | retry (id : Nat)
  /-- The client sends a saved message again: the same payload, the same id. -/
  | resend (id : Nat)
  /-- The person discards a failed message. -/
  | discard (id : Nat)
  /-- The client observes the session holding a failed message's identity. -/
  | observe (id : Nat)
  deriving DecidableEq, Repr

def onReply (ok : Bool) (message : Message) : Message :=
  if ok then
    if message.status = .discarded then message
    else { message with status := .confirmed, payload := false }
  else if message.status = .pending then { message with status := .failed }
  else message

def onTimeout (message : Message) : Message :=
  if message.status = .pending then { message with status := .failed } else message

def onSave (message : Message) : Message :=
  if message.status = .pending ∨ message.status = .failed then
    { message with status := .pending, saved := true }
  else message

def onRetry (message : Message) : Message := { message with status := .pending, saved := false }

def onResend (message : Message) : Message := { message with saved := false }

def onDiscard (message : Message) : Message :=
  { message with status := .discarded, payload := false }

def onObserve (message : Message) : Message :=
  if message.status = .failed then { message with status := .confirmed, payload := false }
  else message

def step (s : State) : Action → Option State
  | .compose id =>
    if s.messages.any (fun message => message.id = id) then none
    else some { s with messages := s.messages ++ [⟨id, .pending, true, false⟩], wire := s.wire ++ [id] }
  | .commit id =>
    if id ∈ s.wire then
      some { s with wire := s.wire.erase id, turns := create s.turns id,
                    replies := s.replies ++ [(id, true)] }
    else none
  | .refuse id =>
    if id ∈ s.wire ∧ id ∉ s.turns then
      some { s with wire := s.wire.erase id, replies := s.replies ++ [(id, false)] }
    else none
  | .drop id =>
    if id ∈ s.wire then
      some { s with wire := s.wire.erase id, replies := s.replies ++ [(id, false)] }
    else none
  | .save id =>
    if id ∈ s.wire then
      some { s with wire := s.wire.erase id, messages := update s.messages id onSave }
    else none
  | .loseReply id ok =>
    if (id, ok) ∈ s.replies then some { s with replies := s.replies.erase (id, ok) } else none
  | .receive id ok =>
    if (id, ok) ∈ s.replies then
      some { s with replies := s.replies.erase (id, ok), messages := update s.messages id (onReply ok) }
    else none
  | .timeout id =>
    if s.messages.any (fun message => message.id = id ∧ message.status = .pending ∧ message.saved = false) then
      some { s with messages := update s.messages id onTimeout }
    else none
  | .retry id =>
    if s.messages.any (fun message => message.id = id ∧ message.status = .failed ∧ message.payload) then
      some { s with messages := update s.messages id onRetry, wire := s.wire ++ [id] }
    else none
  | .resend id =>
    if s.messages.any (fun message => message.id = id ∧ message.status = .pending ∧ message.saved) then
      some { s with messages := update s.messages id onResend, wire := s.wire ++ [id] }
    else none
  | .discard id =>
    if statusOf s.messages id = some .failed then
      some { s with messages := update s.messages id onDiscard }
    else none
  | .observe id =>
    if id ∈ s.turns ∧ statusOf s.messages id = some .failed then
      some { s with messages := update s.messages id onObserve }
    else none

inductive Reachable : State → Prop where
  | init : Reachable init
  | step {s s' : State} (action : Action) : Reachable s → step s action = some s' → Reachable s'

/-! ### Invariants -/

/-- The runtime never holds a request the client did not author, and every
create on the wire belongs to an authored message. -/
def known (s : State) : Prop :=
  (∀ id ∈ s.wire, ∃ m ∈ s.messages, m.id = id) ∧
  (∀ id ∈ s.turns, ∃ m ∈ s.messages, m.id = id)

/-- A message that is not confirmed or discarded still has its payload. -/
def retained (s : State) : Prop :=
  ∀ m ∈ s.messages, (m.status = .pending ∨ m.status = .failed) → m.payload = true

structure Inv (s : State) : Prop where
  ids : (s.messages.map (·.id)).Nodup
  turns : s.turns.Nodup
  known : known s
  retained : retained s

theorem create_nodup (turns : List Nat) (id : Nat) (h : turns.Nodup) : (create turns id).Nodup := by
  unfold create
  split
  · exact h
  · rename_i absent
    exact List.pairwise_append.mpr ⟨h, List.pairwise_singleton _ _, by
      intro a ha b hb
      simp only [List.mem_singleton] at hb
      subst hb
      exact fun same => absent (same ▸ ha)⟩

theorem mem_create (turns : List Nat) (id x : Nat) :
    x ∈ create turns id ↔ x ∈ turns ∨ x = id := by
  unfold create
  split
  · rename_i held
    constructor
    · exact Or.inl
    · rintro (h | h)
      · exact h
      · subst h; exact held
  · simp

theorem nodup_map_inj {messages : List Message} (ids : (messages.map (·.id)).Nodup)
    {a b : Message} (ha : a ∈ messages) (hb : b ∈ messages) (same : a.id = b.id) : a = b := by
  induction messages with
  | nil => contradiction
  | cons head tail ih =>
    simp only [List.map_cons, List.nodup_cons, List.mem_map] at ids
    simp only [List.mem_cons] at ha hb
    rcases ha with rfl | ha <;> rcases hb with rfl | hb
    · rfl
    · exact absurd ⟨b, hb, same.symm⟩ ids.1
    · exact absurd ⟨a, ha, same⟩ ids.1
    · exact ih ids.2 ha hb

theorem count_le_one_of_nodup {l : List Nat} (h : l.Nodup) (x : Nat) : l.count x ≤ 1 := by
  induction l with
  | nil => simp
  | cons head tail ih =>
    rw [List.nodup_cons] at h
    rw [List.count_cons]
    by_cases same : head = x
    · subst same
      rw [List.count_eq_zero.mpr h.1]
      simp
    · have : (head == x) = false := by simpa using same
      simp only [this]
      simpa using ih h.2

/-- A repeat of an identity the runtime already holds changes nothing. -/
theorem create_repeat_is_same_request (turns : List Nat) (id : Nat) (held : id ∈ turns) :
    create turns id = turns := by
  simp [create, held]

theorem update_ids (messages : List Message) (id : Nat) (f : Message → Message)
    (keeps : ∀ m, (f m).id = m.id) :
    (update messages id f).map (·.id) = messages.map (·.id) := by
  unfold update
  rw [List.map_map]
  congr 1
  funext m
  simp only [Function.comp]
  split <;> simp [keeps]

theorem mem_update {messages : List Message} {id : Nat} {f : Message → Message} {m : Message}
    (h : m ∈ update messages id f) :
    ∃ m₀ ∈ messages, m = (if m₀.id = id then f m₀ else m₀) := by
  unfold update at h
  rw [List.mem_map] at h
  obtain ⟨m₀, mem, eq⟩ := h
  exact ⟨m₀, mem, eq.symm⟩

theorem known_update (messages : List Message) (id : Nat) (f : Message → Message)
    (keeps : ∀ m, (f m).id = m.id) (x : Nat) (h : ∃ m ∈ messages, m.id = x) :
    ∃ m ∈ update messages id f, m.id = x := by
  obtain ⟨m, mem, eq⟩ := h
  refine ⟨if m.id = id then f m else m, ?_, ?_⟩
  · unfold update; exact List.mem_map.mpr ⟨m, mem, rfl⟩
  · split <;> simp_all [keeps]

theorem onReply_id (ok : Bool) (m : Message) : (onReply ok m).id = m.id := by
  unfold onReply; split <;> (try split) <;> rfl
theorem onTimeout_id (m : Message) : (onTimeout m).id = m.id := by
  unfold onTimeout; split <;> rfl
theorem onSave_id (m : Message) : (onSave m).id = m.id := by
  unfold onSave; split <;> rfl
theorem onRetry_id (m : Message) : (onRetry m).id = m.id := rfl
theorem onResend_id (m : Message) : (onResend m).id = m.id := rfl
theorem onDiscard_id (m : Message) : (onDiscard m).id = m.id := rfl
theorem onObserve_id (m : Message) : (onObserve m).id = m.id := by
  unfold onObserve; split <;> rfl

theorem init_inv : Inv init := by
  refine ⟨by simp [init], by simp [init], ⟨by simp [init], by simp [init]⟩, by simp [init, retained]⟩

/-- The retained-payload invariant across an update whose function never
leaves a pending or failed message without its payload. -/
theorem retained_update (s : State) (id : Nat) (f : Message → Message)
    (inv : retained s)
    (keeps : ∀ m ∈ s.messages, m.id = id →
      ((f m).status = .pending ∨ (f m).status = .failed) → (f m).payload = true) :
    ∀ m ∈ update s.messages id f, (m.status = .pending ∨ m.status = .failed) → m.payload = true := by
  intro m mem active
  obtain ⟨m₀, mem₀, eq⟩ := mem_update mem
  subst eq
  by_cases same : m₀.id = id
  · simp only [same, ↓reduceIte] at active ⊢
    exact keeps m₀ mem₀ same active
  · simp only [same, ↓reduceIte] at active ⊢
    exact inv m₀ mem₀ active

theorem step_inv (s s' : State) (action : Action) (inv : Inv s) (h : step s action = some s') :
    Inv s' := by
  obtain ⟨ids, turns, ⟨wire, held⟩, kept⟩ := inv
  cases action with
  | compose id =>
    simp only [step] at h
    split at h
    · contradiction
    · rename_i fresh
      cases h
      refine ⟨?_, turns, ⟨?_, ?_⟩, ?_⟩
      · simp only [List.map_append, List.map_cons, List.map_nil]
        refine List.pairwise_append.mpr ⟨ids, List.pairwise_singleton _ _, ?_⟩
        simp only [List.any_eq_true, decide_eq_true_eq, not_exists, not_and] at fresh
        intro a ha b hb
        simp only [List.mem_singleton] at hb
        subst hb
        simp only [List.mem_map] at ha
        obtain ⟨m, mem, eq⟩ := ha
        exact fun same => fresh m mem (eq.trans same)
      · intro x hx
        simp only [List.mem_append, List.mem_singleton] at hx
        rcases hx with old | new
        · obtain ⟨m, mem, eq⟩ := wire x old
          exact ⟨m, List.mem_append_left _ mem, eq⟩
        · exact ⟨⟨id, .pending, true, false⟩, by simp, new.symm⟩
      · intro x hx
        obtain ⟨m, mem, eq⟩ := held x hx
        exact ⟨m, List.mem_append_left _ mem, eq⟩
      · intro m mem active
        simp only [List.mem_append, List.mem_singleton] at mem
        rcases mem with old | new
        · exact kept m old active
        · subst new; rfl
  | commit id =>
    simp only [step] at h
    split at h
    · rename_i onWire
      cases h
      refine ⟨ids, create_nodup _ _ turns, ⟨?_, ?_⟩, kept⟩
      · intro x hx
        exact wire x (List.mem_of_mem_erase hx)
      · intro x hx
        rcases (mem_create _ _ _).mp hx with old | new
        · exact held x old
        · subst new; exact wire _ onWire
    · contradiction
  | refuse id =>
    simp only [step] at h
    split at h
    · cases h
      exact ⟨ids, turns, ⟨fun x hx => wire x (List.mem_of_mem_erase hx), held⟩, kept⟩
    · contradiction
  | drop id =>
    simp only [step] at h
    split at h
    · cases h
      exact ⟨ids, turns, ⟨fun x hx => wire x (List.mem_of_mem_erase hx), held⟩, kept⟩
    · contradiction
  | save id =>
    simp only [step] at h
    split at h
    · cases h
      refine ⟨by simpa [update_ids _ _ _ onSave_id] using ids, turns,
        ⟨fun x hx => known_update _ _ _ onSave_id x (wire x (List.mem_of_mem_erase hx)),
         fun x hx => known_update _ _ _ onSave_id x (held x hx)⟩, ?_⟩
      apply retained_update s id _ kept
      intro m mem _ active
      unfold onSave at active ⊢
      split
      · exact kept m mem (by assumption)
      · rename_i waiting
        simp only [waiting, ↓reduceIte] at active
    · contradiction
  | loseReply id ok =>
    simp only [step] at h
    split at h
    · cases h; exact ⟨ids, turns, ⟨wire, held⟩, kept⟩
    · contradiction
  | receive id ok =>
    simp only [step] at h
    split at h
    · cases h
      refine ⟨by simpa [update_ids _ _ _ (onReply_id ok)] using ids, turns,
        ⟨fun x hx => known_update _ _ _ (onReply_id ok) x (wire x hx),
         fun x hx => known_update _ _ _ (onReply_id ok) x (held x hx)⟩, ?_⟩
      apply retained_update s id _ kept
      intro m mem _ active
      unfold onReply at active ⊢
      cases ok
      · simp only [Bool.false_eq_true, ↓reduceIte] at active ⊢
        split
        · exact kept m mem (Or.inl (by assumption))
        · rename_i notPending
          simp only [notPending, ↓reduceIte] at active
          exact kept m mem (Or.inr (active.resolve_left (fun f => f)))
      · simp only [↓reduceIte] at active ⊢
        split
        · rename_i discarded
          simp only [discarded, ↓reduceIte] at active
          simp_all
        · rename_i notDiscarded
          simp only [notDiscarded, ↓reduceIte] at active
          simp at active
    · contradiction
  | timeout id =>
    simp only [step] at h
    split at h
    · cases h
      refine ⟨by simpa [update_ids _ _ _ onTimeout_id] using ids, turns,
        ⟨fun x hx => known_update _ _ _ onTimeout_id x (wire x hx),
         fun x hx => known_update _ _ _ onTimeout_id x (held x hx)⟩, ?_⟩
      apply retained_update s id _ kept
      intro m mem _ active
      unfold onTimeout at active ⊢
      split
      · exact kept m mem (Or.inl (by assumption))
      · rename_i notPending
        simp only [notPending, ↓reduceIte] at active
        exact kept m mem (Or.inr (active.resolve_left (fun f => f)))
    · contradiction
  | retry id =>
    simp only [step] at h
    split at h
    · rename_i failed
      cases h
      refine ⟨by simpa [update_ids _ _ _ onRetry_id] using ids, turns, ⟨?_, ?_⟩, ?_⟩
      · intro x hx
        simp only [List.mem_append, List.mem_singleton] at hx
        rcases hx with old | new
        · exact known_update _ _ _ onRetry_id x (wire x old)
        · subst new
          simp only [List.any_eq_true, decide_eq_true_eq] at failed
          obtain ⟨m, mem, same, _⟩ := failed
          exact known_update _ _ _ onRetry_id _ ⟨m, mem, same⟩
      · exact fun x hx => known_update _ _ _ onRetry_id x (held x hx)
      · apply retained_update s id _ kept
        intro m mem same _
        simp only [onRetry]
        simp only [List.any_eq_true, decide_eq_true_eq] at failed
        obtain ⟨m', mem', same', isFailed, payload⟩ := failed
        have : m = m' := nodup_map_inj ids mem mem' (same.trans same'.symm)
        subst this
        exact payload
    · contradiction
  | resend id =>
    simp only [step] at h
    split at h
    · rename_i waiting
      cases h
      refine ⟨by simpa [update_ids _ _ _ onResend_id] using ids, turns, ⟨?_, ?_⟩, ?_⟩
      · intro x hx
        simp only [List.mem_append, List.mem_singleton] at hx
        rcases hx with old | new
        · exact known_update _ _ _ onResend_id x (wire x old)
        · subst new
          simp only [List.any_eq_true, decide_eq_true_eq] at waiting
          obtain ⟨m, mem, same, _⟩ := waiting
          exact known_update _ _ _ onResend_id _ ⟨m, mem, same⟩
      · exact fun x hx => known_update _ _ _ onResend_id x (held x hx)
      · apply retained_update s id _ kept
        intro m mem _ active
        exact kept m mem active
    · contradiction
  | discard id =>
    simp only [step] at h
    split at h
    · cases h
      refine ⟨by simpa [update_ids _ _ _ onDiscard_id] using ids, turns,
        ⟨fun x hx => known_update _ _ _ onDiscard_id x (wire x hx),
         fun x hx => known_update _ _ _ onDiscard_id x (held x hx)⟩, ?_⟩
      apply retained_update s id _ kept
      intro m _ _ active
      simp [onDiscard] at active
    · contradiction
  | observe id =>
    simp only [step] at h
    split at h
    · cases h
      refine ⟨by simpa [update_ids _ _ _ onObserve_id] using ids, turns,
        ⟨fun x hx => known_update _ _ _ onObserve_id x (wire x hx),
         fun x hx => known_update _ _ _ onObserve_id x (held x hx)⟩, ?_⟩
      apply retained_update s id _ kept
      intro m mem _ active
      unfold onObserve at active ⊢
      split
      · rename_i failed
        simp only [failed, ↓reduceIte] at active
        simp at active
      · rename_i notFailed
        simp only [notFailed, ↓reduceIte] at active
        exact kept m mem (Or.inl (active.resolve_right (fun f => f)))
    · contradiction

theorem reachable_inv {s : State} (h : Reachable s) : Inv s := by
  induction h with
  | init => exact init_inv
  | step action _ stepped ih => exact step_inv _ _ action ih stepped

/-! ### What the model guarantees -/

/-- No duplicate turn under any interleaving of send, lost reply, timeout and
retry: the runtime holds each request identity at most once. -/
theorem turns_nodup {s : State} (h : Reachable s) : s.turns.Nodup := (reachable_inv h).turns

/-- Each authored message has at most one runtime turn. -/
theorem one_turn_per_message {s : State} (h : Reachable s) (m : Message) :
    s.turns.count m.id ≤ 1 :=
  count_le_one_of_nodup (turns_nodup h) m.id

/-- The runtime only holds requests the person authored. -/
theorem turns_are_authored {s : State} (h : Reachable s) (id : Nat) (held : id ∈ s.turns) :
    ∃ m ∈ s.messages, m.id = id := (reachable_inv h).known.2 id held

/-- The client keeps the payload of every message it has not confirmed or
discarded, so "unknown, with no retained bytes" cannot occur. -/
theorem payload_retained {s : State} (h : Reachable s) (m : Message) (mem : m ∈ s.messages)
    (active : m.status = .pending ∨ m.status = .failed) : m.payload = true :=
  (reachable_inv h).retained m mem active

theorem statusOf_of_mem {messages : List Message} {m : Message}
    (ids : (messages.map (·.id)).Nodup) (mem : m ∈ messages) :
    statusOf messages m.id = some m.status := by
  unfold statusOf
  have found : messages.find? (fun message => message.id = m.id) = some m := by
    induction messages with
    | nil => contradiction
    | cons head tail ih =>
      simp only [List.map_cons, List.nodup_cons, List.mem_map] at ids
      simp only [List.mem_cons] at mem
      rcases mem with here | there
      · subst here; simp
      · have differs : head.id ≠ m.id := fun same => ids.1 ⟨m, there, same.symm⟩
        simp [differs, ih ids.2 there]
  simp [found]

theorem statusOf_update_self {messages : List Message} {m : Message} (f : Message → Message)
    (keeps : ∀ m, (f m).id = m.id)
    (ids : (messages.map (·.id)).Nodup) (mem : m ∈ messages) :
    statusOf (update messages m.id f) m.id = some (f m).status := by
  have ids' : ((update messages m.id f).map (·.id)).Nodup := by
    rw [update_ids _ _ _ keeps]; exact ids
  have mem' : f m ∈ update messages m.id f := by
    unfold update; exact List.mem_map.mpr ⟨m, mem, by simp⟩
  have := statusOf_of_mem ids' mem'
  rw [keeps] at this
  exact this

/-- A pending message that is not saved always resolves: its deadline is
always enabled and shows it failed, and from failed Retry is always offered
(the payload is kept). A reply that arrives confirms or fails it earlier. A
saved message has no deadline until it is sent again
(`resent_saved_times_out`). -/
theorem pending_resolves {s : State} (h : Reachable s) (m : Message) (mem : m ∈ s.messages)
    (pending : m.status = .pending) (sending : m.saved = false) :
    ∃ s', step s (.timeout m.id) = some s' ∧
      statusOf s'.messages m.id = some .failed ∧ (step s' (.retry m.id)).isSome := by
  have inv := reachable_inv h
  have due : s.messages.any (fun message =>
      message.id = m.id ∧ message.status = .pending ∧ message.saved = false) = true := by
    rw [List.any_eq_true]
    exact ⟨m, mem, by simp [pending, sending]⟩
  refine ⟨{ s with messages := update s.messages m.id onTimeout },
    by simp only [step, due, ↓reduceIte], ?_, ?_⟩
  · rw [statusOf_update_self onTimeout onTimeout_id inv.ids mem]
    simp [onTimeout, pending]
  · have payload := inv.retained m mem (Or.inl pending)
    have mem' : onTimeout m ∈ update s.messages m.id onTimeout := by
      unfold update; exact List.mem_map.mpr ⟨m, mem, by simp⟩
    have offered : (update s.messages m.id onTimeout).any
        (fun message => message.id = m.id ∧ message.status = .failed ∧ message.payload) = true := by
      rw [List.any_eq_true]
      exact ⟨onTimeout m, mem', by simp [onTimeout, pending, payload]⟩
    simp only [step, offered, ↓reduceIte, Option.isSome_some]

/-- A saved message sent again has a deadline like any send: with no reply by
then it shows failed, with Retry and Discard. -/
theorem resent_saved_times_out {s s' : State} (h : Reachable s) (id : Nat)
    (resent : step s (.resend id) = some s') :
    ∃ s'', step s' (.timeout id) = some s'' ∧ statusOf s''.messages id = some .failed ∧
      (step s'' (.retry id)).isSome ∧ (step s'' (.discard id)).isSome := by
  have reached := Reachable.step (.resend id) h resent
  simp only [step] at resent
  split at resent
  · rename_i waiting
    cases resent
    simp only [List.any_eq_true, decide_eq_true_eq] at waiting
    obtain ⟨m, mem, same, pending, _⟩ := waiting
    subst same
    have mem' : onResend m ∈ update s.messages m.id onResend := by
      unfold update; exact List.mem_map.mpr ⟨m, mem, by simp⟩
    obtain ⟨s'', timedOut, failed, retried⟩ :=
      pending_resolves reached (onResend m) mem' pending rfl
    simp only [onResend_id] at failed
    exact ⟨s'', timedOut, failed, retried, by simp [step, failed]⟩
  · contradiction

/-- Nothing is stuck: every failed message offers Retry, which sends the same
identity again; a retry of a request the runtime already holds is the same
request. -/
theorem failed_offers_retry {s : State} (h : Reachable s) (m : Message) (mem : m ∈ s.messages)
    (failed : m.status = .failed) : (step s (.retry m.id)).isSome := by
  have payload := (reachable_inv h).retained m mem (Or.inr failed)
  have offered : s.messages.any
      (fun message => message.id = m.id ∧ message.status = .failed ∧ message.payload) = true := by
    rw [List.any_eq_true]
    exact ⟨m, mem, by simp [failed, payload]⟩
  simp only [step, offered, ↓reduceIte, Option.isSome_some]

/-- A failed message the runtime holds is confirmed once the client observes
it in the session, so a landed send never stays shown as failed. -/
theorem observed_failure_confirms {s : State} (h : Reachable s) (m : Message)
    (mem : m ∈ s.messages) (held : m.id ∈ s.turns) (failed : m.status = .failed) :
    ∃ s', step s (.observe m.id) = some s' ∧ statusOf s'.messages m.id = some .confirmed := by
  have inv := reachable_inv h
  have current := statusOf_of_mem inv.ids mem
  rw [failed] at current
  refine ⟨{ s with messages := update s.messages m.id onObserve }, ?_, ?_⟩
  · simp only [step]
    rw [if_pos ⟨held, current⟩]
  · rw [statusOf_update_self onObserve onObserve_id inv.ids mem]
    simp [onObserve, failed]

/-- The runtime never refuses an identity it holds: a resend of a held
identity (a retry after a lost reply, a retry after the question it answers
was claimed) can only be answered by its commit, which confirms it. -/
theorem held_resend_never_refused (s : State) (id : Nat) (held : id ∈ s.turns) :
    step s (.refuse id) = none := by
  simp [step, held]

/-- A held identity's resend commits as the same request and replies that it
is held. -/
theorem held_resend_confirms (s : State) (id : Nat) (held : id ∈ s.turns) (onWire : id ∈ s.wire) :
    ∃ s', step s (.commit id) = some s' ∧ s'.turns = s.turns ∧ (id, true) ∈ s'.replies := by
  refine ⟨{ s with wire := s.wire.erase id, turns := create s.turns id,
                   replies := s.replies ++ [(id, true)] }, by simp [step, onWire], ?_, by simp⟩
  exact create_repeat_is_same_request _ _ held

theorem retry_commit_is_idempotent (s : State) (id : Nat) (held : id ∈ s.turns) (onWire : id ∈ s.wire) :
    (step s (.commit id)).map (·.turns) = some s.turns := by
  simp [step, onWire, create_repeat_is_same_request _ _ held]

/-! ### What the person is shown -/

inductive ViewToken where
  | sending
  | delivered
  | failed
  | hidden
  deriving DecidableEq, Repr

structure View where
  shown : ViewToken
  retry : Bool
  discard : Bool
  blocksComposer : Bool
  deriving DecidableEq, Repr

/-- `mailbox` marks an answer to a question. `refused` marks a failure
that a resend under the same identity meets again: the runtime denied this
client the operation (the bridge's `permissionDenied`). Its view withholds
Retry and keeps Discard; access is the node owner's to grant. Every other
failure (a lost reply, the deadline, a full disk, an unclassified refusal)
keeps Retry, which succeeds once its cause passes. The bridge's `retryable`
flag does not decide this: it marks errors that retrying the same call may
clear unattended, and a full disk is not one, yet Retry is how its recovery
resends the message. -/
def view (status : Status) (mailbox refused : Bool) : View :=
  match status with
  | .pending => ⟨.sending, false, false, mailbox⟩
  | .confirmed => ⟨.delivered, false, false, mailbox⟩
  | .failed => ⟨.failed, !refused, true, mailbox⟩
  | .discarded => ⟨.hidden, false, false, false⟩

/-- Every view is progressing (sending), settled (delivered or hidden), or
names its next action: Discard, and Retry unless the runtime refused this
client. -/
theorem view_progresses_or_acts (status : Status) (mailbox refused : Bool) :
    (view status mailbox refused).shown = .sending ∨
      (view status mailbox refused).shown = .delivered ∨
      (view status mailbox refused).shown = .hidden ∨
      ((view status mailbox refused).discard = true ∧
        ((view status mailbox refused).retry = true ∨ refused = true)) := by
  cases status <;> cases refused <;> simp [view]

/-- Retry is offered exactly for a failed message the runtime did not refuse. -/
theorem retry_offered_iff (status : Status) (mailbox refused : Bool) :
    (view status mailbox refused).retry = true ↔ status = .failed ∧ refused = false := by
  cases status <;> cases refused <;> simp [view]

/-- A blocked composer is a mailbox answer that is sending, delivered, or
failed with Discard offered; a chat send never blocks the composer. -/
theorem composer_blocks_only_mailbox (status : Status) (mailbox refused : Bool)
    (blocks : (view status mailbox refused).blocksComposer = true) :
    mailbox = true ∧ ((view status mailbox refused).shown = .sending ∨
      (view status mailbox refused).shown = .delivered ∨
      (view status mailbox refused).discard = true) := by
  cases status <;> cases mailbox <;> simp_all [view]

/-- The row a kept chat message draws in its session's transcript, or none.
`observed` is the client reading the session holding the message's identity
(`sessionHoldsRequest`, the predicate `observe` reads).

Decisions (user): a chat message is in its conversation from the moment it is
composed, as its own row, not beside the composer: sending while pending, and
failed with Retry and Discard. Once the session is observed holding its
identity, the session's row stands for it and the kept message draws nothing,
even while its reply is still on its way, so the message is never drawn twice.
A confirmed or discarded message draws nothing from the client. An answer is
shown with its question, not as a transcript row. -/
def keptRow (status : Status) (mailbox observed : Bool) : Option ViewToken :=
  if mailbox || observed then none
  else match status with
    | .pending => some .sending
    | .failed => some .failed
    | .confirmed | .discarded => none

/-- The kept row never stands beside the session's row for the same identity. -/
theorem kept_row_yields_to_session (status : Status) (mailbox : Bool) :
    keptRow status mailbox true = none := by
  simp [keptRow]

/-- A kept row shows the message's own view: sending, or failed with Discard
and Retry unless the runtime refused this client. -/
theorem kept_row_is_view (status : Status) (mailbox observed refused : Bool) (token : ViewToken)
    (drawn : keptRow status mailbox observed = some token) :
    token = (view status mailbox refused).shown ∧
      (token = .sending ∨ ((view status mailbox refused).discard = true ∧
        ((view status mailbox refused).retry = true ∨ refused = true))) := by
  cases status <;> cases mailbox <;> cases observed <;> cases refused <;>
    simp_all [keptRow, view]

/-- A composed chat message draws its sending row at once, before any reply. -/
theorem compose_draws_sending_row {s s' : State} {id : Nat} (h : Reachable s)
    (stepped : step s (.compose id) = some s') :
    (statusOf s'.messages id).bind (fun status => keptRow status false false) =
      some .sending := by
  have inv := reachable_inv (Reachable.step (.compose id) h stepped)
  have mem : (⟨id, .pending, true, false⟩ : Message) ∈ s'.messages := by
    simp only [step] at stepped
    split at stepped
    · contradiction
    · cases stepped; simp
  have composed : statusOf s'.messages id = some .pending := statusOf_of_mem inv.ids mem
  rw [composed]
  simp [keptRow]

/-! ### A client whose reply carries no row: the terminal shell -/

/-- How the runtime ended the request of a message before claiming it: interrupted by a stop,
removed by its author, refused at admission, expired in the queue, or replaced by another
request. -/
inductive Ending where
  | interrupted
  | failed
  | expired
  | replaced
  | removed
  deriving DecidableEq, Repr

/-- What the shell's own line shows: its message's view, or how its request ended. -/
inductive Drawn where
  | view (token : ViewToken)
  | ended (ending : Ending)
  deriving DecidableEq, Repr

/-- The line a client draws for its own message when its reply carries no row of the session,
or none. `published` is whether the transcript holds the session's row for the message's
identity; `ended` is how the runtime ended the message's request before claiming it, once the
client has read that; `listed` is whether the client's last read of the session's queue lists
it.

Decisions (user, the terminal shell): the line is drawn at compose and looks like a sent line
until the session's row of the same identity takes its place; a failed one, or one the queue
lists, shows in the strip instead (`inStrip`); a discarded one draws nothing. The shell's reply is the request
receipt, which names the request but carries no row, and a queued request's message is
published only when its turn starts, so a confirmed message keeps its line until its row
lands (`own_line_outlives_the_reply`). The desktop's reply carries the row, so there
`keptRow` draws nothing once the message is confirmed
(`own_line_is_kept_row_until_confirmed`).

Decision (review, the terminal shell): the runtime writes a request's message only once it
claims the request (`publish_authored_message` needs the claim's execution generation), so a
request it ended before claiming never publishes its message, and a resend under its identity
returns the ended request (`send_client_request`), which never runs. That line shows the
message not sent with how it ended and offers neither Retry nor Discard
(`ended_line_is_never_sent`), as the desktop draws the request's own input not sent with its
state, and stops being an own line (`endOwn`); a replaced or removed one draws nothing, as the
desktop hides it. -/
def ownLine (status : Status) (published : Bool) (ended : Option Ending) (listed : Bool) :
    Option Drawn :=
  match published, status, ended with
  | true, _, _ => none
  | false, .discarded, _ => none
  | false, _, some .replaced => none
  | false, _, some .removed => none
  | false, _, some ending => some (.ended ending)
  | false, .failed, none => none
  | false, status, none => if listed then none else some (.view (view status false false).shown)

/-- Whether a message shows as a row of the shell's strip above the composer: while the runtime
lists it as the person's queued message (`listed`, from the client's read of the session's
queue), or once it failed, offering Retry and Discard there.

Decisions (user, the terminal shell): a message of the person's is in one place at a time.
A queued or not-sent message is a strip row, where the person edits, steers, removes, retries
or discards it, and its own line draws nothing meanwhile (`ownLine`); the line stays the
client's record of the message, so once the queue no longer lists it, it draws again until the
session's row takes its place (TLA `ShellOptimisticLine`, RED `DropWhenListed`). A message the
author removed draws nothing anywhere, as the desktop hides it. A request that ended unclaimed
for another reason keeps its ended line in the transcript: there is nothing left to act on. -/
def inStrip (status : Status) (published : Bool) (ended : Option Ending) (listed : Bool) : Bool :=
  !published && ended.isNone && (listed || status == .failed)

/-- The reply never removes the line: a confirmed message the session has not published and
the queue does not list still draws it. -/
theorem own_line_outlives_the_reply (m : Message) (kept : m.status ≠ .discarded) :
    ownLine (onReply true m).status false none false = some (.view .delivered) := by
  simp [onReply, kept, ownLine, view]

theorem own_line_yields_to_the_row (status : Status) (ended : Option Ending) (listed : Bool) :
    ownLine status true ended listed = none := by
  simp [ownLine]

/-- Off the strip, the shell's line is the desktop's kept row, except that a confirmed message
whose row has not landed still draws it; a failed message moves to the strip instead. -/
theorem own_line_is_kept_row_until_confirmed (status : Status) (published : Bool) :
    ownLine status published none false = (keptRow status false published).map Drawn.view ∨
      (status = .confirmed ∧ published = false) ∨
      (status = .failed ∧ published = false ∧ inStrip status published none false = true) := by
  cases status <;> cases published <;> simp [ownLine, keptRow, view, inStrip]

/-- A message whose request ended unclaimed never looks sent or pending. -/
theorem ended_line_is_never_sent (status : Status) (published : Bool) (ending : Ending)
    (listed : Bool) (token : ViewToken) :
    ownLine status published (some ending) listed ≠ some (.view token) := by
  cases status <;> cases published <;> cases ending <;> simp [ownLine]

/-- A message in the strip draws no own line, so it never shows twice. -/
theorem a_message_in_the_strip_draws_no_own_line (status : Status) (published : Bool)
    (ended : Option Ending) (listed : Bool) (strip : inStrip status published ended listed = true) :
    ownLine status published ended listed = none := by
  cases status <;> cases published <;> cases listed <;> cases ended <;>
    simp_all [ownLine, inStrip]

/-- A kept message the session has not published, whose request has not ended, shows: as its
own line or as a strip row. -/
theorem a_kept_message_shows (status : Status) (listed : Bool) (kept : status ≠ .discarded) :
    (ownLine status false none listed).isSome ∨ inStrip status false none listed = true := by
  cases status <;> cases listed <;> simp_all [ownLine, inStrip]

theorem an_authors_removal_draws_no_own_line (status : Status) (published listed : Bool) :
    ownLine status published (some .removed) listed = none := by
  cases status <;> cases published <;> simp [ownLine]

/-- How a client reads the end of its message's request from the request's `state`, whether it
was ever `claimed`, and whether the runtime recorded that its author `removed` it from the queue
(`removed_by_author`): an ending only for a terminal request the runtime never claimed, since a
claimed request publishes its message first (`publish_authored_message` needs the claim).

External premise: an unclaimed end publishes nothing under the request's own identity. A
request folded into a running turn ends `superseded` unclaimed, and the head's turn publishes
its text as the head's own row, so its line is `replaced`: the own line yields to that row.
The shell reads the request's end and the session's rows in separate reads, so until both are
read the text may briefly show nowhere or twice. -/
def endedUnclaimed (state : RequestState) (claimed removed : Bool) : Option Ending :=
  if claimed then none
  else
    match state with
    | .interrupted => some (if removed then .removed else .interrupted)
    | .failed => some .failed
    | .dead => some .expired
    | .superseded => some .replaced
    | _ => none

theorem claimed_request_never_ended_unclaimed (state : RequestState) (removed : Bool) :
    endedUnclaimed state true removed = none := by
  simp [endedUnclaimed]

/-- Whether the shell's tab shows its agent working: while a message it sent is `pending`, or
while it follows the turn a reply named (`turn`, until the session's read ends it).

Decision (review, the terminal shell): the tab never contradicts its lines. A message failed by
its deadline or a refusal stops the tab working unless another message is pending or a turn
runs (`working_needs_a_reason`), so a line marked not sent never sits under a working tab of its
own making. Retry on a tab whose first send has not yet started its session (no `Started`)
sends nothing again and only waits anew: that send is still the source's to take, under the
same identity, and a second send with no session would start a second session (TLA
`ShellOptimisticLine`, `OneSession`, RED `RetryUnbound`). The reply to each send (one entry of
`State.wire`) shows the tab working whenever it comes, also after the deadline stopped it or the
session's row took the line's place; another client's turn answers no send and is not the tab's.
A refusal or the end of a turn stops it only when no other reason remains
(`RunningTurnIsWorking`, `PendingIsWorking`, REDs `LateReplyIdle`, `ClearOnRefusal` and
`ClearAtTurnEnd`). -/
def working (turn : Bool) (statuses : List Status) : Bool :=
  turn || statuses.any (fun status => decide (status = .pending))

theorem working_needs_a_reason (statuses : List Status) (idle : ∀ s ∈ statuses, s ≠ .pending) :
    working false statuses = false := by
  simp only [working, Bool.false_or, List.any_eq_false]
  intro s mem
  simpa using idle s mem

/-- What the source tells the tab once the runtime holds a message the tab sent. -/
inductive Reply where
  /-- The message's turn is the one the tab follows from now on. -/
  | turn
  /-- The runtime holds the message behind the turn the tab follows; its turn is told when it
  starts. -/
  | accepted
  deriving DecidableEq, Repr

/-- The reply to a send the runtime holds as `id`, while the source follows the turn `followed`
of the message's session; `queued` is whether the send was queued after an active request of the
session (`RequestQueue.queued_after_request_id`, which the send records from the session's
claimed or running request when it creates the message, so a resend's receipt carries it too).

Decision (review, the terminal shell): the runtime runs one turn per session and holds a message
sent while one runs behind it, so that message's reply is no turn. The tab keeps following, and
Stop keeps stopping, the running turn (`InterruptControl.target` names the running request); a
reply naming the queued message as the turn would point Stop at a request that has not started
and, once the running turn's end is told for it, leave the running turn with no working tab. The
send's own record decides, not the turn the source follows, which a source that has not read the
session yet (a fresh one after a node switch) does not know. A resend's reply to the turn the
source already follows stays that turn (TLA `ShellOptimisticLine`, `FollowsRunningTurn`, RED
`TurnAtQueuedReply`).

Known limit: a send made after a turn ended and before the runtime claims the next held message
records no request it queued after, so its reply names it the turn (TLA config `HeldWindow`).
Closing it needs the send to record the held request it queues behind, in the session's queue
owner. -/
def replyOf (followed : Option Nat) (queued : Bool) (id : Nat) : Reply :=
  if followed = some id then .turn else if queued then .accepted else .turn

theorem a_queued_reply_is_accepted (followed : Option Nat) (id : Nat)
    (other : followed ≠ some id) : replyOf followed true id = .accepted := by
  simp [replyOf, other]

theorem an_unqueued_reply_is_the_turn (followed : Option Nat) (id : Nat) :
    replyOf followed false id = .turn := by
  unfold replyOf; split <;> rfl

theorem the_followed_turn_stays_the_turn (queued : Bool) (id : Nat) :
    replyOf (some id) queued id = .turn := by
  simp [replyOf]

/-- Whether a turn the source tells is the tab's own, which shows the tab working (`working`):
it answers a send of the tab (`answered`), or it starts a message whose reply was `accepted`.

Decision (review, the terminal shell): a message accepted behind a running turn is still the
person's, so when its turn starts the tab shows it working, though its reply came long before;
another client's turn answers no send and is not the tab's (TLA `ShellOptimisticLine`,
`RunningTurnIsWorking`, RED `IdleQueuedTurn`). -/
def followsTurn (answered accepted : Bool) : Bool := answered || accepted

theorem an_accepted_message_is_followed_when_it_runs (answered : Bool) :
    followsTurn answered true = true := by
  simp [followsTurn]

theorem another_clients_turn_is_not_followed : followsTurn false false = false := rfl

/-- A line of a transcript the client draws: its own line for the message it sent as request
`id`, or a line the session told under `item`, which is the session's row of the message sent
as `request` when it shows one (another is a reply, a tool line or a turn's live text). `text`
is what the line shows. -/
inductive Line where
  | own (id text : Nat)
  | told (item : Nat) (request : Option Nat) (text : Nat)
  deriving DecidableEq, Repr

/-- The line a line takes the place of: the own line of the same request identity, or the line
told under the same item. -/
def Line.key : Line → Nat ⊕ Nat
  | .own id _ => .inl id
  | .told item _ _ => .inr item

def Line.isOwn : Line → Bool
  | .own .. => true
  | _ => false

/-- The own line a told line takes the place of: the one for the message it is the row of. -/
def Line.replaces : Line → Option (Nat ⊕ Nat)
  | .told _ (some id) _ => some (.inl id)
  | _ => none

/-- Where the client's own lines that end the transcript begin. -/
def waitingFrom (lines : List Line) : Nat :=
  lines.length - (lines.reverse.takeWhile Line.isOwn).length

/-- The key of the line a landing `line` takes the place of: the own line of its message while
the transcript draws one, else its own key. -/
def landsOn (lines : List Line) (line : Line) : Nat ⊕ Nat :=
  match line.replaces with
  | some own => if lines.any (fun shown => decide (shown.key = own)) then own else line.key
  | none => line.key

/-- A told line lands in the transcript (`Tab::put`). The session's row of a message this
client sent takes the place of its own line, and any other line told under the row's item
goes, so the message shows once even when the row's item first carried the turn's live text or
a copy of the row read without its request. Any other line takes the place of the line with
its key. Otherwise it goes before the client's own lines that end the transcript, which stay
last until their rows land.

Decision (user): a published message replaces only the line holding its request identity,
in place: never a line with equal text, so two sends of equal text are two lines
(`land_matches_identity_only`), and never at the reply, which changes no line
(`own_line_outlives_the_reply`). -/
def land (lines : List Line) (line : Line) : List Line :=
  if lines.any (fun shown => decide (shown.key = landsOn lines line)) then
    (lines.filter fun shown =>
        decide (shown.key = landsOn lines line) || decide (shown.key ≠ line.key)).map
      fun shown => if shown.key = landsOn lines line then line else shown
  else
    lines.take (waitingFrom lines) ++ line :: lines.drop (waitingFrom lines)

/-- `Ended` (`App::ended`): the own line for request `id` stops being an own line and becomes a
line under `item`, an item no session line uses (the shell's line has no item), keeping its
place and its text, which now shows how the request ended.

Decision (review, the terminal shell): the ended line offers nothing and never moves. Lines that
land later go after it, since only own lines stay last (`land`), and a read of the session
again drops it like any line the session does not hold (`reopen`). -/
def endOwn (lines : List Line) (id item : Nat) : List Line :=
  lines.map fun shown =>
    match shown with
    | .own own text => if own = id then .told item none text else shown
    | _ => shown

theorem endOwn_leaves_no_own_line (lines : List Line) (id item : Nat) :
    ∀ shown ∈ endOwn lines id item, shown.key ≠ .inl id := by
  intro shown mem
  unfold endOwn at mem
  obtain ⟨before, _, rfl⟩ := List.mem_map.mp mem
  cases before with
  | own own text => by_cases same : own = id <;> simp [same, Line.key]
  | told => simp [Line.key]

/-- The client reads the session again (`Opened`, `Tab::reopen`): its rows replace the
transcript, and each own line the rows do not hold stays after them, in order, so a sent line
never vanishes before its row lands (TLA `ShellOptimisticLine`, RED `DropOnReopen`). -/
def reopen (rows lines : List Line) : List Line :=
  rows ++ lines.filter fun shown =>
    shown.isOwn && !rows.any (fun row => decide (row.replaces = some shown.key))

theorem replaces_own {line : Line} {own : Nat ⊕ Nat} (h : line.replaces = some own) :
    line.key ≠ own ∧ ∃ id, own = .inl id := by
  cases line with
  | own => simp [Line.replaces] at h
  | told item request text =>
    cases request with
    | none => simp [Line.replaces] at h
    | some id =>
      simp only [Line.replaces, Option.some.injEq] at h
      subst h
      exact ⟨by simp [Line.key], id, rfl⟩

theorem land_matches_identity_only {lines : List Line} {shown : Line} (line : Line)
    (mem : shown ∈ lines) (other : shown.key ≠ line.key)
    (kept : shown.key ≠ landsOn lines line) : shown ∈ land lines line := by
  unfold land
  split
  · exact List.mem_map.mpr ⟨shown, List.mem_filter.mpr ⟨mem, by simp [other]⟩, by simp [kept]⟩
  · rw [← List.take_append_drop (waitingFrom lines) lines] at mem
    rcases List.mem_append.mp mem with front | back
    · exact List.mem_append_left _ front
    · exact List.mem_append_right _ (List.mem_cons_of_mem _ back)

theorem landsOn_of_unheld {lines : List Line} {line : Line}
    (held : ¬ lines.any (fun shown => decide (shown.key = landsOn lines line)) = true) :
    landsOn lines line = line.key := by
  unfold landsOn at held ⊢
  cases replaced : line.replaces with
  | none => rfl
  | some own =>
    simp only [replaced] at held ⊢
    by_cases drawn : lines.any (fun shown => decide (shown.key = own)) = true
    · rw [if_pos drawn] at held
      exact absurd drawn held
    · rw [if_neg drawn]

theorem landsOn_drawn {lines : List Line} {line : Line} {own : Nat ⊕ Nat}
    (row : line.replaces = some own) {before : Line} (mem : before ∈ lines)
    (same : before.key = own) : landsOn lines line = own := by
  have drawn : lines.any (fun shown => decide (shown.key = own)) = true :=
    List.any_eq_true.mpr ⟨before, mem, by simp [same]⟩
  simp [landsOn, row, drawn]

/-- Landing keeps one line per key and draws the line. -/
theorem land_one_line_per_key (lines : List Line) (line : Line)
    (nodup : (lines.map Line.key).Nodup) :
    ((land lines line).map Line.key).Nodup ∧ line ∈ land lines line := by
  by_cases held : lines.any (fun shown => decide (shown.key = landsOn lines line)) = true
  · simp only [land, held, ↓reduceIte]
    refine ⟨?_, ?_⟩
    · rw [List.map_map, List.Nodup, List.pairwise_map]
      have pairs : (lines.filter fun shown => decide (shown.key = landsOn lines line) ||
          decide (shown.key ≠ line.key)).Pairwise (fun a b => a.key ≠ b.key) :=
        (List.pairwise_map.mp nodup).filter _
      refine pairs.imp_of_mem ?_
      intro a b memA memB differ
      have keptA : a.key = landsOn lines line ∨ a.key ≠ line.key := by
        simpa using (List.mem_filter.mp memA).2
      have keptB : b.key = landsOn lines line ∨ b.key ≠ line.key := by
        simpa using (List.mem_filter.mp memB).2
      simp only [Function.comp_apply]
      by_cases targetA : a.key = landsOn lines line <;>
        by_cases targetB : b.key = landsOn lines line
      · exact absurd (targetA.trans targetB.symm) differ
      · rw [if_pos targetA, if_neg targetB]
        exact fun same => keptB.resolve_left targetB same.symm
      · rw [if_neg targetA, if_pos targetB]
        exact keptA.resolve_left targetA
      · rw [if_neg targetA, if_neg targetB]
        exact differ
    · obtain ⟨shown, mem, same⟩ := List.any_eq_true.mp held
      have target : shown.key = landsOn lines line := of_decide_eq_true same
      exact List.mem_map.mpr
        ⟨shown, List.mem_filter.mpr ⟨mem, by simp [target]⟩, by rw [if_pos target]⟩
  · have target := landsOn_of_unheld held
    have fresh : line.key ∉ lines.map Line.key := by
      intro found
      obtain ⟨shown, mem, same⟩ := List.mem_map.mp found
      exact held (List.any_eq_true.mpr ⟨shown, mem, by simp [same, target]⟩)
    simp only [land, held, Bool.false_eq_true, ↓reduceIte]
    have perm : (lines.take (waitingFrom lines) ++ line :: lines.drop (waitingFrom lines)).Perm
        (line :: lines) := by
      refine List.perm_middle.trans ?_
      rw [List.take_append_drop]
    refine ⟨?_, perm.symm.subset (List.mem_cons_self _ _)⟩
    rw [(perm.map Line.key).nodup_iff, List.map_cons, List.nodup_cons]
    exact ⟨fresh, nodup⟩

/-- Once the session's row of a message lands, the client draws no own line for it. -/
theorem land_drops_the_own_line (lines : List Line) (line : Line) {own : Nat ⊕ Nat}
    (row : line.replaces = some own) : ∀ shown ∈ land lines line, shown.key ≠ own := by
  obtain ⟨differ, _⟩ := replaces_own row
  intro shown mem
  unfold land at mem
  split at mem
  · obtain ⟨before, kept, rfl⟩ := List.mem_map.mp mem
    by_cases same : before.key = landsOn lines line
    · rw [if_pos same]
      exact differ
    · rw [if_neg same]
      intro bad
      exact same (by rw [landsOn_drawn row (List.mem_filter.mp kept).1 bad, bad])
  · rename_i held
    have absent : ∀ before ∈ lines, before.key ≠ own := by
      intro before inLines bad
      apply held
      rw [landsOn_drawn row inLines bad]
      exact List.any_eq_true.mpr ⟨before, inLines, by simp [bad]⟩
    rw [List.mem_append, List.mem_cons] at mem
    rcases mem with front | rfl | back
    · exact absent shown (List.mem_of_mem_take front)
    · exact differ
    · exact absent shown (List.mem_of_mem_drop back)

/-- Reading the session again keeps every own line its rows do not hold. -/
theorem reopen_keeps_unpublished_own_lines {rows lines : List Line} {shown : Line}
    (mem : shown ∈ lines) (own : shown.isOwn = true)
    (unheld : rows.any (fun row => decide (row.replaces = some shown.key)) = false) :
    shown ∈ reopen rows lines :=
  List.mem_append_right _ (List.mem_filter.mpr ⟨mem, by simp [own, unheld]⟩)

/-! ### Conformance cases -/

def statusToken : Status → String
  | .pending => "pending"
  | .confirmed => "confirmed"
  | .failed => "failed"
  | .discarded => "discarded"

def viewTokenString : ViewToken → String
  | .sending => "sending"
  | .delivered => "delivered"
  | .failed => "failed"
  | .hidden => "hidden"

def allStatuses : List Status := [.pending, .confirmed, .failed, .discarded]

def viewCasesJson : Json :=
  toJson (allStatuses.flatMap fun status => [false, true].flatMap fun mailbox =>
    [false, true].map fun refused =>
    let shown := view status mailbox refused
    Json.mkObj [("status", toJson (statusToken status)), ("mailbox", toJson mailbox),
      ("refused", toJson refused),
      ("view", toJson (viewTokenString shown.shown)), ("retry", toJson shown.retry),
      ("discard", toJson shown.discard), ("blocksComposer", toJson shown.blocksComposer)])

def rowCasesJson : Json :=
  toJson (allStatuses.flatMap fun status => [false, true].flatMap fun mailbox =>
    [false, true].map fun observed =>
      Json.mkObj [("status", toJson (statusToken status)), ("mailbox", toJson mailbox),
        ("observed", toJson observed),
        ("row", match keptRow status mailbox observed with
          | some token => toJson (viewTokenString token)
          | none => Json.null)])

def actionJson : Action → Json
  | .compose id => Json.mkObj [("kind", toJson "compose"), ("id", toJson id)]
  | .commit id => Json.mkObj [("kind", toJson "commit"), ("id", toJson id)]
  | .refuse id => Json.mkObj [("kind", toJson "refuse"), ("id", toJson id)]
  | .drop id => Json.mkObj [("kind", toJson "drop"), ("id", toJson id)]
  | .save id => Json.mkObj [("kind", toJson "save"), ("id", toJson id)]
  | .loseReply id ok => Json.mkObj [("kind", toJson "loseReply"), ("id", toJson id), ("ok", toJson ok)]
  | .receive id ok => Json.mkObj [("kind", toJson "receive"), ("id", toJson id), ("ok", toJson ok)]
  | .timeout id => Json.mkObj [("kind", toJson "timeout"), ("id", toJson id)]
  | .retry id => Json.mkObj [("kind", toJson "retry"), ("id", toJson id)]
  | .resend id => Json.mkObj [("kind", toJson "resend"), ("id", toJson id)]
  | .discard id => Json.mkObj [("kind", toJson "discard"), ("id", toJson id)]
  | .observe id => Json.mkObj [("kind", toJson "observe"), ("id", toJson id)]

/-- The actions on one message `1` the generated traces explore. -/
def traceActions : List Action :=
  [.compose 1, .commit 1, .refuse 1, .drop 1, .loseReply 1 true, .loseReply 1 false,
   .receive 1 true, .receive 1 false, .timeout 1, .retry 1, .discard 1, .observe 1]

/-- With the saved send, which only the desktop has; its traces are the ones
with a `save`. -/
def savedTraceActions : List Action := traceActions ++ [.save 1, .resend 1]

/-- Every enabled trace of `depth` of `actions` from `s`, with its end state. -/
def traces (actions : List Action) : Nat → State → List (List Action × State)
  | 0, s => [([], s)]
  | depth + 1, s =>
    ([], s) :: actions.flatMap fun action =>
      match step s action with
      | none => []
      | some s' => (traces actions depth s').map fun (rest, final) => (action :: rest, final)

/-- Generated traces: every enabled sequence of up to `traceDepth` actions on
one message, with the message's status, its payload and the runtime's turn
count after each action. -/
def traceDepth : Nat := 7

def snapshotJson (s : State) : Json :=
  Json.mkObj [
    ("status", match statusOf s.messages 1 with
      | some status => toJson (statusToken status)
      | none => Json.null),
    ("payload", toJson ((s.messages.find? (·.id = 1)).map (·.payload) |>.getD false)),
    ("turns", toJson (s.turns.count 1)),
    ("wire", toJson (s.wire.count 1)),
    ("retryOffered", toJson (step s (.retry 1)).isSome)]

def replay : State → List Action → List Json
  | _, [] => []
  | s, action :: rest =>
    match step s action with
    | none => []
    | some s' => snapshotJson s' :: replay s' rest

def maximalTraces (actions : List Action) : List (List Action) :=
  ((traces actions traceDepth init).filter fun (trace, _) =>
    trace.length = traceDepth ∨
      actions.all fun action => (step (trace.foldl (fun s a => (step s a).getD s) init) action).isNone).map (·.1)

def traceCasesJson (traces : List (List Action)) : Json :=
  toJson (traces.map fun actions =>
    Json.mkObj [("actions", toJson (actions.map actionJson)),
      ("after", toJson (replay init actions))])

def endingToken : Ending → String
  | .interrupted => "interrupted"
  | .failed => "failed"
  | .expired => "expired"
  | .replaced => "replaced"
  | .removed => "removed"

def ownLineCasesJson : Json :=
  toJson (allStatuses.flatMap fun status => [false, true].flatMap fun published =>
    [none, some Ending.interrupted, some .failed, some .expired, some .replaced,
      some .removed].flatMap fun ended => [false, true].map fun listed =>
    Json.mkObj [("status", toJson (statusToken status)), ("published", toJson published),
      ("ended", toJson (ended.map endingToken)), ("listed", toJson listed),
      ("strip", toJson (inStrip status published ended listed)),
      ("line", match ownLine status published ended listed with
        | some (.view token) => Json.mkObj [("view", toJson (viewTokenString token))]
        | some (.ended ending) => Json.mkObj [("ended", toJson (endingToken ending))]
        | none => Json.null)])

def workingCasesJson : Json :=
  toJson ([false, true].flatMap fun turn =>
    [[], [Status.pending], [.confirmed], [.failed], [.discarded], [.failed, .pending],
      [.confirmed, .failed]].map fun statuses =>
      Json.mkObj [("turn", toJson turn), ("statuses", toJson (statuses.map statusToken)),
        ("working", toJson (working turn statuses))])

def replyToken : Reply → String
  | .turn => "turn"
  | .accepted => "accepted"

def replyCasesJson : Json :=
  toJson ([none, some 1, some 2].flatMap fun followed => [false, true].map fun queued =>
    Json.mkObj [("followed", toJson followed), ("queued", toJson queued), ("id", toJson (1 : Nat)),
      ("reply", toJson (replyToken (replyOf followed queued 1)))])

def followCasesJson : Json :=
  toJson ([false, true].flatMap fun answered => [false, true].map fun accepted =>
    Json.mkObj [("answered", toJson answered), ("accepted", toJson accepted),
      ("follows", toJson (followsTurn answered accepted))])

def lineJson : Line → Json
  | .own id text => Json.mkObj [("kind", toJson "own"), ("id", toJson id), ("text", toJson text)]
  | .told item request text => Json.mkObj [("kind", toJson "told"), ("item", toJson item),
      ("request", toJson request), ("text", toJson text)]

def linesJson (lines : List Line) : Json := toJson (lines.map lineJson)

/-- Every list of at most `n` lines from `alphabet` with one line per key. -/
def transcripts (alphabet : List Line) : Nat → List (List Line)
  | 0 => [[]]
  | n + 1 => [] :: (transcripts alphabet n).flatMap fun lines =>
      (alphabet.filter fun line => !lines.any (fun shown => decide (shown.key = line.key))).map
        (· :: lines)

/-- Transcripts of own lines, rows and other told lines, two of them of equal text; item 2
carries a turn's live text. -/
def caseLines : List Line :=
  [.own 1 0, .own 2 0, .told 1 (some 1) 0, .told 2 none 0, .told 3 (some 3) 0]

/-- Rows of an own line's message, one under the item of the live text and one under a fresh
item, a row read again, and other told lines. -/
def landedLines : List Line :=
  [.told 1 (some 1) 1, .told 2 (some 2) 0, .told 4 (some 1) 0, .told 3 (some 3) 1,
   .told 2 none 1, .told 5 none 0]

def landCasesJson : Json :=
  toJson ((transcripts caseLines 3).flatMap fun lines =>
    landedLines.map fun line =>
      Json.mkObj [("lines", linesJson lines), ("line", lineJson line),
        ("after", linesJson (land lines line))])

def reopenCasesJson : Json :=
  toJson ((transcripts [.told 1 (some 1) 1, .told 4 (some 2) 0, .told 2 none 0] 2).flatMap
    fun rows => (transcripts caseLines 3).map fun lines =>
      Json.mkObj [("rows", linesJson rows), ("lines", linesJson lines),
        ("after", linesJson (reopen rows lines))])

def casesJson : String :=
  (Json.mkObj [("views", viewCasesJson), ("rows", rowCasesJson),
    ("traces", traceCasesJson (maximalTraces traceActions)),
    ("savedTraces", traceCasesJson ((maximalTraces savedTraceActions).filter (·.contains (.save 1)))),
    ("ownLines", ownLineCasesJson), ("workings", workingCasesJson),
    ("lands", landCasesJson), ("reopens", reopenCasesJson), ("replies", replyCasesJson),
    ("follows", followCasesJson)]).compress

/-- Whether a question observed at its node is settled: its answer document is
present (`answered`), or its asker withdrew it (`withdrawn`). A status that
says answered without the document settles nothing: an answer arrives only as
its own document, and the status is the asker's to keep. -/
def questionSettled (answered withdrawn : Bool) : Bool :=
  answered || withdrawn

/-- Whether this client's kept answer to a question retires, so the question
may be offered again only as a new answer. `confirmed`: the runtime took the
answer's send. `sameClient`: the client reading now is the one that sent it.
`bound`: the kept answer names its question as its source and names a node,
an Agent and a session. `same`: the question read at its node is that one,
on the same node and session, routed to the same Agent. `settled`: what
`questionSettled` says of it. Absence from the listed questions is no
observation: only an exact read of the question at its node retires an
answer. -/
def answerRetires (confirmed sameClient bound same settled : Bool) : Bool :=
  confirmed && sameClient && bound && same && settled

/-- Whether this client's kept answer is released because the exact read of
its question at its node holds no such question (`absent`). An answer
confirmed before questions moved to core names a mailbox item, which is never
a question, so no read could retire it. `confirmed`, `sameClient` and `bound`
are as for `answerRetires`. A failed read is no observation and releases
nothing. -/
def answerReleased (confirmed sameClient bound absent : Bool) : Bool :=
  confirmed && sameClient && bound && absent

theorem a_held_question_releases_nothing (confirmed sameClient bound : Bool) :
    answerReleased confirmed sameClient bound false = false := by
  cases confirmed <;> cases sameClient <;> cases bound <;> rfl

theorem another_clients_answer_is_not_released (confirmed bound absent : Bool) :
    answerReleased confirmed false bound absent = false := by
  cases confirmed <;> rfl

theorem an_unsettled_question_keeps_its_answer (confirmed sameClient bound same : Bool) :
    answerRetires confirmed sameClient bound same false = false := by
  cases confirmed <;> cases sameClient <;> cases bound <;> cases same <;> rfl

theorem an_unconfirmed_answer_is_kept (sameClient bound same settled : Bool) :
    answerRetires false sameClient bound same settled = false := rfl

theorem a_withdrawn_question_settles (answered : Bool) :
    questionSettled answered true = true := by
  cases answered <;> rfl

end ClientOptimisticSend
