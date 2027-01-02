/-! Transport admission of enrolled peers.

The enrollment authority (`Network`, the enrollment requests, decisions,
authorization revisions and route receipts) is the only durable statement of
which peers this node talks to. The database's transport keeps everything
else: the peer's signed address record, its live sessions, the replicators
toward it with their retries, and the bar on a denied peer. One loop reads the
authority's projection and the transport's live state, and for each peer takes
the actions `decide` names. Gents stores no desired or applied route. -/

namespace PeerAdmission

/-- What the enrollment authority says of one transport peer. -/
inductive Standing where
  /-- An approved enrollment with an unexpired authorization lease names the
  peer. -/
  | member
  /-- The authority was read and names the peer, and no fresh approved
  enrollment does: its enrollment was revoked or denied, or its lease ran out
  with no revocation. -/
  | closed
  /-- The authority could not be read, so nothing is known of the peer. -/
  | unreadable
  /-- The authority was read and names no enrollment for the peer. A node that
  administers no enrollment network names no peer: it holds none, or only one
  another node administers. -/
  | unnamed
  deriving DecidableEq, Repr

/-- This process's memory of the enrollment generation it admitted the peer
for. A generation is one member's unbroken run of authorizations: each is an
active revision issued while the one before it was still fresh. A renewal is a
new request under the next sequence and continues the generation; a
revocation, or a lease that ran out before the next approval, ends it, and the
enrollment that follows starts another. The authority's signed revisions
decide this, so a generation reads the same in every process. -/
inductive Admission where
  /-- This process did not admit the peer. -/
  | absent
  /-- This process admitted the peer for the generation the authority names
  now. -/
  | current
  /-- This process admitted the peer for another generation. -/
  | superseded
  deriving DecidableEq, Repr

/-- The authorization one sequence below a member's authorization, as it
stood when that authorization was issued. -/
inductive Predecessor where
  /-- No single revision holds the sequence before. -/
  | missing
  | revoked
  /-- Active, with a lease that had run out. -/
  | lapsed
  /-- Active, with a lease still running. -/
  | fresh
  deriving DecidableEq, Repr

/-- Decision: an authorization continues its predecessor's generation only
when the predecessor was active and still fresh as it was issued. A renewal
does; the first enrollment, and one that follows a revocation or a lapse,
begins a generation. -/
def continuesGeneration : Predecessor → Bool
  | .fresh => true
  | .missing | .revoked | .lapsed => false

/-- The transport's session with the peer when the pass starts. -/
inductive Session where
  | reached
  | absent
  /-- The transport's session list could not be read. -/
  | unobserved
  deriving DecidableEq, Repr

inductive Action where
  /-- Admit the peer to the transport, which also lifts a bar. -/
  | admit
  /-- Admit the peer, then dial the address its enrollment request signed. -/
  | dial
  /-- Bar the peer, then lift the bar. -/
  | teardown
  /-- Lift the bar a teardown left. -/
  | unbar
  | rest
  deriving DecidableEq, Repr

/-- Decision: replication consent belongs to one enrollment generation. A
member's replicator is stale when this process admitted the peer for another
generation, or when it admitted nothing, the replicator is there and no
authorization of the generation has a route receipt: an administrator's add
requires a receipt (`P2pReplication.decide`), so a replicator older than the
generation's first receipt was added under an earlier generation or left by
an interrupted document push. `receipted` is read over the whole generation,
not the current authorization, so a process that restarts between a renewal
and the renewal's receipt keeps the member's replicator. -/
def staleConsent (admission : Admission) (replicating receipted : Bool) : Bool :=
  admission == .superseded || (admission == .absent && replicating && !receipted)

/-- Whether what the transport holds for the peer must go.

Decision: a peer this process admitted is torn down as soon as it stops being
a member, and a closed peer the transport still replicates toward is torn down
too: replicators are durable in the transport, so a crash between a revocation
or an expiry and its teardown leaves one for the next process to find.

