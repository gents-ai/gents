import Proofs.Store.Identity.EnrollmentGrant
import Proofs.Conformance.Family

namespace Conformance.EnrollmentGrantTraces

open Lean Identity.EnrollmentGrant

deriving instance ToJson for LevelStep, AgentReach

structure StepInput where
  action : String
  request : String
  member : String
  tuple : String
  issued : Nat
  /-- The level an approval names, as `EnrollmentLevel::named` reads it. -/
  level : String := "operator"
  /-- The Agents of a participant approval; the other levels name none. -/
  agents : List String := []
  deriving ToJson

structure CaseInput where
  name : String
  subjects : List String
  /-- The tuples the holdings are observed over. -/
  observed : List String
  steps : List StepInput
  deriving ToJson

structure Holding where
  subject : String
  tuples : List String
  deriving ToJson

structure ReceiptObservation where
  request : String
  member : String
  tuples : List String
  requested : List String
  withdrawn : Bool
  owed : Bool
  restore : Bool
  deriving ToJson

structure StepObservation where
  holdings : List Holding
  receipts : List ReceiptObservation
  deriving ToJson

structure TraceOutput where
  derived : List String
  steps : List StepObservation
  deriving ToJson

def tupleOf (name : String) : Tuple :=
  if name == "node-administrator" then .nodeAdministrator
  else if name.startsWith "agent-invoker:" then .agentInvoker (name.drop "agent-invoker:".length)
  else .permission name

def levelOf (level : String) (agents : List String) : Identity.EnrollmentGrant.Level :=
  if level == "peer" then .peer
  else if level == "participant" then .participant agents
  else .operator

def observedTuples : List Tuple :=
  .nodeAdministrator :: .agentInvoker "agent-a" :: .agentInvoker "agent-b" :: ops

def applyStep (s : State) (step : StepInput) : State :=
  if step.action == "grant" then grant s step.request step.member
    (levelOf step.level step.agents).tuples
  else if step.action == "independent" then grantIndependent s ⟨step.member, tupleOf step.tuple⟩
  else if step.action == "revoke_member" then revokeMember s step.member
  else if step.action == "grant_interrupted" then
    grantInterrupted s step.request step.member step.issued (levelOf step.level step.agents).tuples
  else if step.action == "abandon" then abandon s step.request
  else if step.action == "owe_revoke" then revokeBy nodeStanding s step.request
  else if step.action == "owe_revoke_member" then revokeMemberBy nodeStanding s step.member
  else if step.action == "settle" then settle .owner s step.member
  else if step.action == "settle_by_node" then settle nodeStanding s step.member
  else if step.action == "grant_other" then grantOther s ⟨step.member, tupleOf step.tuple⟩
  else if step.action == "expire" then Step.apply s (.expire step.member)
  else if step.action == "overtaking_removal" then overtakingRemoval s step.member (tupleOf step.tuple)
  else if step.action == "restore" then restoreBy .owner s step.member
  else revoke s step.request

def observe (subjects : List String) (s : State) : StepObservation :=
  { holdings := subjects.map fun subject =>
      { subject, tuples := (observedTuples.filter (holds s subject)).map Tuple.name }
    receipts := s.receipts.reverse.map fun r =>
      { request := r.request, member := r.member, tuples := r.tuples.map Tuple.name
        requested := r.requested.map Tuple.name, withdrawn := r.withdrawn, owed := r.owed, restore := r.restore } }

def trace (subjects : List String) (s : State) : List StepInput → List StepObservation
  | [] => []
  | step :: rest =>
      let next := applyStep s step
      observe subjects next :: trace subjects next rest

def grantStep (request member : String) : StepInput :=
  { action := "grant", request, member, tuple := "", issued := 0 }

def participantStep (request member : String) (agents : List String) : StepInput :=
  { grantStep request member with level := "participant", agents }

def peerStep (request member : String) : StepInput :=
  { grantStep request member with level := "peer" }

def independentStep (member tuple : String) : StepInput :=
  { action := "independent", request := "", member, tuple, issued := 0 }

def revokeStep (request : String) : StepInput :=
  { action := "revoke", request, member := "", tuple := "", issued := 0 }

def revokeMemberStep (member : String) : StepInput :=
  { action := "revoke_member", request := "", member, tuple := "", issued := 0 }

