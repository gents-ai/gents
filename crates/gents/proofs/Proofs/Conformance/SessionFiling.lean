import Proofs.Store.Identity.Household
import Proofs.Conformance.Family

namespace Conformance.SessionFiling

open Lean Identity.Household

inductive Writer where
  | otherAgent
  | sessionWriter
  | replier
  deriving ToJson

inductive Filing where
  | nowhere
  | ownSession
  | anothersSession
  deriving ToJson

inductive Resource where
  | children
  | goalControls
  | sessionInterrupts
  | deliveredRequests
  | sessionAccessGrants
  deriving ToJson

def Resource.policyName : Resource → String
  | .children => "children"
  | .goalControls => "goal_controls"
  | .sessionInterrupts => "session_interrupts"
  | .deliveredRequests => "delivered_requests"
  | .sessionAccessGrants => "session_access_grants"

structure Input where
  writer : Writer
  filing : Filing
  resource : Resource
  deriving ToJson

def Writer.actor : Writer → String
  | .otherAgent => "other"
  | .sessionWriter => "guest"
  | .replier => "replier"

def Writer.session : Writer → String
  | .otherAgent => "other-session"
  | .sessionWriter => "guest-session"
  | .replier => "replier-session"

/-- Whether a writer who holds a session of its own may create a row of each
session-tier resource (`children`, `goal_controls`, `session_interrupts`,
`delivered_requests`, `session_access_grants`) under its own session, under
another's session, or under none, over `sessionTierFixture`. A gated create
without its relation is refused. -/
@[conformance_family]
def accepts : Family Input Bool where
  inputs := [.otherAgent, .sessionWriter, .replier].flatMap fun writer =>
    [.nowhere, .ownSession, .anothersSession].flatMap fun filing =>
      [.children, .goalControls, .sessionInterrupts, .deliveredRequests, .sessionAccessGrants].map
        fun resource => { writer, filing, resource }
  model := fun i =>
    let creates :=
      gatedCreateAllowed policy sessionTierFixture i.writer.actor i.resource.policyName "sessions"
    match i.filing with
    | .nowhere => false
    | .ownSession => creates i.writer.session
    | .anothersSession => creates "session"

end Conformance.SessionFiling
