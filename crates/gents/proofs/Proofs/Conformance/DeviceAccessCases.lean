import Proofs.Clients.ClientShell.DeviceAccess
import Proofs.Conformance.Family

namespace DeviceAccess.Contracts

open DeviceAccess Lean

structure Row where
  request : RequestId
  device : DeviceId
  state : String
  deriving ToJson

def stateName : RequestState → String
  | .pending => "pending"
  | .approved => "approved"
  | .rejected => "rejected"
  | .revoked => "revoked"
  | .other => "expired"

def rowOf (r : Request) : Row := { request := r.id, device := r.device, state := stateName r.state }

/-- What a past device's access came to: revoked once any approval of it was,
otherwise what its last request came to. -/
def pastState (rs : List Request) (d : DeviceId) : String :=
  let mine := requestsOf rs d
  if mine.any (·.state == .revoked) then "revoked"
  else (mine.getLast?.map (stateName ·.state)).getD ""

structure Past where
  device : DeviceId
  state : String
  deriving ToJson

structure Standings where
  waiting : List DeviceId
  admitted : List DeviceId
  past : List Past
  deriving ToJson

private def states : List RequestState := [.pending, .approved, .rejected, .revoked, .other]

/-- Request lists of up to three requests over two devices, in every state,
with "expired" standing for a state the page doesn't know. -/
private def lists : List (List Request) :=
  let one := states.flatMap fun s => [1, 2].map fun d => [({ id := 1, device := d, state := s } : Request)]
  let two := states.flatMap fun s => states.map fun t =>
    [({ id := 1, device := 1, state := s } : Request), { id := 2, device := 1, state := t }]
  let three := states.flatMap fun s => states.map fun t =>
    [({ id := 1, device := 1, state := s } : Request), { id := 2, device := 2, state := t },
     { id := 3, device := 1, state := .approved }]
  [[]] ++ one ++ two ++ three

/-- How the page sorts a node's requests into devices. -/
@[conformance_family]
def standings : Conformance.Family (List Row) Standings where
  inputs := lists.map (·.map rowOf)
  model := fun rows =>
    let rs : List Request := rows.map fun row =>
      { id := row.request, device := row.device,
        state := match row.state with
          | "approved" => .approved | "rejected" => .rejected
          | "revoked" => .revoked | "pending" => .pending | _ => .other }
    let ds := devices rs
    { waiting := ds.filter (standing rs · = .waiting)
      admitted := ds.filter (standing rs · = .admitted)
      past := (ds.filter (standing rs · = .past)).map fun d => { device := d, state := pastState rs d } }

structure DecisionsInput where
  rows : List Row
  device : DeviceId
  deriving ToJson

structure Planned where
  request : RequestId
  decision : String
  deriving ToJson

def plannedOf (ds : List (RequestId × Decision)) : List Planned :=
  ds.map fun (request, d) =>
    { request, decision := match d with | .approve => "approve" | .reject => "reject" | .revoke => "revoke" }

structure Decisions where
  approval : List Planned
  denial : List Planned
  revocation : List Planned
  deriving ToJson

/-- What Approve, Deny and Revoke send for device 1. -/
@[conformance_family]
def decisions : Conformance.Family DecisionsInput Decisions where
  inputs := lists.map fun rs => { rows := rs.map rowOf, device := 1 }
  model := fun i =>
    let rs : List Request := i.rows.map fun row =>
      { id := row.request, device := row.device,
        state := match row.state with
          | "approved" => .approved | "rejected" => .rejected
          | "revoked" => .revoked | "pending" => .pending | _ => .other }
    { approval := plannedOf (approval rs i.device)
      denial := plannedOf (denial rs i.device)
      revocation := plannedOf (revocation rs i.device) }

/-- `standings` as the terminal's Sharing menu replays it. The terminal reads a
request's state as the protocol's, which has only the four known states, so the
lists holding an "expired" row are left out. -/
@[conformance_family]
def terminalStandings : Conformance.Family (List Row) Standings where
  inputs := standings.inputs.filter (·.all (·.state != "expired"))
  model := standings.model

/-- `decisions` as the terminal's Sharing menu replays it, without the lists
holding an "expired" row for the same reason as `terminalStandings`. -/
@[conformance_family]
def terminalDecisions : Conformance.Family DecisionsInput Decisions where
  inputs := decisions.inputs.filter (·.rows.all (·.state != "expired"))
  model := decisions.model

end DeviceAccess.Contracts
