import Proofs.Store.Views

namespace TaskInventory

structure Row where
  node : String
  agent : String
  task : String
  deriving DecidableEq, Repr

def select (scope : ReadViews.Scope) (node : String) (reader : Option String)
    (readable : String → Row → Bool) (task : Option String) (documents : List Row) : List Row :=
  (ReadViews.rows scope node reader Row.node Row.agent readable documents).filter fun row =>
    task.isNone || task == some row.task

theorem rows_are_readable (scope : ReadViews.Scope) (node : String) (reader : Option String)
    (readable : String → Row → Bool) (task : Option String) (documents : List Row)
    (row : Row) (selected : row ∈ select scope node reader readable task documents) :
    ∃ actor, reader = some actor ∧ readable actor row = true := by
  have member := (List.mem_filter.mp selected).1
  exact ReadViews.rows_subset_readable scope node reader Row.node Row.agent readable documents row member

theorem selected_agent_rows_stay_with_selected (node actor selected : String)
    (readable : String → Row → Bool) (task : Option String) (documents : List Row)
    (row : Row)
    (selectedRow : row ∈ select (.selectedAgent selected) node (some actor) readable task documents) :
    row.agent = selected := by
  have member := (List.mem_filter.mp selectedRow).1
  exact ReadViews.selected_agent_rows_stay_with_selected node actor selected
    Row.node Row.agent readable documents row member

theorem selected_agent_rows_respect_reader_acp (node actor selected : String)
    (readable : String → Row → Bool) (task : Option String) (documents : List Row)
    (row : Row)
    (selectedRow : row ∈ select (.selectedAgent selected) node (some actor) readable task documents) :
    readable actor row = true := by
  have member := (List.mem_filter.mp selectedRow).1
  exact ReadViews.selected_agent_rows_respect_reader_acp node actor selected
    Row.node Row.agent readable documents row member

theorem selected_agent_excludes_distinct_reader (node actor selected : String)
    (distinct : actor ≠ selected)
    (readable : String → Row → Bool) (task : Option String) (documents : List Row)
    (row : Row) (ownedByReader : row.agent = actor) :
    row ∉ select (.selectedAgent selected) node (some actor) readable task documents := by
  intro selectedRow
  have member := (List.mem_filter.mp selectedRow).1
  exact ReadViews.selected_agent_excludes_distinct_reader node actor selected distinct
    Row.node Row.agent readable documents row ownedByReader member

def selection (scope : ReadViews.ScopeKind) (otherNode otherAgent readerAllowed filterTask : Bool) :
    List String :=
  let node := if otherNode then "other-node" else "node"
  let agent := if otherAgent then "other-agent" else "reader"
  let documents := [Row.mk node agent "alpha", Row.mk node agent "zeta"]
  (select (scope.resolve "other-agent") "node" (some "reader") (fun _ _ => readerAllowed)
    (if filterTask then some "zeta" else none) documents).map Row.task

end TaskInventory
