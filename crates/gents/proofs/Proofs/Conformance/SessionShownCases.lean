import Proofs.Clients.ClientShell.SessionShown
import Proofs.Conformance.Family

namespace SessionShown.Contracts

open SessionShown Lean

deriving instance ToJson for Page

structure Input where
  visible : Bool
  page : Page
  listed : Bool
  deriving ToJson

private def bools : List Bool := [false, true]

/-- Every visibility, page and listing. -/
@[conformance_family]
def seen : Conformance.Family Input Bool where
  inputs := bools.flatMap fun visible =>
    [Page.session, .other].flatMap fun page => bools.map fun listed =>
      { visible, page, listed }
  model := fun i => keepsSeen i.visible i.page i.listed

end SessionShown.Contracts
