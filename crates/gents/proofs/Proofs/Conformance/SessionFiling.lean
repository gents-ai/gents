import Proofs.Store.Identity.Household
import Proofs.Conformance.Family

namespace Conformance.SessionFiling

open Lean Identity.Household

inductive Writer where
  | otherAgent
  | sessionWriter
  deriving ToJson

inductive Filing where
  | nowhere
  | ownSession
  | anothersSession
  deriving ToJson

structure Input where
  writer : Writer
  filing : Filing
  deriving ToJson

def Writer.actor : Writer → String
  | .otherAgent => "other"
  | .sessionWriter => "guest"

def Writer.session : Writer → String
  | .otherAgent => "other-session"
  | .sessionWriter => "guest-session"

/-- Whether a writer who holds a session of its own may create a row under it,
under another's session, or under none, over `sessionTierFixture`. A gated
create without its relation is refused. -/
@[conformance_family]
def accepts : Family Input Bool where
  inputs := [.otherAgent, .sessionWriter].flatMap fun writer =>
    [.nowhere, .ownSession, .anothersSession].map fun filing => { writer, filing }
  model := fun i =>
    let creates := gatedCreateAllowed policy sessionTierFixture i.writer.actor "children" "sessions"
    match i.filing with
    | .nowhere => false
    | .ownSession => creates i.writer.session
    | .anothersSession => creates "session"

end Conformance.SessionFiling