def interruptedStep (request member : String) (issued : Nat) : StepInput :=
  { action := "grant_interrupted", request, member, tuple := "", issued }

def abandonStep (request : String) : StepInput :=
  { action := "abandon", request, member := "", tuple := "", issued := 0 }

def oweRevokeStep (request : String) : StepInput :=
  { action := "owe_revoke", request, member := "", tuple := "", issued := 0 }

def oweRevokeMemberStep (member : String) : StepInput :=
  { action := "owe_revoke_member", request := "", member, tuple := "", issued := 0 }

def settleStep (member : String) : StepInput :=
  { action := "settle", request := "", member, tuple := "", issued := 0 }

def settleByNodeStep (member : String) : StepInput :=
  { action := "settle_by_node", request := "", member, tuple := "", issued := 0 }

def grantOtherStep (member tuple : String) : StepInput :=
  { action := "grant_other", request := "", member, tuple, issued := 0 }

def overtakingRemovalStep (member : String) (tuple : String := "node-administrator") : StepInput :=
  { action := "overtaking_removal", request := "", member, tuple, issued := 0 }

def restoreStep (member : String) : StepInput :=
  { action := "restore", request := "", member, tuple := "", issued := 0 }

def expireStep (member : String) : StepInput :=
  { action := "expire", request := "", member, tuple := "", issued := 0 }

/-- An approval failing at each point its issuing can fail at, abandoned, then
retried. -/
def abandonedAtEveryPoint : List (String × List StepInput) :=
  issuePoints.map fun k =>
    (s!"approval-abandoned-after-{k}-tuples-then-retried",
      [independentStep "member" "read-document", grantStep "other-request" "other",
       interruptedStep "a" "member" k, abandonStep "a", grantStep "a" "member", revokeStep "a"])

def traceCases : List (String × List StepInput) :=
  [("grant-then-revoke-restores",
      [independentStep "other" "node-administrator", grantStep "a" "member", revokeStep "a"]),
   ("prior-independent-survives",
      [independentStep "member" "read-document", independentStep "member" "node-administrator",
       grantStep "a" "member", revokeStep "a"]),
   ("shared-tuple-waits-for-last",
      [grantStep "a" "member", grantStep "b" "member", revokeStep "a", revokeStep "b"]),
   ("revoke-is-idempotent", [grantStep "a" "member", revokeStep "a", revokeStep "a"]),
   ("grant-is-idempotent", [grantStep "a" "member", grantStep "a" "member", revokeStep "a"]),
   ("revoke-without-receipt-changes-nothing",
      [independentStep "member" "update-document", revokeStep "a"]),
   ("revoking-a-renewed-membership-withdraws-every-generation",
      [independentStep "other" "node-administrator", grantStep "first" "member",
       grantStep "renewal" "member", revokeMemberStep "member"]),
   ("revoking-a-membership-preserves-independent-and-other-members",
      [independentStep "member" "read-document", grantStep "a" "member",
       grantStep "b" "other", revokeMemberStep "member"]),
   ("abandon-keeps-another-approvals-tuples",
      [grantStep "a" "member", interruptedStep "b" "member" 3, abandonStep "b", revokeStep "b",
       revokeStep "a"]),
   ("abandoned-retry-of-a-live-receipt-reissues",
      [interruptedStep "a" "member" 1, abandonStep "a", interruptedStep "a" "member" 2,
       abandonStep "a", grantStep "a" "member"]),
   ("abandon-without-receipt-changes-nothing",
      [independentStep "member" "update-document", abandonStep "a"]),
   ("revoked-request-is-not-reissued",
      [grantStep "a" "member", revokeStep "a", interruptedStep "a" "member" 2,
       grantStep "a" "member"])]
    ++ abandonedAtEveryPoint

