import Proofs.Session.Question.State

namespace Question.Reply

/-- What the claim of a request observes about it. `authenticated` is core's
verification of the request's receipt signature and `signer` its admission
signer. `sourceDocId` is the document the request replies to. The claim
reads no clock: a core question has no deadline. -/
structure Claimed where
  requestDocId : String
  sourceDocId : Option String
  nodeDid : String
  agentDid : String
  sessionId : String
  signer : String
  interactive : Bool
  authenticated : Bool
  deriving DecidableEq, Repr

/-- Decision: the claim of a request concerns a question only when the
request is interactive and its source document is a question. `source` is the
question stored under the request's source document ID, `none` when that
document is not a question. A background request, a request with no source
and a request whose source is not a question are not replies to a question:
the claim leaves them alone, neither admitting nor refusing them. -/
def target? (claimed : Claimed) (source : Option Record) : Option Record :=
  if claimed.interactive && claimed.sourceDocId.isSome then source else none

/-- The answer a claimed reply creates: the signer answers, in the claimed
request. -/
def answerOf (claimed : Claimed) (question : Filed) : Answer :=
  { questionDocId := question.docId
    answererDid := claimed.signer
    replyRequestDocId := some claimed.requestDocId }

/-- The question already holds this request's answer: the claim is a replay. -/
def replay (claimed : Claimed) (record : Record) : Bool :=
  decide (record.answers = [answerOf claimed record.question])

/-- Decision: the reply reaches the question it names. It is authenticated,
names a request, and arrives on the question's node, for the Agent and in the
session the question was asked from. A question without an origin takes no
session reply. -/
def routed (claimed : Claimed) (question : Filed) : Bool :=
  claimed.authenticated && claimed.requestDocId != "" &&
    claimed.nodeDid == question.nodeDid &&
    match question.origin with
    | none => false
    | some origin =>
        claimed.agentDid == origin.replyAgentDid && claimed.sessionId == origin.sessionId

inductive Refusal where
  | unrouted
  | accessUnavailable
  | asker
  | notRecipient
  | notAccepted
  | closed
  deriving DecidableEq, Repr

inductive Outcome where
  | untouched
  | refused (reason : Refusal)
  | unchanged
  | answered (record : Record)
  deriving DecidableEq, Repr

/-- Decision: the claim of a reply to a question. `signerMayAnswer` is core's
observation of whether the request's signer, not the claiming Agent, holds
`answer` on the question; `none` is an unavailable observation, which is
neither a denial nor a grant. The claim transaction runs as the Agent, which
owns the question; the signer's permission is this separate observation.
`accepted` is core's observation that the reply's response names this
question as filed, that the question accepts it (`Question.accepts`), and
that the signed request content is that response's rendering.

The asker never answers its own question: as the question's owner it holds
every permission on it, so the claim refuses a signer equal to `askerDid`
before it consults `answer`.

The claim is the only place `answer` is observed. Submit reads the question
as the signer and refuses early what the claim would refuse; that is a
courtesy, never the authority.

A first answer is admitted for a routed, accepted reply whose signer holds
`answer`, and `step?` creates it together with the answered status. A replay
of the claimed request changes nothing and consults no permission, so a later
revocation does not retract an admitted claim. Any other answer to an
answered or withdrawn question is refused: the first valid answer wins. -/
def claim (claimed : Claimed) (source : Option Record) (signerMayAnswer : Option Bool)
    (accepted : Bool) : Outcome :=
  match target? claimed source with
  | none => .untouched
  | some record =>
      if !routed claimed record.question then .refused .unrouted
      else if claimed.signer == record.question.askerDid then .refused .asker
      else if replay claimed record then .unchanged
      else match signerMayAnswer with
        | none => .refused .accessUnavailable
        | some false => .refused .notRecipient
        | some true =>
            if !accepted then .refused .notAccepted
            else match step? record (.answer (answerOf claimed record.question)) with
              | none => .refused .closed
              | some next => .answered next

theorem inapplicable_claim_does_nothing (claimed : Claimed) (source : Option Record)
    (signerMayAnswer : Option Bool) (accepted : Bool)
    (h : claimed.interactive = false ∨ claimed.sourceDocId = none ∨ source = none) :
    claim claimed source signerMayAnswer accepted = .untouched := by
  rcases h with h | h | h <;> simp [claim, target?, h]