Decision: an unreadable authority fails closed. A peer this process admitted
and a peer the transport replicates toward are both torn down, because the
unread authority may have closed either. The cost is that a transient read
failure, or a conflicted root, removes every replicator on the node, an
administrator's own included, and each is added again by hand once the
authority reads.

Decision: a replicator toward a peer a readable authority never named is an
administrator's own and is left alone. -/
def closes (standing : Standing) (admission : Admission) (replicating receipted : Bool) : Bool :=
  match standing with
  | .member => staleConsent admission replicating receipted
  | .closed | .unreadable => admission != .absent || replicating
  | .unnamed => admission != .absent

/-- Decision: enrollment is the only transport admission. A member is admitted
and kept connected; the loop installs no replicator, so an application
collection replicates only once an administrator adds it
(`P2pReplication.decide`).

Decision: a teardown bars the peer and then lifts the bar. External premise
(pinned DefraDB `deny_peer`, two fallible steps): it first bars the peer in
the endpoint, which ends its sessions, and then deregisters every replicator
toward it with its retry markers; a failure between the two leaves the peer
barred and still replicated toward. `allow_peer` lifts the bar and restores no
replicator. The bar is lifted because a revocation is delivered over the same
transport and the peer enrolls again by dialing in.

Decision: `barred` is this process's memory that it barred the peer and has
not yet lifted the bar. It is set before the bar and cleared only when
`allow_peer` succeeds, so a teardown that stops at any step is finished by a
later pass: `closes` still holds while the replicator or the admission
remains, and `unbar` lifts what is left. External premise: the bar lives in
the endpoint's memory, so a process that crashes loses the bar with its memory
of it.

Decision: an unobserved session is never dialed and never receipted, and
changes nothing else: teardown and the lifting of a bar do not read it.

`replicating` is read from the transport under the peer's replicator hold;
`receipted` is whether the authority holds a route receipt for any
authorization of the member's generation. -/
def decide (standing : Standing) (admission : Admission) (barred : Bool) (session : Session)
    (replicating receipted : Bool) : Action :=
  if closes standing admission replicating receipted then .teardown
  else match standing with
    | .member =>
        if session == .absent then .dial
        else if admission == .current && !barred then .rest
        else .admit
    | .closed | .unreadable | .unnamed => if barred then .unbar else .rest

/-- Decision: the route receipt (`NetworkEnrollmentRouteReceipt`) records that
a member was admitted and reached, for the authorization it names. It is
written once the transport admitted the member for its current generation and
holds a session with it, which a dial that succeeded in the same pass
establishes. It is the applied fact other owners read: the direct delivery of
an approval to its member waits for it, while a denial and a revocation are
delivered without one, and an administrator's replication add requires it. A
receipt grants nothing by itself; each reader checks that its authorization is
still current. `receipted` is whether the current authorization's receipt is
recorded. -/
def recordsReceipt (standing : Standing) (admission : Admission) (session : Session)
    (receipted : Bool) : Bool :=
  standing == .member && admission == .current && session == .reached && !receipted

/-- This process's memory and the transport's state for one peer. -/
structure Peer where
  admission : Admission
  barred : Bool
  session : Session
  replicating : Bool
  deriving DecidableEq, Repr

/-- The effect of an action that succeeded. An action that fails is retried by
the next pass from whatever it left. -/
def applied (peer : Peer) : Action → Peer
  | .admit => { peer with admission := .current, barred := false }
  | .dial => { peer with admission := .current, barred := false, session := .reached }
  | .teardown =>
      { admission := .absent, barred := false, session := .absent, replicating := false }
  | .unbar => { peer with barred := false }
  | .rest => peer

def step (standing : Standing) (peer : Peer) (receipted : Bool) : Peer :=
  applied peer (decide standing peer.admission peer.barred peer.session peer.replicating receipted)