/-- Owing, settling, restoring and refusing around an owed administration
removal, and expiry. -/
def owedTraceCases : List (String × List StepInput) :=
  [("a-denial-the-node-finds-owes-administration-until-the-owner-settles",
      [grantStep "a" "member", oweRevokeStep "a", settleByNodeStep "member",
       settleStep "member", settleStep "member"]),
   ("a-revocation-the-node-finds-owes-every-generations-administration",
      [independentStep "member" "read-document", grantStep "first" "member",
       grantStep "renewal" "member", oweRevokeMemberStep "member", settleByNodeStep "member",
       settleStep "member"]),
   ("a-denial-sharing-administration-with-a-live-enrollment-owes-nothing",
      [grantStep "a" "member", grantStep "b" "member", oweRevokeStep "a", settleStep "member",
       oweRevokeStep "b", settleStep "member"]),
   ("an-independent-administrator-owes-nothing",
      [independentStep "member" "node-administrator", grantStep "a" "member",
       oweRevokeStep "a", settleStep "member"]),
   ("a-reapproval-takes-the-owed-withdrawal-over",
      [grantStep "a" "member", oweRevokeStep "a", grantStep "b" "member", settleStep "member",
       oweRevokeStep "b", settleStep "member"]),
   ("an-owed-withdrawal-survives-other-steps",
      [grantStep "a" "member", grantStep "c" "other", oweRevokeStep "a", revokeStep "c",
       oweRevokeMemberStep "member", abandonStep "a", settleStep "other", settleStep "member"]),
   ("an-owed-member-is-refused-every-node-permission",
      [grantStep "a" "member", oweRevokeStep "a", grantOtherStep "member" "read-document",
       grantOtherStep "other" "read-document", settleStep "member",
       grantOtherStep "member" "read-document"]),
   ("a-deliberate-grant-closes-the-owed-removal",
      [grantStep "a" "member", oweRevokeStep "a", grantOtherStep "member" "node-administrator",
       settleStep "member", grantOtherStep "member" "update-document"]),
   ("an-expiry-withdraws-like-a-revocation",
      [grantStep "first" "member", grantStep "renewal" "member", expireStep "member",
       settleByNodeStep "member", settleStep "member"]),
   ("a-renewal-after-an-expiry-takes-the-removal-over",
      [grantStep "first" "member", expireStep "member", grantStep "renewal" "member",
       settleStep "member", expireStep "member", settleStep "member"]),
   ("a-removal-overtaking-an-approval-is-restored",
      [grantStep "a" "member", oweRevokeStep "a", grantStep "b" "member",
       overtakingRemovalStep "member", settleStep "member", restoreStep "member",
       restoreStep "member", revokeStep "b"]),
   ("a-revoked-member-is-not-restored",
      [grantStep "a" "member", oweRevokeStep "a", grantStep "b" "member", revokeStep "b",
       restoreStep "member", settleStep "member", restoreStep "member"]),
   ("a-revoked-membership-is-not-restored",
      [grantStep "a" "member", oweRevokeStep "a", grantStep "b" "member",
       overtakingRemovalStep "member", revokeMemberStep "member", restoreStep "member",
       settleStep "member", restoreStep "member"]),
   ("a-membership-the-node-revokes-is-not-restored",
      [grantStep "a" "member", oweRevokeStep "a", grantStep "b" "member",
       overtakingRemovalStep "member", oweRevokeMemberStep "member", settleStep "member",
       restoreStep "member"]),
   ("a-restoration-survives-revoking-one-of-two-enrollments",
      [grantStep "a" "member", oweRevokeStep "a", grantStep "b" "member", grantStep "c" "member",
       overtakingRemovalStep "member", revokeStep "b", restoreStep "member", revokeStep "c",
       restoreStep "member"]),
   ("a-restoration-superseded-by-a-later-revocation-closes",
      [grantStep "a" "member", oweRevokeStep "a", grantStep "b" "member",
       overtakingRemovalStep "member", oweRevokeStep "b", restoreStep "member",
       settleStep "member"])]

