import Proofs.Runtime.CanonicalOutput.Execution.WorkerCapacity
import Proofs.Conformance.Family

namespace Conformance.WorkerCapacityContracts

open CanonicalOutput.Execution.WorkerCapacity
open Lean

inductive Operation where
  | acquire (ticket : Ticket)
  | release (ticket : Ticket)
  | wait (ticket : Ticket) (toolName : String)
  | wake (ticket : Ticket)
  | beginWait (ticket : Ticket) (toolName : String) (depth : Nat)
  | endWait (ticket : Ticket) (depth : Nat)

structure Case where
  name : String
  pre : State
  operation : Operation

def Case.evaluate (c : Case) : Option State :=
  match c.operation with
  | .acquire ticket => CanonicalOutput.Execution.WorkerCapacity.acquire c.pre ticket
  | .release ticket => some (CanonicalOutput.Execution.WorkerCapacity.release c.pre ticket)
  | .wait ticket toolName =>
      some (CanonicalOutput.Execution.WorkerCapacity.wait c.pre ticket toolName)
  | .wake ticket => some (CanonicalOutput.Execution.WorkerCapacity.wake c.pre ticket)
  | .beginWait ticket toolName depth =>
      some (beginWait c.pre ⟨depth⟩ ticket toolName).1
  | .endWait ticket depth => some (endWait c.pre ⟨depth⟩ ticket).1

def casesOption : Option (List Case) := do
  let empty := initial 1
  let held ← acquire empty (10, 7)
  let waiting := wait held (10, 7) "bash"
  let second ← acquire waiting (11, 8)
  let woken := wake second (10, 7)
  pure
    [ ⟨"acquire_free_worker", empty, .acquire (10, 7)⟩
    , ⟨"full_capacity_refuses_second_request", held, .acquire (11, 8)⟩
    , ⟨"duplicate_ticket_refused", held, .acquire (10, 7)⟩
    , ⟨"release_frees_worker", held, .release (10, 7)⟩
    , ⟨"zero_capacity_refuses", initial 0, .acquire (10, 7)⟩
    , ⟨"waiting_request_lends_its_worker", held, .wait (10, 7) "bash"⟩
    , ⟨"waiting_request_is_admitted", waiting, .acquire (11, 8)⟩
    , ⟨"woken_request_is_queued", second, .wake (10, 7)⟩
    , ⟨"resumer_goes_first", woken, .acquire (12, 9)⟩
    , ⟨"waiting_holds_no_worker", held, .wait (10, 7) "bash"⟩
    , ⟨"process_wait_lends_its_worker", held, .wait (10, 7) "process"⟩
    , ⟨"edit_keeps_the_worker", held, .wait (10, 7) "edit"⟩
    , ⟨"wasm_plugin_keeps_the_worker", held, .wait (10, 7) "plugin_job_tool"⟩
    , ⟨"first_wait_lends_the_worker", held, .beginWait (10, 7) "bash" 0⟩
    , ⟨"in_process_call_counts_no_wait", held, .beginWait (10, 7) "edit" 0⟩
    , ⟨"second_wait_keeps_nothing_more", waiting, .beginWait (10, 7) "bash" 1⟩
    , ⟨"second_wait_withdraws_a_queued_claim", woken, .beginWait (10, 7) "bash" 0⟩
    , ⟨"earlier_wait_end_keeps_the_request_waiting", waiting, .endWait (10, 7) 2⟩
    , ⟨"last_wait_end_queues_the_request", waiting, .endWait (10, 7) 1⟩ ]

private def fixtureTickets : List Ticket := [(10, 7), (11, 8), (12, 9)]

inductive OperationKind where
  | acquire
  | release
  | wait
  | wake
  | beginWait
  | endWait
  deriving ToJson

structure TicketWire where
  doc : Nat
  generation : Nat
  deriving ToJson

structure StateWire where
  activeLimit : Nat
  active : List TicketWire
  waiting : List TicketWire
  resuming : List TicketWire
  deriving ToJson