/-- One pass over a peer takes at most two actions: a member whose stale
replicator is torn down is admitted again for its current generation in the
same pass, before any receipt is written. -/
def pass (standing : Standing) (peer : Peer) (receipted : Bool) : Peer :=
  step standing (step standing peer receipted) receipted

/-- A teardown that stopped after its bar, with or without the deregistration
and with or without the loss of the admission memory. -/
def interrupted (peer : Peer) (deregistered forgotten : Bool) : Peer :=
  { admission := if forgotten then .absent else peer.admission
    barred := true
    session := .absent
    replicating := peer.replicating && !deregistered }

theorem only_a_fresh_predecessor_is_continued (predecessor : Predecessor) :
    continuesGeneration predecessor = true ↔ predecessor = .fresh := by
  cases predecessor <;> simp [continuesGeneration]

theorem only_a_member_is_admitted {standing : Standing} {admission : Admission}
    {barred : Bool} {session : Session} {replicating receipted : Bool}
    (h : decide standing admission barred session replicating receipted = .admit ∨
      decide standing admission barred session replicating receipted = .dial) :
    standing = .member := by
  cases standing <;> cases admission <;> cases barred <;> cases session <;>
    cases replicating <;> cases receipted <;> simp [decide, closes, staleConsent] at h ⊢

theorem a_receipted_member_of_this_generation_is_never_torn_down (barred : Bool)
    (session : Session) (replicating : Bool) :
    decide .member .current barred session replicating true ≠ .teardown ∧
      decide .member .absent barred session replicating true ≠ .teardown := by
  cases barred <;> cases session <;> cases replicating <;> simp [decide, closes, staleConsent]

/-- A renewal keeps the member's replicator: in the process that admitted the
member, and in a later process once the generation was receipted. -/
theorem a_renewal_keeps_consent (admission : Admission) (barred : Bool) (session : Session)
    (replicating receipted : Bool) (h : admission = .current ∨ (admission = .absent ∧ receipted)) :
    decide .member admission barred session replicating receipted ≠ .teardown := by
  rcases h with rfl | ⟨rfl, rfl⟩ <;> cases barred <;> cases session <;> cases replicating <;>
    first | (cases receipted <;> simp [decide, closes, staleConsent])
          | simp [decide, closes, staleConsent]

theorem a_new_generation_drops_old_consent (barred : Bool) (session : Session)
    (replicating receipted : Bool) :
    decide .member .superseded barred session replicating receipted = .teardown ∧
      decide .member .absent barred session true false = .teardown := by
  cases barred <;> cases session <;> cases replicating <;> cases receipted <;>
    simp [decide, closes, staleConsent]

theorem an_admission_does_not_outlive_its_enrollment {standing : Standing}
    {admission : Admission} (h : standing ≠ .member) (admitted : admission ≠ .absent)
    (barred : Bool) (session : Session) (replicating receipted : Bool) :
    decide standing admission barred session replicating receipted = .teardown := by
  cases standing <;> cases admission <;> simp [decide, closes] at h admitted ⊢

theorem a_closed_or_unread_peer_keeps_no_replicator {standing : Standing}
    (h : standing = .closed ∨ standing = .unreadable) (admission : Admission) (barred : Bool)
    (session : Session) (receipted : Bool) :
    decide standing admission barred session true receipted = .teardown := by
  rcases h with rfl | rfl <;> cases admission <;> simp [decide, closes]

theorem an_unnamed_peers_replicator_is_left_alone (session : Session)
    (replicating receipted : Bool) :
    decide .unnamed .absent false session replicating receipted = .rest := by
  simp [decide, closes]

theorem a_disconnected_member_is_dialed (barred : Bool) (replicating : Bool) :
    decide .member .current barred .absent replicating true = .dial := by
  simp [decide, closes, staleConsent]

/-- A remembered bar is never left in place: every pass that sees it acts. -/
theorem a_remembered_bar_is_never_left (standing : Standing) (admission : Admission)
    (session : Session) (replicating receipted : Bool) :
    decide standing admission true session replicating receipted ≠ .rest := by
  cases standing <;> cases admission <;> cases session <;> cases replicating <;>
    cases receipted <;> simp [decide, closes, staleConsent]