/-- Participant approvals: revoked, denied, expired, taken over, shared between
enrollments and interrupted at every point. -/
def participantTraceCases : List (String × List StepInput) :=
  [("a-participant-is-granted-and-revoked",
      [participantStep "a" "member" ["agent-a", "agent-b"], revokeStep "a"]),
   ("a-participants-revoked-membership-owes-every-agent-relation",
      [participantStep "a" "member" ["agent-a", "agent-b"], oweRevokeMemberStep "member",
       grantOtherStep "member" "read-document", settleByNodeStep "member", settleStep "member"]),
   ("a-participants-expiry-withdraws-like-a-revocation",
      [participantStep "a" "member" ["agent-a"], expireStep "member", settleStep "member"]),
    ("a-participants-settlement-keeps-an-agent-another-enrollment-shares",
      [participantStep "b" "member" ["agent-b"], participantStep "a" "member" ["agent-a", "agent-b"],
       oweRevokeStep "a", settleStep "member", oweRevokeMemberStep "member", settleStep "member"]),
    ("denying-an-operator-upgrade-suspends-permissions-until-settlement",
      [participantStep "p" "member" ["agent-a"], grantStep "op" "member",
       oweRevokeStep "op", settleByNodeStep "member", settleStep "member"]),
    ("denying-a-wider-participant-suspends-permissions-until-settlement",
      [participantStep "narrow" "member" ["agent-a"], participantStep "wide" "member" ["agent-a", "agent-b"],
       oweRevokeStep "wide", settleStep "member"]),
    ("narrowing-while-live-is-refused-by-grant",
      [grantStep "op" "member", participantStep "p" "member" ["agent-a"]]),
   ("a-participant-reapproved-takes-the-owed-relations-over",
      [participantStep "a" "member" ["agent-a"], expireStep "member",
       participantStep "b" "member" ["agent-a", "agent-b"], settleStep "member",
       restoreStep "member", revokeMemberStep "member"]),
   ("a-removal-overtaking-a-participant-approval-is-restored",
      [participantStep "a" "member" ["agent-a"], oweRevokeStep "a",
       participantStep "b" "member" ["agent-a"], overtakingRemovalStep "member" "agent-invoker:agent-a",
       restoreStep "member"]),
   ("an-overtaking-removal-leaves-shared-and-independent-relations",
      [independentStep "member" "node-administrator", participantStep "b" "member" ["agent-b"],
       participantStep "a" "member" ["agent-a", "agent-b"], oweRevokeStep "a",
       participantStep "c" "member" ["agent-a", "agent-b"],
       overtakingRemovalStep "member" "agent-invoker:agent-a", restoreStep "member"]),
   ("a-withdrawal-closes-only-the-last-restoration",
      [participantStep "a" "member" ["agent-b"], oweRevokeStep "a",
       participantStep "c" "member" ["agent-b"], participantStep "b" "member" ["agent-a", "agent-b"],
       overtakingRemovalStep "member" "agent-invoker:agent-b", revokeStep "b",
       restoreStep "member", revokeStep "c"]),
   ("a-revoked-operator-is-not-restored-on-participant-approval",
      [grantStep "a" "member", oweRevokeStep "a", grantStep "b" "member", revokeStep "b",
       restoreStep "member", participantStep "c" "member" ["agent-a"]]),
   ("an-independent-invoker-survives-a-participants-revocation",
      [independentStep "member" "agent-invoker:agent-a",
       participantStep "a" "member" ["agent-a", "agent-b"], revokeMemberStep "member"]),
   ("a-participant-widened-to-operator-loses-both-with-the-membership",
      [participantStep "a" "member" ["agent-a"], grantStep "b" "member", revokeMemberStep "member"]),
   ("a-deliberate-administrator-grant-leaves-the-owed-agent-relations",
      [participantStep "a" "member" ["agent-a"], oweRevokeStep "a",
       grantOtherStep "member" "node-administrator", settleStep "member"])] ++
    (List.range ((Level.participant ["agent-a", "agent-b"]).tuples.length + 1)).map fun k =>
      (s!"participant-approval-abandoned-after-{k}-tuples-then-retried",
        [{ interruptedStep "a" "member" k with
             level := "participant", agents := ["agent-a", "agent-b"] },
         abandonStep "a", participantStep "a" "member" ["agent-a", "agent-b"], revokeStep "a"])

