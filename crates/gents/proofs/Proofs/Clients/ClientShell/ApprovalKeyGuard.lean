/-!
Pure decision guarding terminal-shell approval shortcut keypresses (`1`/`2`/`3`/`Enter`)
against same-batch prompt preemption, reveal, or unrendered panels before redraw.

In the terminal event loop (`gents-shell::terminal::run_loop`), queued runtime
updates and queued terminal events are drained in one pass before the next frame
is drawn. `draw::paint_frame` returns the exact set of approval prompt identities
whose choice rows were rendered on screen, and `run_loop` tracks `last_drawn`
(the immediately preceding frame) so any non-inert terminal input arriving during
a render is evaluated against `last_drawn ∩ drawn` rather than the in-flight frame
or an older stale frame (`tla/ApprovalKeyGuard.tla`).
-/

namespace ClientShell.ApprovalKeyGuard

/-- Relationship between the approval prompt identity last rendered on screen
and the approval prompt currently targeted by an approval keypress. -/
inductive PromptRenderMatch where
  /-- No approval prompt is currently active. -/
  | noActivePrompt
  /-- An approval prompt is active, but no prompt has been rendered on screen yet. -/
  | unrendered
  /-- The last rendered prompt identity matches the active prompt identity. -/
  | samePrompt
  /-- A different prompt replaced or surfaced behind the last rendered prompt
  before a redraw occurred. -/
  | differentPrompt
  deriving DecidableEq, Repr

/-- Pure decision for an approval shortcut keypress. -/
inductive KeyDecision where
  | authorize
  | dropUntilRedraw
  deriving DecidableEq, Repr

/-- An approval keypress authorizes the active prompt if and only if that exact
prompt identity was already rendered on screen. Any unrendered prompt,
preemption, or post-clear reveal drops the keypress until the next redraw
presents the new prompt to the user. -/
def decideApprovalKey : PromptRenderMatch → KeyDecision
  | .samePrompt => .authorize
  | .noActivePrompt | .unrendered | .differentPrompt => .dropUntilRedraw

theorem authorize_iff_same_prompt (m : PromptRenderMatch) :
    decideApprovalKey m = .authorize ↔ m = .samePrompt := by
  cases m <;> simp [decideApprovalKey]

theorem preemption_never_authorizes :
    decideApprovalKey .differentPrompt = .dropUntilRedraw := rfl

theorem unrendered_never_authorizes :
    decideApprovalKey .unrendered = .dropUntilRedraw := rfl

end ClientShell.ApprovalKeyGuard
