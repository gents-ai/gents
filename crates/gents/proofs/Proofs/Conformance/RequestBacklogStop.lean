import Proofs.Conformance.Functions.Session
import Proofs.Conformance.Family

namespace Conformance.RequestBacklogStop

open Lean RequestBacklog

/-- A request in the store: `session` names its session, and `opened` says
whether that session exists when the stop runs. -/
structure StoredRow where
  state : RequestState
  scheduled : Bool
  fired : Bool
  trigger : Nat
  agent : Nat
  session : Nat
  opened : Bool
  refuses : Bool
  deriving ToJson

structure Input where
  trigger : Option Nat
  agent : Option Nat
  limits : List Nat
  rows : List StoredRow
  deriving ToJson

structure Run where
  stopped : Nat
  refused : Nat
  more : Bool
  states : List RequestState
  deriving ToJson

structure Output where
  runs : List Run
  /-- Every stored request is filed under its session (`create: session->invoke`),
  and no stop run writes or removes a session, so the sessions after all runs
  are the distinct filed sessions. -/
  sessions : Nat
  deriving ToJson

def StoredRow.row (r : StoredRow) : Row :=
  { state := r.state, scheduled := r.scheduled, fired := r.fired, trigger := r.trigger, agent := r.agent
    refuses := r.refuses }

def runs (s : Selection) : List Nat → List Row → List Run
  | [], _ => []
  | limit :: rest, rows =>
      let after := run s limit rows
      { stopped := remaining s rows - remaining s after
        refused := refused s limit rows
        more := more s limit rows
        states := after.map Row.state } :: runs s rest after

def fire (session : Nat) : StoredRow :=
  { state := .pending, scheduled := true, fired := true, trigger := 1, agent := 1, session, opened := false
    refuses := false }

/-- The runs of a stop over one backlog: each entry of `limits` is a run after
the previous one ended, as after a cancel or a restart. -/
@[conformance_family]
def backlogStop : Family Input Output where
  inputs :=
    [ -- a flood of distinct sessions, stopped a bounded run at a time
      ⟨some 1, none, [2, 2, 2], (List.range 5).map fire⟩
      -- fires that share one open session, beside a person's message in it
    , ⟨some 1, none, [10],
        [ { fire 1 with opened := true }, { fire 1 with opened := true }
        , { fire 1 with opened := true, fired := false } ]⟩
      -- another trigger's fires and settled requests are left
    , ⟨some 1, none, [10, 10],
        [ fire 1, { fire 2 with trigger := 2 }, { fire 3 with state := .completed }
        , { fire 4 with state := .claimed, opened := true }, fire 5 ]⟩
      -- an Agent's whole automated backlog, across its triggers
    , ⟨none, some 1, [10],
        [ fire 1, { fire 2 with trigger := 2 }, { fire 3 with agent := 2 }
        , { fire 4 with fired := false }, { fire 5 with scheduled := false } ]⟩
    , ⟨some 2, some 1, [1, 1],
        [ fire 1, { fire 2 with trigger := 2 }, { fire 3 with trigger := 2, agent := 2 } ]⟩
    , ⟨some 1, none, [5], []⟩
      -- refused requests use the whole attempt budget
    , ⟨some 1, none, [2, 4, 5],
        [ { fire 1 with refuses := true }, { fire 2 with refuses := true }
        , fire 3, fire 4, fire 5 ]⟩
      -- only refused requests are left
    , ⟨some 1, none, [1, 1, 1],
        [ fire 1, { fire 2 with refuses := true }, { fire 3 with refuses := true } ]⟩ ]
  model := fun i =>
    { runs := runs ⟨i.trigger, i.agent⟩ i.limits (i.rows.map StoredRow.row)
      sessions := (i.rows.map StoredRow.session).eraseDups.length }

end Conformance.RequestBacklogStop
