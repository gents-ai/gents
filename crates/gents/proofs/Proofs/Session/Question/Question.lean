import Proofs.Session.Question.State

namespace Question

/-- What a core question's validity depends on. Options are named by their
position: `prompts` holds each offered option's editable prompt, and
`recommendedOrder` lists positions. The question's own prompt, option labels
and unique option ids are checked by the protocol type and do not change a
decision here.

External premise: blank means empty once whitespace is trimmed; the cases use
ASCII text only, where this trim and the protocol type's agree. -/
structure Shape where
  optional : Bool
  multiSelect : Bool
  freeText : Bool
  prompts : List (Option String)
  recommendedOrder : Option (List Nat)
  deriving DecidableEq, Repr

namespace Shape

def optionCount (shape : Shape) : Nat := shape.prompts.length

/-- Decision: a question offers two to four options, or no options and free
text. -/
def choicesValid (shape : Shape) : Bool :=
  (2 ≤ shape.optionCount && shape.optionCount ≤ 4) ||
    (shape.optionCount == 0 && shape.freeText)

/-- Decision: an option's prompt is editable decision text, never a worker or
permission receipt. It needs a single choice, free text, and text that is not
blank. -/
def promptAllowed (shape : Shape) : Option String → Bool
  | none => true
  | some text => text.trim != "" && shape.freeText && !shape.multiSelect

/-- Decision: a suggested order ranks every offered option exactly once, and
only a multi-select question has one. It does not select or submit an
answer. -/
def orderAllowed (shape : Shape) : Bool :=
  match shape.recommendedOrder with
  | none => true
  | some ranks =>
      shape.multiSelect && shape.optionCount > 0 && ranks.length == shape.optionCount &&
        ranks.all (· < shape.optionCount) && decide ranks.Nodup

def valid (shape : Shape) : Bool :=
  shape.choicesValid && shape.prompts.all shape.promptAllowed && shape.orderAllowed

end Shape

/-- A person's response: an explicit Skip, or `selected` distinct offered
options with or without non-blank free text. -/
structure Response where
  skip : Bool
  selected : Nat
  text : Bool
  deriving DecidableEq, Repr

/-- Decision: Skip is an explicit response to an optional question, never a
default selection or a consequence of silence, and carries nothing else. An
answer selects at most one option unless the question is multi-select, uses
free text only where the question takes it, and is not empty. -/
def accepts (shape : Shape) (response : Response) : Bool :=
  shape.valid &&
    if response.skip then shape.optional && response.selected == 0 && !response.text
    else (!response.text || shape.freeText) &&
      (response.selected ≤ 1 || shape.multiSelect) &&
      response.selected ≤ shape.optionCount &&
      (response.selected > 0 || response.text)

/-- Decision: a required question holds only the automatic continuation of
the request that asked it, once that request completed, and only while it is
open. An optional question, another request, unfinished or cancelled work and
an answered or withdrawn question hold nothing. Showing a question grants no
access. -/
def awaitingAnswer (shape : Shape) (status : Status) (sameRequest completed : Bool) : Bool :=
  shape.valid && !shape.optional && status == .open && sameRequest && completed

theorem optional_does_not_hold_work (shape : Shape) (status : Status)
    (sameRequest completed : Bool) (h : shape.optional = true) :
    awaitingAnswer shape status sameRequest completed = false := by
  simp [awaitingAnswer, h]

theorem a_closed_question_does_not_hold_work (shape : Shape) (status : Status)
    (sameRequest completed : Bool) (h : status.terminal = true) :
    awaitingAnswer shape status sameRequest completed = false := by
  cases status <;> simp_all [awaitingAnswer, Status.terminal]

theorem another_request_does_not_hold_work (shape : Shape) (status : Status) (completed : Bool) :
    awaitingAnswer shape status false completed = false := by
  simp [awaitingAnswer]

theorem unfinished_or_cancelled_does_not_hold_work (shape : Shape) (status : Status)
    (sameRequest : Bool) :
    awaitingAnswer shape status sameRequest false = false := by
  simp [awaitingAnswer]