/-- Peer approvals: granted, repeated, revoked, denied, expired, widened in
place and refused as a narrowing. -/
def peerTraceCases : List (String × List StepInput) :=
  [("a-peer-is-granted-and-revoked", [peerStep "a" "member", revokeStep "a"]),
   ("a-peer-grant-is-idempotent", [peerStep "a" "member", peerStep "a" "member"]),
   ("a-peer-keeps-what-it-held-independently",
      [independentStep "member" "read-document", independentStep "member" "agent-invoker:agent-a",
       peerStep "a" "member", revokeMemberStep "member"]),
   ("a-peer-widened-to-participant-loses-it-with-the-membership",
      [peerStep "a" "member", participantStep "b" "member" ["agent-a"],
       revokeMemberStep "member"]),
   ("a-peer-widened-to-operator-loses-it-with-the-membership",
      [peerStep "a" "member", grantStep "b" "member", revokeMemberStep "member"]),
   ("a-peer-request-approved-at-another-level-is-refused",
      [peerStep "a" "member", grantStep "a" "member", participantStep "a" "member" ["agent-a"]]),
   ("narrowing-an-operator-to-a-peer-is-refused-until-revoked",
      [grantStep "op" "member", peerStep "p" "member", revokeMemberStep "member",
       peerStep "p" "member"]),
   ("narrowing-a-participant-to-a-peer-is-refused-until-revoked",
      [participantStep "a" "member" ["agent-a"], peerStep "p" "member", revokeStep "a",
       peerStep "p" "member"]),
   ("a-peer-after-an-owed-operator-waits-for-settlement",
      [grantStep "op" "member", oweRevokeStep "op", peerStep "p" "member", settleStep "member",
       peerStep "p" "member"]),
   ("a-peers-revocation-and-expiry-owe-nothing",
      [peerStep "a" "member", oweRevokeStep "a", settleStep "member", peerStep "b" "member",
       expireStep "member", settleStep "member"]),
   ("a-peer-approval-interrupted-and-abandoned-is-retried",
      [{ interruptedStep "a" "member" 0 with level := "peer" }, abandonStep "a",
       peerStep "a" "member", revokeStep "a"])]

@[conformance_family]
def cases : Family CaseInput TraceOutput where
  inputs := (traceCases ++ owedTraceCases ++ participantTraceCases ++ peerTraceCases).map fun (name, steps) =>
    { name, subjects := ["member", "other"], observed := observedTuples.map Tuple.name, steps }
  model := fun i =>
    { derived := derived.map Tuple.name
      steps := trace i.subjects { held := [], receipts := [] } i.steps }

structure LevelInput where
  name : String
  receipts : List ReceiptObservation
  request : String
  /-- The level the approval names, as `EnrollmentLevel::named` reads it. -/
  level : String
  /-- The Agents of a participant approval; the other levels name none. -/
  agents : List String
  deriving ToJson

def receiptOf (r : ReceiptObservation) : Receipt :=
  ⟨r.request, r.member, r.tuples.map tupleOf, r.withdrawn, r.owed, r.restore, r.requested.map tupleOf⟩

/-- What one approval does with the member's earlier receipt: each level and
each standing of that receipt, of the same request, another one, and another
member's. -/
@[conformance_family]
def levelCases : Family LevelInput LevelStep where
  inputs :=
    let levels : List (String × String × List String) :=
      [("peer", "peer", []), ("operator", "operator", []), ("agent-a", "participant", ["agent-a"]),
       ("both-agents", "participant", ["agent-a", "agent-b"]),
       ("reordered", "participant", ["agent-b", "agent-a"])]
    let standings := [("live", false, false, false), ("ended", true, false, false),
      ("owed", true, true, false), ("taken-over", true, false, true)]
    levels.flatMap fun (had, earlier, shared) => levels.flatMap fun (wants, level, agents) =>
      standings.flatMap fun (standing, withdrawn, owed, restore) =>
        [("same-request", "a", "member"), ("another-request", "b", "member"),
         ("another-member", "b", "other")].map fun (whose, request, member) =>
          { name := s!"{had}-{standing}-then-{wants}-{whose}"
            receipts := [{ request := "a", member
                           tuples := (levelOf earlier shared).tuples.map Tuple.name
                           requested := (levelOf earlier shared).tuples.map Tuple.name
                           withdrawn, owed, restore }]
            request, level, agents }
  model := fun i =>
    levelStep { held := [], receipts := i.receipts.map receiptOf } i.request "member"
      (levelOf i.level i.agents).tuples

structure NamedInput where
  name : String
  requested : List String
  deriving ToJson

structure NamedLevel where
  level : String
  agents : List String
  deriving ToJson

