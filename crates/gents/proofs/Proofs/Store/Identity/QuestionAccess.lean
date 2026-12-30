import Proofs.Store.Identity.Household

namespace Identity.QuestionAccess

/-- A question and its answer are separate documents, each created by the
asking Agent, which owns them. The person asked gets a `recipient` relation on
the question for reading and answering it. Both are resources of
`Household.policy`, `questions` and `question_answers`.

Decision: answering is its own permission, `answer`, never `update`. Only the
question's owner updates it, so its stored status is written only by the
claim (answered, which creates the answer in the same transaction) and by the
asker (withdrawn); a recipient's direct write is refused, and an answered
status never stands without its answer. The answer is created in the claim
of the reply, which runs as that Agent.

Decision: in the same transaction the claim adds a `recipient` relation on
the answer for every holder of `recipient` on the question, the signer among
them, so everyone the question was put to can read the answer that closed it.
Holders added to the question after the claim are not copied. No one but the
answer's owner changes it. A payload's DID alone is not proof of a recipient.

`questions` names no parent, so a question's access does not follow its
Node, its Agent or its session: the policy gives the Node's owner, a
session's reader/replier and the Agent's administrator nothing on it.
`question_answers` binds `parent` to `questions` with create gate
`parent->update` and inherits no permission from `parent`, so only the asking
Agent (owner of the `Question`) can create an answer for it while keeping
access strictly recipient-only. -/
def resources : List Household.ResourceDefinition :=
  Household.policy.filter fun resource =>
    resource.name == "questions" || resource.name == "question_answers"

theorem the_question_resources_name_only_a_recipient :
    (resources.map (fun resource => (resource.name, resource.relations.map (·.name),
      resource.relations.all (fun relation =>
        (relation.name == "recipient" && relation.types == ["actor"] && relation.manages.isEmpty) ||
        (resource.name == "question_answers" && relation.name == "parent" &&
          relation.types == ["questions"] && relation.manages.isEmpty)),
      resource.permissions.all (fun permission => permission.parents.isEmpty),
      resource.create)) ==
      [("questions", ["recipient"], true, true, none),
       ("question_answers", ["parent", "recipient"], true, true, some ("parent", "update"))]) = true := by
  native_decide

/-- No resource outside `question_answers` names `questions`, and no resource
at all names `question_answers`, so holding a permission on a question or its
answer reaches nothing else. -/
theorem the_question_resources_reach_nothing :
    Household.policy.all (fun resource => resource.relations.all fun relation =>
      relation.types.all fun type =>
        !(type == "question_answers" || type.startsWith "question_answers->" ||
          (resource.name != "question_answers" &&
            (type == "questions" || type.startsWith "questions->")))) = true := by
  native_decide

/-- The Agent asked `user` and `partner` a question. -/
def asked : Household.State :=
  { objects := [⟨"questions", "question", "agent"⟩, ⟨"question_answers", "answer", "agent"⟩],
    relations := [⟨"questions", "question", "recipient", .actor "user"⟩,
      ⟨"questions", "question", "recipient", .actor "partner"⟩],
    enrolled := [] }

/-- The holders of `recipient` on the question. -/
def questionRecipients (state : Household.State) : List Household.Relation :=
  state.relations.filter fun relation =>
    relation.resource == "questions" && relation.id == "question" &&
      relation.relation == "recipient"

/-- The relations the claim adds: one `recipient` on the answer per holder of
`recipient` on the question. -/
def claimGrants (state : Household.State) : Household.State :=
  (questionRecipients state).foldl
    (fun next relation =>
      Household.apply next (.grant ⟨"question_answers", "answer", "recipient", relation.subject⟩))
    state

/-- `user`'s reply was claimed. -/
def fixture : Household.State := claimGrants asked

def permitted (state : Household.State) (actor resource id permission : String) : Bool :=
  Household.allowed 5 state actor resource id permission

def onQuestion (state : Household.State) (actor permission : String) : Bool :=
  permitted state actor "questions" "question" permission