theorem answered_claim_is_admitted (claimed : Claimed) (source : Option Record)
    (signerMayAnswer : Option Bool) (accepted : Bool) (next : Record)
    (h : claim claimed source signerMayAnswer accepted = .answered next) :
    ∃ record, source = some record ∧ claimed.interactive = true ∧
      routed claimed record.question = true ∧ signerMayAnswer = some true ∧
      accepted = true ∧ record.question.status = .open ∧
      next = { question := { record.question with status := .answered },
               answers := [answerOf claimed record.question] } := by
  unfold claim at h
  cases htarget : target? claimed source with
  | none => simp [htarget] at h
  | some record =>
    simp only [htarget] at h
    have hsource : source = some record ∧ claimed.interactive = true := by
      unfold target? at htarget
      split at htarget
      · rename_i hif
        simp only [Bool.and_eq_true] at hif
        exact ⟨htarget, hif.1⟩
      · simp at htarget
    by_cases hrouted : routed claimed record.question = true
    · simp only [hrouted, Bool.not_true, Bool.false_eq_true, if_false] at h
      by_cases hasker : (claimed.signer == record.question.askerDid) = true
      · simp [hasker] at h
      simp only [hasker, Bool.false_eq_true, if_false] at h
      by_cases hreplay : replay claimed record = true
      · simp [hreplay] at h
      · simp only [hreplay, Bool.false_eq_true, if_false] at h
        cases signerMayAnswer with
        | none => simp at h
        | some allowed =>
          cases allowed with
          | false => simp at h
          | true =>
            simp only at h
            cases accepted with
            | false => simp at h
            | true =>
            simp only [Bool.not_true, Bool.false_eq_true, if_false] at h
            have hdoc : (answerOf claimed record.question).questionDocId = record.question.docId := rfl
            cases hs : record.question.status with
            | «open» =>
              rw [first_answer_answers record _ hs hdoc] at h
              cases h
              exact ⟨record, hsource.1, hsource.2, hrouted, rfl, rfl, hs, rfl⟩
            | answered =>
              have hother : record.answers ≠ [answerOf claimed record.question] := by
                simpa [replay] using hreplay
              rw [a_second_answer_is_refused record _ hs hother] at h
              simp at h
            | withdrawn =>
              rw [withdrawn_is_final record _ hs] at h
              simp at h
    · simp [hrouted] at h

theorem first_answer_is_created_with_the_answered_status (claimed : Claimed) (record : Record)
    (hinteractive : claimed.interactive = true) (hsourced : claimed.sourceDocId.isSome = true)
    (hrouted : routed claimed record.question = true)
    (hasker : (claimed.signer == record.question.askerDid) = false)
    (hconsistent : record.consistent = true)
    (hopen : record.question.status = .open) :
    claim claimed (some record) (some true) true =
      .answered { question := { record.question with status := .answered },
                  answers := [answerOf claimed record.question] } := by
  have hempty : record.answers = [] := by
    simp only [Record.consistent, hopen, Bool.and_eq_true] at hconsistent
    simpa using hconsistent.2
  have hfresh : replay claimed record = false := by simp [replay, hempty]
  simp [claim, target?, hinteractive, hsourced, hrouted, hasker, hfresh,
    first_answer_answers record (answerOf claimed record.question) hopen rfl]

theorem replay_changes_nothing (claimed : Claimed) (record : Record)
    (signerMayAnswer : Option Bool) (accepted : Bool)
    (hinteractive : claimed.interactive = true) (hsourced : claimed.sourceDocId.isSome = true)
    (hrouted : routed claimed record.question = true)
    (hasker : (claimed.signer == record.question.askerDid) = false)
    (hheld : record.answers = [answerOf claimed record.question]) :
    claim claimed (some record) signerMayAnswer accepted = .unchanged := by
  simp [claim, target?, hinteractive, hsourced, hrouted, hasker, replay, hheld]

theorem a_second_answer_is_refused (claimed : Claimed) (record : Record)
    (signerMayAnswer : Option Bool) (accepted : Bool)
    (hinteractive : claimed.interactive = true) (hsourced : claimed.sourceDocId.isSome = true)
    (hanswered : record.question.status = .answered)
    (hother : record.answers ≠ [answerOf claimed record.question]) :
    ∃ reason, claim claimed (some record) signerMayAnswer accepted = .refused reason := by
  have hfresh : replay claimed record = false := by simpa [replay] using hother
  by_cases hrouted : routed claimed record.question = true
  · by_cases hasker : (claimed.signer == record.question.askerDid) = true
    · exact ⟨.asker, by simp [claim, target?, hinteractive, hsourced, hrouted, hasker]⟩
    have hasker : (claimed.signer == record.question.askerDid) = false := by simpa using hasker
    cases signerMayAnswer with
    | none => exact ⟨.accessUnavailable, by
        simp [claim, target?, hinteractive, hsourced, hrouted, hasker, hfresh]⟩
    | some allowed =>
      cases allowed with
      | false => exact ⟨.notRecipient, by
          simp [claim, target?, hinteractive, hsourced, hrouted, hasker, hfresh]⟩
      | true =>
        cases accepted with
        | false =>
          exact ⟨.notAccepted, by
            simp [claim, target?, hinteractive, hsourced, hrouted, hasker, hfresh]⟩
        | true =>
          exact ⟨.closed, by
            simp [claim, target?, hinteractive, hsourced, hrouted, hasker, hfresh,
              Question.a_second_answer_is_refused record _ hanswered hother]⟩
  · exact ⟨.unrouted, by simp [claim, target?, hinteractive, hsourced, hrouted]⟩

