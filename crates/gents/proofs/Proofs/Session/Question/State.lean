import Proofs.Shared.Basic

namespace Question

/-- A question is open until the claim of a reply answers it or its creator
withdraws it; both are final. Core questions carry no deadline, so nothing
expires them and core runs no sweep. -/
inductive Status where
  | open
  | answered
  | withdrawn
  deriving DecidableEq, Repr

namespace Status

def toDefraDB : Status → String
  | .open => "open"
  | .answered => "answered"
  | .withdrawn => "withdrawn"

def fromDefraDB? : String → Option Status
  | "open" => some .open
  | "answered" => some .answered
  | "withdrawn" => some .withdrawn
  | _ => none

def terminal : Status → Bool
  | .open => false
  | .answered | .withdrawn => true

theorem fromDefraDB_toDefraDB (status : Status) :
    fromDefraDB? status.toDefraDB = some status := by
  cases status <;> rfl

theorem toDefraDB_injective (a b : Status) (h : a.toDefraDB = b.toDefraDB) : a = b := by
  cases a <;> cases b <;> simp_all [toDefraDB]

end Status

/-- Where a question came from when a session asked it: the session, the
asking request, and the Agent a reply is sent to. -/
structure Origin where
  sessionId : String
  requestId : String
  replyAgentDid : String
  deriving DecidableEq, Repr

namespace Origin

/-- Decision: the three stored origin fields name an origin only when all are
set, and no origin when all are empty. Any other mix is not a question this
owner reads, so a reply can never be routed by a partial origin. -/
def ofFields? (sessionId requestId replyAgentDid : String) : Option (Option Origin) :=
  if sessionId != "" && requestId != "" && replyAgentDid != "" then
    some (some ⟨sessionId, requestId, replyAgentDid⟩)
  else if sessionId == "" && requestId == "" && replyAgentDid == "" then some none
  else none

def complete (origin : Origin) : Bool :=
  origin.sessionId != "" && origin.requestId != "" && origin.replyAgentDid != ""

theorem complete_origin_round_trips (origin : Origin) (h : origin.complete = true) :
    ofFields? origin.sessionId origin.requestId origin.replyAgentDid = some (some origin) := by
  simp only [complete] at h
  simp [ofFields?, h]

theorem no_origin_round_trips : ofFields? "" "" "" = some none := rfl

theorem partial_origin_is_refused (sessionId requestId replyAgentDid : String)
    (hset : sessionId != "" || requestId != "" || replyAgentDid != "")
    (hunset : sessionId == "" || requestId == "" || replyAgentDid == "") :
    ofFields? sessionId requestId replyAgentDid = none := by
  unfold ofFields?
  by_cases hs : sessionId = "" <;> by_cases hr : requestId = "" <;>
    by_cases ha : replyAgentDid = "" <;> simp_all

end Origin

/-- A stored question. `addresseeDid` labels the person the filing stamped;
who may answer is decided by the `recipient` relation on the document, which
may hold several people, never by this field. -/
structure Filed where
  docId : String
  questionKey : String
  nodeDid : String
  askerDid : String
  addresseeDid : String
  origin : Option Origin
  status : Status
  deriving DecidableEq, Repr

/-- A stored answer: its own document, created once, by the transaction that
marks its question answered. `replyRequestDocId` names the signed request the
answer arrived in, when it arrived as a session reply. -/
structure Answer where
  questionDocId : String
  answererDid : String
  replyRequestDocId : Option String
  deriving DecidableEq, Repr

/-- A question and the answer documents that name it. -/
structure Record where
  question : Filed
  answers : List Answer
  deriving DecidableEq, Repr

namespace Record

/-- Status and answer documents agree: every answer names this question, an
answered question has exactly one, and an open or withdrawn one has none. -/
def consistent (record : Record) : Bool :=
  record.answers.all (·.questionDocId == record.question.docId) &&
    match record.question.status with
    | .answered => record.answers.length == 1
    | .open | .withdrawn => record.answers.isEmpty

end Record

inductive Step where
  | answer (answer : Answer)
  | withdraw
  deriving DecidableEq, Repr

/-- Decision: one transition of a question. The first answer to an open
question is created together with the answered status, so the two never
disagree. Repeating the answer the question already holds changes nothing
(a replayed claim); any other answer to an answered question is refused, so
the first valid answer wins. A withdrawn question takes nothing, and only an
open question can be withdrawn. -/
def step? (record : Record) : Step → Option Record
  | .answer answer =>
      if answer.questionDocId ≠ record.question.docId then none
      else match record.question.status with
        | .open =>
            some { question := { record.question with status := .answered }, answers := [answer] }
        | .answered => if record.answers = [answer] then some record else none
        | .withdrawn => none
  | .withdraw =>
      match record.question.status with
      | .open => some { record with question := { record.question with status := .withdrawn } }
      | .answered | .withdrawn => none

theorem step_preserves_consistency (record next : Record) (step : Step)
    (hconsistent : record.consistent = true) (hstep : step? record step = some next) :
    next.consistent = true := by
  cases step with
  | answer answer =>
    simp only [step?] at hstep
    split at hstep
    · simp at hstep
    · rename_i hdoc
      cases hs : record.question.status <;> simp only [hs] at hstep
      · cases hstep
        simp_all [Record.consistent]
      · split at hstep
        · cases hstep; exact hconsistent
        · simp at hstep
      · simp at hstep
  | withdraw =>
    simp only [step?] at hstep
    cases hs : record.question.status <;> simp only [hs] at hstep
    · cases hstep
      simp_all [Record.consistent]
    · simp at hstep
    · simp at hstep

theorem first_answer_answers (record : Record) (answer : Answer)
    (hopen : record.question.status = .open) (hdoc : answer.questionDocId = record.question.docId) :
    step? record (.answer answer) =
      some { question := { record.question with status := .answered }, answers := [answer] } := by
  simp [step?, hopen, hdoc]

theorem replayed_answer_changes_nothing (record : Record) (answer : Answer)
    (hanswered : record.question.status = .answered) (hheld : record.answers = [answer])
    (hdoc : answer.questionDocId = record.question.docId) :
    step? record (.answer answer) = some record := by
  simp [step?, hanswered, hheld, hdoc]

theorem a_second_answer_is_refused (record : Record) (answer : Answer)
    (hanswered : record.question.status = .answered) (hother : record.answers ≠ [answer]) :
    step? record (.answer answer) = none := by
  simp [step?, hanswered, hother]

theorem withdrawn_is_final (record : Record) (step : Step)
    (hwithdrawn : record.question.status = .withdrawn) :
    step? record step = none := by
  cases step <;> simp [step?, hwithdrawn]

theorem an_answered_question_cannot_be_withdrawn (record : Record)
    (hanswered : record.question.status = .answered) :
    step? record .withdraw = none := by
  simp [step?, hanswered]

/-- A step changes only the status and the answers: what was asked, of whom,
and from where stay as filed. -/
theorem step_changes_only_status (record next : Record) (step : Step)
    (hstep : step? record step = some next) :
    { next.question with status := record.question.status } = record.question := by
  cases step with
  | answer answer =>
    simp only [step?] at hstep
    split at hstep
    · simp at hstep
    · cases hs : record.question.status <;> simp only [hs] at hstep
      · cases hstep; simp [← hs]
      · split at hstep
        · cases hstep; simp [← hs]
        · simp at hstep
      · simp at hstep
  | withdraw =>
    simp only [step?] at hstep
    cases hs : record.question.status <;> simp only [hs] at hstep
    · cases hstep; simp [← hs]
    · simp at hstep
    · simp at hstep

end Question
