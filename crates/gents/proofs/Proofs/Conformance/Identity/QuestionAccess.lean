import Proofs.Store.Identity.MailboxAccess
import Proofs.Session.Question.Addressee
import Proofs.Conformance.Family

namespace Conformance.QuestionAccess

open Lean Identity.MailboxAccess Question.Addressee

structure ClaimInput where
  present : Bool
  committed : Bool
  deriving ToJson

def admittedFixture (present : Bool) : Option AdmittedRequest :=
  if present then some ⟨"delegate", "request", "session", "agent"⟩ else none

structure RecipientOutput where
  signer : Option String
  requestDoc : Option String
  sessionDoc : Option String
  agentDoc : Option String
  deriving ToJson

def recipientOutput (i : ClaimInput) : RecipientOutput :=
  let result := claimedRecipient (admittedFixture i.present) i.committed
  { signer := result.map (·.signer)
    requestDoc := result.map (·.requestDoc)
    sessionDoc := result.map (·.sessionDoc)
    agentDoc := result.map (·.agentDoc) }

/-- The readiness fixture observes a client-signed request before and after
its admitted claim commits, the same request through a lifecycle that holds no
verified admission, and a local-self request the managed Agent signs, which
commits its claim without a client admission. -/
@[conformance_family]
def claimedRecipientProvenance : Family ClaimInput RecipientOutput where
  inputs :=
    [{ present := false, committed := false }, { present := false, committed := true },
     { present := true, committed := false }, { present := true, committed := true }]
  model := recipientOutput

deriving instance ToJson for Admission, Hop

structure FilingInput where
  claimedSigner : Option String
  lineage : List Hop
  nodeOwner : Option String
  deriving ToJson

/-- A claimed request; continuations of a client-signed request, one and two
turns deep; a trigger's run and its continuation, with the Node's owner
observed or not; and the requests that file for no one: an unclaimed signed
request, a peer's, a continuation whose source is not its parent, and an empty
lineage. -/
@[conformance_family]
def filing : Family FilingInput (Option String) where
  inputs :=
    [{ claimedSigner := some "user", lineage := [⟨.client, "user"⟩], nodeOwner := some "owner" },
     { claimedSigner := none, lineage := [⟨.localControl, "agent"⟩, ⟨.client, "user"⟩],
       nodeOwner := some "owner" },
     { claimedSigner := none,
       lineage := [⟨.localControl, "agent"⟩, ⟨.localControl, "agent"⟩, ⟨.client, "user"⟩],
       nodeOwner := some "owner" },
     { claimedSigner := none, lineage := [⟨.automatedTrigger, "agent"⟩],
       nodeOwner := some "owner" },
     { claimedSigner := none, lineage := [⟨.localControl, "agent"⟩, ⟨.automatedTrigger, "agent"⟩],
       nodeOwner := some "owner" },
     { claimedSigner := none, lineage := [⟨.automatedTrigger, "agent"⟩], nodeOwner := none },
     { claimedSigner := none, lineage := [⟨.client, "user"⟩], nodeOwner := some "owner" },
     { claimedSigner := none, lineage := [⟨.other, "peer"⟩], nodeOwner := some "owner" },
     { claimedSigner := none, lineage := [⟨.localControl, "agent"⟩, ⟨.other, "user"⟩],
       nodeOwner := some "owner" },
     { claimedSigner := none, lineage := [⟨.localControl, "agent"⟩], nodeOwner := some "owner" },
     { claimedSigner := none, lineage := [], nodeOwner := some "owner" }]
  model := fun i => addressee i.claimedSigner i.lineage i.nodeOwner

end Conformance.QuestionAccess