def onAnswer (state : Household.State) (actor permission : String) : Bool :=
  permitted state actor "question_answers" "answer" permission

theorem asker_and_recipient_read_and_answer_the_question :
    onQuestion fixture "agent" "read" = true ∧ onQuestion fixture "user" "read" = true ∧
    onQuestion fixture "user" "answer" = true ∧ onQuestion fixture "partner" "answer" = true ∧
    onQuestion fixture "other" "read" = false ∧ onQuestion fixture "other" "answer" = false ∧
    onQuestion fixture "runtime" "answer" = false := by native_decide

theorem only_the_asker_creates_an_answer :
    Household.gatedCreateAllowed Household.policy asked "agent" "question_answers" "questions" "question" = true ∧
    ["user", "partner", "other", "runtime"].all (fun actor =>
      !Household.gatedCreateAllowed Household.policy asked actor "question_answers" "questions" "question") = true := by
  native_decide

theorem only_the_asker_here_writes_the_status :
    onQuestion fixture "agent" "update" = true ∧
    ["user", "partner", "other", "runtime"].all (fun actor =>
      !onQuestion fixture actor "update") = true := by native_decide

theorem the_asker_deletes_the_question_and_no_one_else_here :
    onQuestion fixture "agent" "delete" = true ∧ onQuestion fixture "user" "delete" = false ∧
    onQuestion fixture "partner" "delete" = false ∧ onQuestion fixture "other" "delete" = false ∧
    onQuestion fixture "runtime" "delete" = false := by native_decide

theorem the_signer_reads_the_answer_it_cannot_change :
    onAnswer fixture "user" "read" = true ∧ onAnswer fixture "user" "update" = false ∧
    onAnswer fixture "user" "delete" = false := by native_decide

theorem every_recipient_of_the_question_reads_its_answer :
    onAnswer fixture "user" "read" = true ∧ onAnswer fixture "partner" "read" = true ∧
    onAnswer asked "partner" "read" = false := by native_decide

theorem the_asker_reads_and_changes_the_answer :
    onAnswer fixture "agent" "read" = true ∧ onAnswer fixture "agent" "update" = true ∧
    onAnswer fixture "agent" "delete" = true := by native_decide

theorem no_one_else_changes_the_answer :
    ["user", "partner", "other", "runtime"].all (fun actor =>
      !onAnswer fixture actor "update" && !onAnswer fixture actor "delete") = true := by
  native_decide

theorem an_outsider_here_reads_neither :
    onQuestion fixture "other" "read" = false ∧ onAnswer fixture "other" "read" = false ∧
    onQuestion fixture "runtime" "read" = false ∧ onAnswer fixture "runtime" "read" = false := by
  native_decide

/-- The claim runs as the Agent, so without the relation it writes, the
person who answered could not read the answer. -/
def withoutAnswerRelation : Household.State :=
  Household.apply fixture (.revoke ⟨"question_answers", "answer", "recipient", .actor "user"⟩)

theorem the_answer_is_readable_only_through_the_relation :
    onAnswer withoutAnswerRelation "user" "read" = false ∧
    onQuestion withoutAnswerRelation "user" "read" = true := by native_decide

def revoked : Household.State :=
  Household.apply fixture (.revoke ⟨"questions", "question", "recipient", .actor "user"⟩)

theorem revocation_removes_the_recipients_access :
    onQuestion revoked "user" "read" = false ∧ onQuestion revoked "user" "answer" = false := by
  native_decide

/-- Submit's observation: everyone but the asker reads a question exactly when
it may answer it, so a client that reads the question as itself has observed
its `answer` permission. -/
theorem reading_a_question_is_answering_it_here :
    ["user", "partner", "other", "runtime"].all (fun actor =>
      onQuestion fixture actor "read" == onQuestion fixture actor "answer") = true ∧
    ["user", "partner", "other", "runtime"].all (fun actor =>
      onQuestion revoked actor "read" == onQuestion revoked actor "answer") = true := by
  native_decide

end Identity.QuestionAccess