structure OperationWire where
  kind : OperationKind
  ticket : TicketWire
  toolName : String
  depth : Nat
  deriving ToJson

structure TransitionInput where
  name : String
  pre : StateWire
  operation : OperationWire
  deriving ToJson

def TicketWire.ofModel (ticket : Ticket) : TicketWire := ⟨ticket.1, ticket.2⟩

def TicketWire.toModel (ticket : TicketWire) : Ticket := (ticket.doc, ticket.generation)

def StateWire.ofModel (state : State) : StateWire :=
  ⟨state.activeLimit,
    (fixtureTickets.filter (· ∈ state.active)).map TicketWire.ofModel,
    (fixtureTickets.filter (· ∈ state.waiting)).map TicketWire.ofModel,
    state.resuming.filter (· ∈ fixtureTickets.toFinset) |>.map TicketWire.ofModel⟩

def StateWire.toModel (state : StateWire) : State :=
  { activeLimit := state.activeLimit
    active := (state.active.map TicketWire.toModel).toFinset
    waiting := (state.waiting.map TicketWire.toModel).toFinset
    resuming := state.resuming.map TicketWire.toModel }

def OperationWire.ofModel : Operation → OperationWire
  | .acquire ticket => ⟨.acquire, TicketWire.ofModel ticket, "", 0⟩
  | .release ticket => ⟨.release, TicketWire.ofModel ticket, "", 0⟩
  | .wait ticket toolName => ⟨.wait, TicketWire.ofModel ticket, toolName, 0⟩
  | .wake ticket => ⟨.wake, TicketWire.ofModel ticket, "", 0⟩
  | .beginWait ticket toolName depth => ⟨.beginWait, TicketWire.ofModel ticket, toolName, depth⟩
  | .endWait ticket depth => ⟨.endWait, TicketWire.ofModel ticket, "", depth⟩

def OperationWire.toModel (operation : OperationWire) : Operation :=
  match operation.kind with
  | .acquire => .acquire operation.ticket.toModel
  | .release => .release operation.ticket.toModel
  | .wait => .wait operation.ticket.toModel operation.toolName
  | .wake => .wake operation.ticket.toModel
  | .beginWait => .beginWait operation.ticket.toModel operation.toolName operation.depth
  | .endWait => .endWait operation.ticket.toModel operation.depth

@[conformance_family]
def transition : Family TransitionInput (Option StateWire) where
  inputs := (casesOption.getD []).map fun c =>
    { name := c.name
      pre := StateWire.ofModel c.pre
      operation := OperationWire.ofModel c.operation }
  model := fun i =>
    (Case.evaluate ⟨i.name, i.pre.toModel, i.operation.toModel⟩).map StateWire.ofModel

theorem cases_reachable : casesOption.isSome = true := by native_decide

private def represented (state : State) : Bool :=
  decide (state.active ⊆ fixtureTickets.toFinset) &&
    decide (state.waiting ⊆ fixtureTickets.toFinset) &&
    decide (state.resuming.toFinset ⊆ fixtureTickets.toFinset)

theorem serialized_fixture_tickets_cover_all_states :
    (casesOption.getD []).all (fun c =>
      represented c.pre && c.evaluate.all represented) = true := by native_decide

theorem cases_have_expected_success_and_refusal :
    ((casesOption.getD []).filter (fun c => c.evaluate.isSome)).length = 15 ∧
      ((casesOption.getD []).filter (fun c => c.evaluate.isNone)).length = 4 := by
  native_decide

theorem every_wait_a_case_ends_leaves_no_wait_counted :
    (casesOption.getD []).all (fun c =>
      match c.operation with
      | .endWait ticket depth =>
        decide ((endWait c.pre ⟨depth⟩ ticket).2.depth < max depth 1)
      | _ => true) = true := by native_decide

end Conformance.WorkerCapacityContracts
