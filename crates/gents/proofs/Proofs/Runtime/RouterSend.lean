/-! # The router's last step before it sends
A routed request goes onto its executor queue only if nothing changed since it
was routed. This is the decision made right before the send; a snapshot
change after it is the next routing pass's. -/

namespace RouterSend

inductive Action where
  | stop
  | reroute
  | waitForSnapshot
  | send
  deriving DecidableEq, Repr

/-- Decision: a closed admission gate or a shutdown stops the router and leaves
the request pending for the next runtime. A change since routing sends the
request through routing again against the newest snapshot. A queue that closed
(its slot retired after the snapshot was taken) is not an error: the request
waits for the next snapshot, which names the slot that replaced it, and is
routed again. Otherwise it is sent. -/
def action (admissionClosed shutdown routeChanged queueClosed : Bool) : Action :=
  if admissionClosed || shutdown then .stop
  else if routeChanged then .reroute
  else if queueClosed then .waitForSnapshot
  else .send

theorem stopping_never_sends (routeChanged queueClosed : Bool) :
    action true false routeChanged queueClosed = .stop ∧
      action false true routeChanged queueClosed = .stop := by
  cases routeChanged <;> cases queueClosed <;> simp [action]

theorem a_closed_queue_is_never_sent_to (admissionClosed shutdown routeChanged : Bool) :
    action admissionClosed shutdown routeChanged true ≠ .send := by
  cases admissionClosed <;> cases shutdown <;> cases routeChanged <;> simp [action]

theorem a_changed_route_is_never_sent_on (admissionClosed shutdown queueClosed : Bool) :
    action admissionClosed shutdown true queueClosed ≠ .send := by
  cases admissionClosed <;> cases shutdown <;> cases queueClosed <;> simp [action]

theorem a_closed_queue_waits_when_nothing_else_happened :
    action false false false true = .waitForSnapshot := by decide

end RouterSend
