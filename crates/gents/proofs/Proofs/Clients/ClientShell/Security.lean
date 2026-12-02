namespace ClientShell.Security

/-- Native URL parsing supplies exact scheme/host/port equality. The shell may
    navigate only within its configured application origin or the explorer
    origin explicitly selected by the native runtime owner.
    WebKit also reports the shell's sandboxed srcdoc frames here. The exact
    `about:srcdoc` document has no URL-supplied payload or independent origin;
    frame sandbox/CSP still own its authority. It is not an explorer origin. -/
def navigate (applicationWindow application explorer sandboxFrame : Bool) : Bool :=
  if applicationWindow then application || sandboxFrame else explorer

def pluginEnabled (development : Bool) (manifest choice : Option Bool) : Bool :=
  choice.getD (if development then false else manifest.getD true)

/-- Transient activation alone is not permission to send in the user's name.
    The person must confirm the exact proposed text, and its selected target
    must still match after that asynchronous confirmation. -/
def send (gesture confirmed sameTarget : Bool) : Bool :=
  gesture && confirmed && sameTarget

/-- A plugin page opening a URL outside the app follows the person's own
    gesture, as sending does: a page from someone else's pack could otherwise
    carry data out in a URL on a timer, unasked. -/
def openExternal (gesture : Bool) : Bool :=
  gesture

/-- A plugin page in a window of its own goes to a place within that page
    there. Any other place opens in the main view, which comes forward over
    whatever the person is using, so that follows the person's own gesture,
    as opening a link does: a page could otherwise reopen a main view the
    person closed, and take their typing, on a timer. -/
def pageWindowNavigate (withinPage gesture : Bool) : Bool :=
  withinPage || gesture

/-- A desktop pack review may carry checked authority through another preview
    of the same request only while the archive and the displayed authority
    still match the review the person checked. -/
def packReviewApproval (checked sameRequest sameAuthority : Bool) : Bool :=
  checked && sameRequest && sameAuthority

theorem changedPackAuthorityNeedsApproval (checked sameRequest : Bool) :
    packReviewApproval checked sameRequest false = false := by
  simp [packReviewApproval]

theorem developmentRequiresChoice (manifest : Option Bool) :
    pluginEnabled true manifest none = false := by rfl

theorem unconfirmedNeverSends (gesture sameTarget : Bool) :
    send gesture false sameTarget = false := by simp [send]

theorem changedTargetNeverSends (gesture confirmed : Bool) :
    send gesture confirmed false = false := by simp [send]

theorem openingNeedsGesture : openExternal false = false := rfl

theorem mainViewNeedsGesture : pageWindowNavigate false false = false := rfl

theorem unrelatedOriginRefused (applicationWindow : Bool) :
    navigate applicationWindow false false false = false := by cases applicationWindow <;> rfl

theorem frameCannotNavigateExplorer (application : Bool) :
    navigate false application false true = false := rfl

end ClientShell.Security