theorem an_invalid_question_accepts_nothing (shape : Shape) (response : Response)
    (h : shape.valid = false) : accepts shape response = false := by
  simp [accepts, h]

theorem required_rejects_skip (shape : Shape) (selected : Nat) (text : Bool)
    (h : shape.optional = false) : accepts shape ⟨true, selected, text⟩ = false := by
  simp [accepts, h]

theorem skip_carries_no_selection (shape : Shape) (selected : Nat) (text : Bool)
    (h : 0 < selected) : accepts shape ⟨true, selected, text⟩ = false := by
  simp [accepts]
  omega

theorem skip_carries_no_text (shape : Shape) (selected : Nat) :
    accepts shape ⟨true, selected, true⟩ = false := by
  simp [accepts]

theorem silence_is_not_an_answer (shape : Shape) : accepts shape ⟨false, 0, false⟩ = false := by
  simp [accepts]

theorem single_select_takes_one_option (shape : Shape) (selected : Nat) (text : Bool)
    (hsingle : shape.multiSelect = false) (hmany : 1 < selected) :
    accepts shape ⟨false, selected, text⟩ = false := by
  simp [accepts, hsingle]
  omega

theorem a_prompt_needs_single_choice_and_free_text (shape : Shape) (text : String)
    (h : shape.multiSelect = true ∨ shape.freeText = false) :
    shape.promptAllowed (some text) = false := by
  rcases h with h | h <;> simp [Shape.promptAllowed, h]

theorem a_blank_prompt_is_refused (shape : Shape) : shape.promptAllowed (some " ") = false := by
  have blank : " ".trim = "" := by native_decide
  simp [Shape.promptAllowed, blank]

theorem an_order_needs_multi_select (shape : Shape) (ranks : List Nat)
    (hsingle : shape.multiSelect = false) (hordered : shape.recommendedOrder = some ranks) :
    shape.valid = false := by
  simp [Shape.valid, Shape.orderAllowed, hsingle, hordered]

/-- What the `ask` tool decides before it looks up whom the question goes
to. -/
inductive AskDecision where
  | file
  | noRequest
  | withheld
  | blankTitle
  | invalidQuestion
  | notTheAsker
  deriving DecidableEq, Repr

/-- Decision: `ask` files a question only inside an admitted request, when ask
is not withheld for that request, under a title that is not blank, for a valid
question, and only when the tool writes as the Agent that request runs. The
first check that fails names the refusal. A question filed outside a request
has no session to be answered in, and one filed under another identity names an
asker that did not ask. -/
def askDecision (admitted withheld titleBlank questionValid asAsker : Bool) : AskDecision :=
  if !admitted then .noRequest
  else if withheld then .withheld
  else if titleBlank then .blankTitle
  else if !questionValid then .invalidQuestion
  else if !asAsker then .notTheAsker
  else .file

theorem ask_needs_an_admitted_request (withheld titleBlank questionValid asAsker : Bool) :
    askDecision false withheld titleBlank questionValid asAsker = .noRequest := by
  rfl

theorem withheld_ask_is_refused (titleBlank questionValid asAsker : Bool) :
    askDecision true true titleBlank questionValid asAsker = .withheld := by
  rfl

theorem a_blank_title_is_never_asked (questionValid asAsker : Bool) :
    askDecision true false true questionValid asAsker = .blankTitle := by
  rfl

theorem only_the_asking_agent_asks (admitted withheld titleBlank questionValid : Bool) :
    askDecision admitted withheld titleBlank questionValid false ≠ .file := by
  cases admitted <;> cases withheld <;> cases titleBlank <;> cases questionValid <;> decide

theorem ask_files_only_when_every_check_holds
    (admitted withheld titleBlank questionValid asAsker : Bool) :
    askDecision admitted withheld titleBlank questionValid asAsker = .file ↔
      admitted = true ∧ withheld = false ∧ titleBlank = false ∧
        questionValid = true ∧ asAsker = true := by
  cases admitted <;> cases withheld <;> cases titleBlank <;> cases questionValid <;>
    cases asAsker <;> decide

end Question
