import Proofs.Runtime.CanonicalOutput.Execution.WorkerCapacity
import Proofs.Conformance.Family

namespace Conformance.WorkerCapacityContracts

open CanonicalOutput.Execution.WorkerCapacity
open Lean

inductive Operation where
  | acquire (ticket : Ticket)
  | release (ticket : Ticket)
  | wait (ticket : Ticket) (toolName : String) (argv : List String := [])
      (inProcessCalls : Nat := 0)
  | wake (ticket : Ticket)
  | beginWait (ticket : Ticket) (toolName : String) (depth : Nat)
      (argv : List String := []) (inProcessCalls : Nat := 0)
  | endWait (ticket : Ticket) (depth : Nat)

structure Case where
  name : String
  pre : State
  operation : Operation

def Case.evaluate (c : Case) : Option State :=
  match c.operation with
  | .acquire ticket => CanonicalOutput.Execution.WorkerCapacity.acquire c.pre ticket
  | .release ticket => some (CanonicalOutput.Execution.WorkerCapacity.release c.pre ticket)
  | .wait ticket toolName argv inProcessCalls =>
      some (CanonicalOutput.Execution.WorkerCapacity.wait c.pre ticket toolName argv
        inProcessCalls)
  | .wake ticket => some (CanonicalOutput.Execution.WorkerCapacity.wake c.pre ticket)
  | .beginWait ticket toolName depth argv inProcessCalls =>
      some (beginWait c.pre ⟨depth⟩ ticket toolName argv inProcessCalls).1
  | .endWait ticket depth => some (endWait c.pre ⟨depth⟩ ticket).1

def casesOption : Option (List Case) := do
  let empty := initial 1
  let held ← acquire empty (10, 7)
  let waiting := wait held (10, 7) "bash"
  let second ← acquire waiting (11, 8)
  let woken := wake second (10, 7)
  let roomy := { second with waitCap := 2 }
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
    , ⟨"process_wait_lends_its_worker", held, .wait (10, 7) "process" ["wait"]⟩
    , ⟨"process_read_keeps_the_worker", held, .wait (10, 7) "process" ["read"]⟩
    , ⟨"process_list_keeps_the_worker", held, .wait (10, 7) "process" ["list"]⟩
    , ⟨"process_cancel_keeps_the_worker", held, .wait (10, 7) "process" ["cancel"]⟩
    , ⟨"process_help_keeps_the_worker", held, .wait (10, 7) "process" ["help"]⟩
    , ⟨"process_without_a_verb_keeps_the_worker", held, .wait (10, 7) "process" []⟩
    , ⟨"process_help_beats_a_wait_verb", held,
        .wait (10, 7) "process" ["wait", "--help"]⟩
    , ⟨"in_process_call_in_flight_keeps_the_worker", held, .wait (10, 7) "bash" [] 1⟩
    , ⟨"wait_beside_an_in_process_call_keeps_the_worker", held,
        .beginWait (10, 7) "bash" 0 [] 1⟩
    , ⟨"edit_keeps_the_worker", held, .wait (10, 7) "edit"⟩
    , ⟨"wasm_plugin_keeps_the_worker", held, .wait (10, 7) "plugin_job_tool"⟩
    , ⟨"wait_at_the_cap_keeps_the_worker", second, .wait (11, 8) "bash"⟩
    , ⟨"wait_under_the_cap_lends_the_worker", roomy, .wait (11, 8) "bash"⟩
    , ⟨"first_wait_lends_the_worker", held, .beginWait (10, 7) "bash" 0⟩
    , ⟨"first_wait_at_the_cap_keeps_the_worker", second, .beginWait (11, 8) "bash" 0⟩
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
  waitCap : Nat
  active : List TicketWire
  waiting : List TicketWire
  resuming : List TicketWire
  deriving ToJson

structure OperationWire where
  kind : OperationKind
  ticket : TicketWire
  toolName : String
  depth : Nat
  argv : List String
  inProcessCalls : Nat
  deriving ToJson

structure TransitionInput where
  name : String
  pre : StateWire
  operation : OperationWire
  deriving ToJson

def TicketWire.ofModel (ticket : Ticket) : TicketWire := ⟨ticket.1, ticket.2⟩

def TicketWire.toModel (ticket : TicketWire) : Ticket := (ticket.doc, ticket.generation)

def StateWire.ofModel (state : State) : StateWire :=
  ⟨state.activeLimit, state.waitCap,
    (fixtureTickets.filter (· ∈ state.active)).map TicketWire.ofModel,
    (fixtureTickets.filter (· ∈ state.waiting)).map TicketWire.ofModel,
    state.resuming.filter (· ∈ fixtureTickets.toFinset) |>.map TicketWire.ofModel⟩

def StateWire.toModel (state : StateWire) : State :=
  { activeLimit := state.activeLimit
    waitCap := state.waitCap
    active := (state.active.map TicketWire.toModel).toFinset
    waiting := (state.waiting.map TicketWire.toModel).toFinset
    resuming := state.resuming.map TicketWire.toModel }