theorem a_signer_who_may_not_answer_is_refused (claimed : Claimed) (record : Record)
    (hinteractive : claimed.interactive = true) (hsourced : claimed.sourceDocId.isSome = true)
    (hrouted : routed claimed record.question = true) (hasker : (claimed.signer == record.question.askerDid) = false)
    (hfresh : replay claimed record = false)
    (accepted : Bool) :
    claim claimed (some record) (some false) accepted = .refused .notRecipient := by
  simp [claim, target?, hinteractive, hsourced, hrouted, hasker, hfresh]

theorem a_response_the_question_does_not_accept_is_refused (claimed : Claimed) (record : Record)
    (hinteractive : claimed.interactive = true) (hsourced : claimed.sourceDocId.isSome = true)
    (hrouted : routed claimed record.question = true) (hasker : (claimed.signer == record.question.askerDid) = false)
    (hfresh : replay claimed record = false) :
    claim claimed (some record) (some true) false = .refused .notAccepted := by
  simp [claim, target?, hinteractive, hsourced, hrouted, hasker, hfresh]

theorem an_unavailable_observation_is_refused (claimed : Claimed) (record : Record)
    (hinteractive : claimed.interactive = true) (hsourced : claimed.sourceDocId.isSome = true)
    (hrouted : routed claimed record.question = true) (hasker : (claimed.signer == record.question.askerDid) = false)
    (hfresh : replay claimed record = false)
    (accepted : Bool) :
    claim claimed (some record) none accepted = .refused .accessUnavailable := by
  simp [claim, target?, hinteractive, hsourced, hrouted, hasker, hfresh]

theorem the_asker_never_answers_its_own_question (claimed : Claimed) (record : Record)
    (signerMayAnswer : Option Bool) (accepted : Bool)
    (hinteractive : claimed.interactive = true) (hsourced : claimed.sourceDocId.isSome = true)
    (hrouted : routed claimed record.question = true)
    (hasker : claimed.signer = record.question.askerDid) :
    claim claimed (some record) signerMayAnswer accepted = .refused .asker := by
  simp [claim, target?, hinteractive, hsourced, hrouted, hasker]

theorem another_session_is_refused (claimed : Claimed) (record : Record) (origin : Origin)
    (signerMayAnswer : Option Bool) (accepted : Bool)
    (hinteractive : claimed.interactive = true) (hsourced : claimed.sourceDocId.isSome = true)
    (horigin : record.question.origin = some origin) (hsession : claimed.sessionId ≠ origin.sessionId) :
    claim claimed (some record) signerMayAnswer accepted = .refused .unrouted := by
  have hrouted : routed claimed record.question = false := by
    simp [routed, horigin, hsession]
  simp [claim, target?, hinteractive, hsourced, hrouted]

theorem a_question_without_origin_takes_no_reply (claimed : Claimed) (record : Record)
    (signerMayAnswer : Option Bool) (accepted : Bool)
    (hinteractive : claimed.interactive = true) (hsourced : claimed.sourceDocId.isSome = true)
    (horigin : record.question.origin = none) :
    claim claimed (some record) signerMayAnswer accepted = .refused .unrouted := by
  have hrouted : routed claimed record.question = false := by simp [routed, horigin]
  simp [claim, target?, hinteractive, hsourced, hrouted]

theorem an_answered_claim_keeps_the_record_consistent (claimed : Claimed) (record next : Record)
    (signerMayAnswer : Option Bool) (accepted : Bool) (hconsistent : record.consistent = true)
    (h : claim claimed (some record) signerMayAnswer accepted = .answered next) :
    next.consistent = true := by
  obtain ⟨found, hfound, _, _, _, _, hopen, hnext⟩ :=
    answered_claim_is_admitted claimed (some record) signerMayAnswer accepted next h
  cases hfound
  exact step_preserves_consistency record next (.answer (answerOf claimed record.question))
    hconsistent (by rw [first_answer_answers record (answerOf claimed record.question) hopen rfl,
      hnext])

end Question.Reply
