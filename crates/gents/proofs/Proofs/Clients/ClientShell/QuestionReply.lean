import Lean

namespace ClientShell.QuestionReply

/-- The question a person's request answers, as the desktop shows it beside
the reply: the source the request names, when the reply's signed evidence
names the same one. A core question's reply always carries that evidence, so a
request without it answers nothing; a mailbox item is never read as the
question a reply answers. -/
def source (person : Bool) (requestSource evidenceSource : Option String) :
    Option String :=
  if !person then none
  else match requestSource, evidenceSource with
    | some request, some evidence =>
        if !request.isEmpty && request == evidence then some request else none
    | _, _ => none

example : source true (some "q") (some "q") = some "q" := by decide
example : source true (some "q") (some "other") = none := by decide
example : source true (some "q") none = none := by decide
example : source false (some "q") (some "q") = none := by decide

end ClientShell.QuestionReply