def OperationWire.ofModel : Operation → OperationWire
  | .acquire ticket => ⟨.acquire, TicketWire.ofModel ticket, "", 0, [], 0⟩
  | .release ticket => ⟨.release, TicketWire.ofModel ticket, "", 0, [], 0⟩
  | .wait ticket toolName argv inProcessCalls =>
      ⟨.wait, TicketWire.ofModel ticket, toolName, 0, argv, inProcessCalls⟩
  | .wake ticket => ⟨.wake, TicketWire.ofModel ticket, "", 0, [], 0⟩
  | .beginWait ticket toolName depth argv inProcessCalls =>
      ⟨.beginWait, TicketWire.ofModel ticket, toolName, depth, argv, inProcessCalls⟩
  | .endWait ticket depth => ⟨.endWait, TicketWire.ofModel ticket, "", depth, [], 0⟩

def OperationWire.toModel (operation : OperationWire) : Operation :=
  match operation.kind with
  | .acquire => .acquire operation.ticket.toModel
  | .release => .release operation.ticket.toModel
  | .wait => .wait operation.ticket.toModel operation.toolName operation.argv
      operation.inProcessCalls
  | .wake => .wake operation.ticket.toModel
  | .beginWait => .beginWait operation.ticket.toModel operation.toolName operation.depth
      operation.argv operation.inProcessCalls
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
    ((casesOption.getD []).filter (fun c => c.evaluate.isSome)).length = 25 ∧
      ((casesOption.getD []).filter (fun c => c.evaluate.isNone)).length = 4 := by
  native_decide

theorem every_wait_a_case_ends_leaves_no_wait_counted :
    (casesOption.getD []).all (fun c =>
      match c.operation with
      | .endWait ticket depth =>
        decide ((endWait c.pre ⟨depth⟩ ticket).2.depth < max depth 1)
      | _ => true) = true := by native_decide

structure NeedsDaemonInput where
  busy : Nat
  daemons : Nat
  freeWorkers : Nat
  deriving ToJson

/-- Whether a level grows one more daemon: every daemon it has now needs to hold
something and it needs a free worker for the request that daemon could take. -/
@[conformance_family]
def needsDaemon : Family NeedsDaemonInput Bool where
  inputs := [⟨0, 0, 0⟩, ⟨0, 1, 0⟩, ⟨0, 1, 1⟩, ⟨1, 1, 0⟩, ⟨1, 1, 1⟩, ⟨1, 2, 1⟩, ⟨3, 2, 1⟩,
    ⟨16, 16, 1⟩]
  model := fun i =>
    CanonicalOutput.Execution.WorkerCapacity.daemonNeeded i.busy i.daemons i.freeWorkers

structure GivesTheWorkerBackInput where
  toolName : String
  waiting : Nat
  waitCap : Nat
  argv : List String := []
  inProcessCalls : Nat := 0
  deriving ToJson

/-- Whether a request gives its worker back for a tool call: only a call on an
external process, only while its level is under its cap of workerless waits, and
only while none of its calls runs in its own process. -/
@[conformance_family]
def givesTheWorkerBack : Family GivesTheWorkerBackInput Bool where
  inputs := [⟨"bash", 0, 0, [], 0⟩, ⟨"bash", 0, 1, [], 0⟩, ⟨"bash", 1, 1, [], 0⟩,
    ⟨"bash", 1, 2, [], 0⟩, ⟨"bash", 8, 8, [], 0⟩, ⟨"process", 0, 1, [], 0⟩,
    ⟨"process", 2, 1, [], 0⟩, ⟨"edit", 0, 1, [], 0⟩, ⟨"plugin_job_tool", 0, 8, [], 0⟩,
    ⟨"process", 0, 1, ["wait"], 0⟩, ⟨"process", 0, 1, ["read"], 0⟩,
    ⟨"process", 0, 1, ["list"], 0⟩, ⟨"process", 0, 1, ["help"], 0⟩,
    ⟨"process", 0, 1, ["cancel"], 0⟩, ⟨"bash", 0, 1, [], 1⟩, ⟨"bash", 0, 1, [], 2⟩,
    ⟨"process", 0, 1, ["wait"], 1⟩, ⟨"process", 0, 1, [], 0⟩,
    ⟨"process", 0, 1, ["help", "wait"], 0⟩, ⟨"process", 0, 1, ["wait", "--help"], 0⟩,
    ⟨"bash", 0, 1, ["--help"], 0⟩, ⟨"process", 0, 1, ["wait", "spawned:1"], 0⟩]
  model := fun i =>
    CanonicalOutput.Execution.WorkerCapacity.givesTheWorkerBackFor i.toolName i.waiting
      i.waitCap i.argv i.inProcessCalls

end Conformance.WorkerCapacityContracts