/-- The level a receipt's requested tuples name: each level, a participant of
no, one and two Agents in either order or named twice, Node administration
beside an Agent, and receipts naming a retired permission, with a level's
tuples or alone. -/
@[conformance_family]
def namedCases : Family NamedInput NamedLevel where
  inputs :=
    [("peer", Level.peer.tuples), ("operator", Level.operator.tuples),
     ("no-agent", (Level.participant []).tuples), ("agent-a", (Level.participant ["agent-a"]).tuples),
     ("both-agents", (Level.participant ["agent-a", "agent-b"]).tuples),
     ("reordered", (Level.participant ["agent-b", "agent-a"]).tuples),
     ("the-same-agent-twice", (Level.participant ["agent-a", "agent-a"]).tuples),
     ("node-administration-beside-an-agent", [.nodeAdministrator, .agentInvoker "agent-a"]),
     ("an-agent-beside-node-administration", [.agentInvoker "agent-a", .nodeAdministrator]),
     ("operator-with-a-retired-permission", Level.operator.tuples ++ [.permission "get-nac-status"]),
     ("a-retired-permission-alone", [.permission "get-nac-status"])].map
      fun (name, requested) => { name, requested := requested.map Tuple.name }
  model := fun i =>
    match Level.named (i.requested.map tupleOf) with
    | .peer => ⟨"peer", []⟩
    | .participant agents => ⟨"participant", agents⟩
    | .operator => ⟨"operator", []⟩

structure RetryInput where
  name : String
  requested : List String
  recorded : List String
  held : List String
  deriving ToJson

/-- Retry a live grant with every requested tuple recorded, or with one
independent tuple that is still present or has since disappeared. -/
@[conformance_family]
def retryCases : Family RetryInput Bool where
  inputs := [("peer", Level.peer), ("operator", Level.operator),
      ("participant", Level.participant ["agent-a", "agent-b"])].flatMap
    fun (level, grant) =>
      let requested := grant.tuples.map Tuple.name
      { name := level ++ "-all-recorded", requested, recorded := requested, held := [] } ::
        requested.flatMap fun t =>
          let recorded := requested.filter (· != t)
          [{ name := s!"{level}-{t}-held", requested, recorded, held := [t] },
           { name := s!"{level}-{t}-lost", requested, recorded, held := [] }]
  model := fun i => retryAdmitted (i.requested.map tupleOf) (i.recorded.map tupleOf) (i.held.map tupleOf)

structure ShareInput where
  name : String
  agents : List AgentReach
  deriving ToJson

/-- Which Agents a participant approval may share: administration reached
directly, through a chain, a cycle, or not at all. -/
@[conformance_family]
def shareCases : Family ShareInput (List String) where
  inputs :=
    [("none", []), ("a-worker", [⟨"a", false, []⟩]), ("an-administrator", [⟨"a", true, []⟩]),
     ("a-chain", [⟨"a", false, ["b"]⟩, ⟨"b", false, ["c"]⟩, ⟨"c", true, []⟩, ⟨"d", false, []⟩]),
     ("a-cycle-of-workers", [⟨"a", false, ["b"]⟩, ⟨"b", false, ["a"]⟩]),
     ("a-cycle-reaching-an-administrator",
       [⟨"a", false, ["b"]⟩, ⟨"b", false, ["a", "c"]⟩, ⟨"c", true, ["a"]⟩]),
     ("a-worker-the-administrator-controls", [⟨"a", true, ["b"]⟩, ⟨"b", false, []⟩]),
     ("an-agent-of-another-node", [⟨"a", false, ["elsewhere"]⟩])].map
      fun (name, agents) => { name, agents }
  model := fun i => shareable i.agents

structure ReachChangeInput where
  name : String
  receipts : List ReceiptObservation
  agents : List AgentReach
  deriving ToJson