/-- However a teardown stopped, the next pass finishes it: the peer ends with
no bar, and outside a member with no admission and no replicator. -/
theorem an_interrupted_teardown_is_finished {standing : Standing} (h : standing ≠ .member)
    (peer : Peer) (deregistered forgotten receipted : Bool) :
    let after := pass standing (interrupted peer deregistered forgotten) receipted
    after.barred = false ∧
      (standing ≠ .unnamed → after.admission = .absent ∧ after.replicating = false) := by
  rcases peer with ⟨admission, barred, session, replicating⟩
  cases standing <;> cases admission <;> cases replicating <;> cases deregistered <;>
    cases forgotten <;> cases receipted <;>
    simp [pass, step, applied, decide, closes, interrupted] at h ⊢

theorem an_unobserved_session_is_never_dialed (standing : Standing) (admission : Admission)
    (barred replicating receipted : Bool) :
    decide standing admission barred .unobserved replicating receipted ≠ .dial ∧
      recordsReceipt standing admission .unobserved receipted = false := by
  cases standing <;> cases admission <;> cases barred <;> cases replicating <;>
    cases receipted <;> simp [decide, closes, staleConsent, recordsReceipt]

/-- Teardown and the lifting of a bar do not read the session. -/
theorem teardown_does_not_read_the_session (standing : Standing) (admission : Admission)
    (barred : Bool) (session : Session) (replicating receipted : Bool) :
    (decide standing admission barred session replicating receipted = .teardown ↔
        decide standing admission barred .unobserved replicating receipted = .teardown) ∧
      (decide standing admission barred session replicating receipted = .unbar ↔
        decide standing admission barred .unobserved replicating receipted = .unbar) := by
  cases standing <;> cases admission <;> cases barred <;> cases session <;>
    cases replicating <;> cases receipted <;> simp [decide, closes, staleConsent]

/-- One successful pass settles a peer: the next finds nothing to do, so a
peer whose enrollment closed is barred once and can then dial in to learn of
it and enroll again. -/
theorem a_pass_settles (standing : Standing) (peer : Peer) (receipted : Bool) :
    let after := pass standing peer receipted
    decide standing after.admission after.barred after.session after.replicating receipted =
      .rest := by
  rcases peer with ⟨admission, barred, session, replicating⟩
  cases standing <;> cases admission <;> cases barred <;> cases session <;>
    cases replicating <;> cases receipted <;>
    simp [pass, step, applied, decide, closes, staleConsent]

theorem a_receipt_needs_a_reached_member {standing : Standing} {admission : Admission}
    {session : Session} {receipted : Bool}
    (h : recordsReceipt standing admission session receipted = true) :
    standing = .member ∧ admission = .current ∧ session = .reached ∧ receipted = false := by
  cases standing <;> cases admission <;> cases session <;> cases receipted <;>
    simp [recordsReceipt] at h ⊢

/-- After a pass over a member whose session was observed, the receipt of the
current authorization is due unless it is already recorded, and when it is the
generation's first the transport then holds no replicator older than the
generation: a first receipt is never written over stale consent. -/
theorem a_settled_member_is_receipted_once (peer : Peer)
    (generationReceipted authorizationReceipted : Bool)
    (observed : peer.session ≠ .unobserved) :
    let after := pass .member peer generationReceipted
    recordsReceipt .member after.admission after.session authorizationReceipted =
        !authorizationReceipted ∧
      (peer.admission ≠ .current → generationReceipted = false → after.replicating = false) := by
  rcases peer with ⟨admission, barred, session, replicating⟩
  cases admission <;> cases barred <;> cases session <;> cases replicating <;>
    cases generationReceipted <;> cases authorizationReceipted <;>
    simp [pass, step, applied, decide, closes, staleConsent, recordsReceipt] at observed ⊢

end PeerAdmission