/-- Whether a post-approval reach-changing write (elevating an Agent to Node
administration or adding a controlling edge) keeps every live participant
receipt's Agents unprivileged. -/
@[conformance_family]
def reachChangeCases : Family ReachChangeInput Bool where
  inputs :=
    let live (agent : String) : ReceiptObservation :=
      { request := "p", member := "member",
        tuples := (Level.participant [agent]).tuples.map Tuple.name,
        requested := (Level.participant [agent]).tuples.map Tuple.name,
        withdrawn := false, owed := false, restore := false }
    let ended (agent : String) : ReceiptObservation :=
      { live agent with withdrawn := true }
    [("no-receipts-elevating-agent", [], [⟨"a", true, []⟩]),
     ("live-participant-elevated-directly", [live "a"], [⟨"a", true, []⟩]),
     ("live-participant-reaches-admin-transitively",
       [live "a"], [⟨"a", false, ["b"]⟩, ⟨"b", true, []⟩]),
     ("live-participant-unaffected-by-other-admin",
       [live "a"], [⟨"a", false, []⟩, ⟨"b", true, []⟩]),
     ("live-participant-controlled-by-admin-stays-safe",
       [live "a"], [⟨"a", false, []⟩, ⟨"b", true, ["a"]⟩]),
     ("withdrawn-participant-allows-elevation", [ended "a"], [⟨"a", true, []⟩]),
     ("peer-receipt-allows-elevation",
       [{ request := "n", member := "member",
          tuples := Level.peer.tuples.map Tuple.name,
          requested := Level.peer.tuples.map Tuple.name,
          withdrawn := false, owed := false, restore := false }],
       [⟨"a", true, []⟩]),
     ("operator-receipt-allows-elevation",
       [{ request := "o", member := "member",
          tuples := Level.operator.tuples.map Tuple.name,
          requested := Level.operator.tuples.map Tuple.name,
          withdrawn := false, owed := false, restore := false }],
       [⟨"a", true, []⟩])].map fun (name, receipts, agents) => { name, receipts, agents }
  model := fun i => reachChangeAdmitted { held := [], receipts := i.receipts.map receiptOf } i.agents

structure LapseInput where
  name : String
  provider : Option Nat
  wall : Nat
  leases : List Nat
  deriving ToJson

/-- Whether a membership lapsed: a provider ahead of, behind or absent from
the wall clock, at and around each lease's end, with a renewal fresh or
lapsed. -/
@[conformance_family]
def lapseCases : Family LapseInput Bool where
  inputs :=
    [("no-provider-before", none, 99, [100]), ("no-provider-at", none, 100, [100]),
     ("provider-ahead", some 100, 90, [100]), ("provider-stale-home-back", some 50, 150, [100]),
     ("provider-behind-live", some 90, 95, [100]), ("no-lease", some 500, 500, []),
     ("renewed-before-expiry", some 120, 120, [100, 200]),
     ("renewal-also-lapsed", some 250, 250, [100, 200])].map
      fun (name, provider, wall, leases) => { name, provider, wall, leases }
  model := fun i => membershipLapsed i.provider i.wall i.leases

structure RetiredInput where
  name : String
  recorded : List String
  action : String
  deriving ToJson

structure RetiredOutput where
  withdrawn : List String
  reissued : List String
  deriving ToJson

def retiredReceipt (recorded : List String) : Receipt :=
  ⟨"request", "member", recorded.map tupleOf, false, false, false, derived⟩

def retiredState (recorded : List String) : State :=
  { held := recorded.map fun name => ⟨"member", tupleOf name⟩
    receipts := [retiredReceipt recorded] }

/-- A member's one live receipt, written by an earlier build that derived a
permission this build retired: revoked by request or by membership, the
member holds none of what it recorded; reissued to a member holding nothing,
only the still-derived tuples are issued. -/
@[conformance_family]
def retiredCases : Family RetiredInput RetiredOutput where
  inputs :=
    let derivedNames := derived.map Tuple.name
    let recordings :=
      [("derived-and-a-retired-permission", derivedNames ++ ["get-nac-status"]),
       ("a-retired-permission-first", "get-nac-status" :: derivedNames),
       ("administration-and-a-retired-permission", ["node-administrator", "get-nac-status"]),
       ("only-a-retired-permission", ["get-nac-status"]),
       ("only-derived", derivedNames)]
    recordings.flatMap fun (name, recorded) =>
      ["revoke", "revoke_member", "reissue"].map fun action =>
        { name := s!"{name}-{action}", recorded, action }
  model := fun i =>
    let s := retiredState i.recorded
    if i.action == "reissue" then
      { withdrawn := []
        reissued := (reissued { s with held := [] } (retiredReceipt i.recorded) "member").map Tuple.name }
    else
      let after := if i.action == "revoke" then revoke s "request" else revokeMember s "member"
      { withdrawn := i.recorded.filter fun name => !holds after "member" (tupleOf name)
        reissued := [] }

end Conformance.EnrollmentGrantTraces
