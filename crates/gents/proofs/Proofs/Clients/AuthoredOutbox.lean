namespace ClientAuthoredOutbox

inductive Reservation where
  | insert | retained | refused | withdrawn
  deriving BEq, DecidableEq, Repr

/-- Local retention precedes remote preparation. An existing submission keeps
its exact authored binding, including after runtime acknowledgement. An identity
the person took back (`takenBack`) stays taken back: a send of it that comes
later saves nothing, also when nothing was saved when it was taken back. -/
def reserve (localSigner bindingValid retainedExists same takenBack : Bool) : Reservation :=
  if !localSigner || !bindingValid then .refused
  else if takenBack then .withdrawn
  else if !retainedExists then .insert
  else if same then .retained else .refused

/-- A remote preparation is written once. Losing an acknowledgement cannot
replace its signature, identity, expiry or request input. -/
def prepare (bindingMatches pending retainedExists same : Bool) : Reservation :=
  if !bindingMatches then .refused
  else if !pending then .retained
  else if !retainedExists then .insert
  else if same then .retained else .refused

/-- An authored intent leaves the pending queue on the bound runtime's
confirmed receipt, or when the person who wrote it takes it back (`withdraw`).
Unreachability and denied access retain it, and so does a runtime that cannot
take its files. -/
def acknowledge (bindingMatches runtimeConfirmed : Bool) : Bool :=
  bindingMatches && runtimeConfirmed

inductive Withdrawal where
  | withdrawn | inDoubt | delivered | refused
  deriving BEq, DecidableEq, Repr

/-- What taking a saved send back answers, read under the delivery lock, so no
delivery of it is under way. Taking back leaves the identity taken back, so no
later send of it is saved (`reserve`), also when nothing was saved yet. A send
handed on before (`sent`: a prepared chat request or a signed Goal command) can
still land after the runtime said it does not have it: it is taken back
`inDoubt`. Repeating the withdrawal answers what the first one did: for a taken
back identity, `sent` is what the first withdrawal saw. An acknowledged record is
a message the runtime holds; it stays and the person is told. -/
def withdraw (bindingMatches retainedExists pending takenBack sent : Bool) : Withdrawal :=
  if !bindingMatches then .refused
  else if takenBack then (if sent then .inDoubt else .withdrawn)
  else if retainedExists && !pending then .delivered
  else if sent then .inDoubt
  else .withdrawn

/-- A pending intent as delivery sees it. -/
structure SavedSend where
  id : String
  hasFiles : Bool
  deriving DecidableEq, Repr

/-- Whether the runtime can take a saved send. `takesFiles` is the runtime's
answer (`Enrollment.capturedInputCompatible`), asked only when a saved send has
files, and `none` when it could not be read. Only a runtime that answered that
it takes files gets them; a send without files goes whatever the answer. -/
def SavedSend.deliverable (takesFiles : Option Bool) (send : SavedSend) : Bool :=
  takesFiles == some true || !send.hasFiles

/-- Ordinary reconnect delivery selects the earliest retained intent the runtime
can take, and passes over the others: they stay saved, and one old runtime does
not hold back messages without files, nor does a runtime whose answer could not
be read. Explicit steering selects only the named pending intent and leaves its
neighbours. -/
def select (pending : List SavedSend) (takesFiles : Option Bool) (steer : Option String) :
    Option String :=
  let ready := (pending.filter (SavedSend.deliverable takesFiles)).map (·.id)
  match steer with
  | none => ready.head?
  | some id => if ready.contains id then some id else none

/-- A landed ordinary send with a local authored reservation can recover its
receipt only after validating the whole original binding. A route-only
recovery with no available authored proposal can still report the held
request. Lookup of the binding follows observation of the receipt, since the
reservation is durable before any publisher can produce that receipt. -/
def requiresRetainedChatBinding (ordinary localBinding : Bool) : Bool :=
  ordinary && localBinding

theorem landed_ordinary_reservation_checks_binding :
    requiresRetainedChatBinding true true = true := rfl

def reservationToken : Reservation → String
  | .insert => "insert" | .retained => "retained" | .refused => "refused"
  | .withdrawn => "withdrawn"

theorem changed_input_is_refused (localSigner bindingValid : Bool) :
    reserve localSigner bindingValid true false false = .refused := by
  cases localSigner <;> cases bindingValid <;> rfl

/-- Nothing taken back is saved again, so nothing taken back goes out from here. -/
theorem taken_back_is_never_saved (localSigner bindingValid retainedExists same : Bool) :
    reserve localSigner bindingValid retainedExists same true ≠ .insert ∧
      reserve localSigner bindingValid retainedExists same true ≠ .retained := by
  cases localSigner <;> cases bindingValid <;> simp [reserve]

theorem unavailable_runtime_retains_intent (bindingMatches : Bool) :
    acknowledge bindingMatches false = false := by simp [acknowledge]

theorem unrelated_receipt_retains_intent (confirmed : Bool) :
    acknowledge false confirmed = false := by simp [acknowledge]

theorem confirmed_preparation_is_not_replaced (retainedExists same : Bool) :
    prepare true false retainedExists same = .retained := rfl

/-- A runtime that takes files gets the saved sends in the order they were
written. -/
theorem ordinary_delivery_is_fifo (pending : List SavedSend) :
    select pending (some true) none = pending.head?.map (·.id) := by
  cases pending <;> simp [select, SavedSend.deliverable]

theorem sends_without_files_are_fifo (pending : List SavedSend) (takesFiles : Option Bool)
    (plain : ∀ send ∈ pending, send.hasFiles = false) :
    select pending takesFiles none = pending.head?.map (·.id) := by
  cases pending with
  | nil => simp [select]
  | cons first rest => simp [select, SavedSend.deliverable, plain first (by simp)]

/-- A send without files behind ones with files goes when the runtime refuses
files or its answer could not be read. -/
theorem send_behind_a_refused_one_is_selected (refused : List SavedSend) (send : SavedSend)
    (rest : List SavedSend) (takesFiles : Option Bool) (unanswered : takesFiles ≠ some true)
    (files : ∀ other ∈ refused, other.hasFiles = true) (plain : send.hasFiles = false) :
    select (refused ++ send :: rest) takesFiles none = some send.id := by
  have passed : refused.filter (SavedSend.deliverable takesFiles) = [] := by
    simp only [List.filter_eq_nil_iff]
    intro other member
    simp [SavedSend.deliverable, files other member, unanswered]
  simp [select, passed, SavedSend.deliverable, plain]

theorem an_unread_answer_holds_back_only_files (held : List SavedSend) (send : SavedSend)
    (rest : List SavedSend) (files : ∀ other ∈ held, other.hasFiles = true)
    (plain : send.hasFiles = false) :
    select (held ++ send :: rest) none none = some send.id :=
  send_behind_a_refused_one_is_selected held send rest none (by simp) files plain

/-- A selected send is one the runtime can take: a refused one is never attempted,
so it stays pending. -/
theorem selected_send_is_deliverable (pending : List SavedSend) (takesFiles : Option Bool)
    (steer : Option String) (id : String) (selected : select pending takesFiles steer = some id) :
    ∃ send ∈ pending, send.id = id ∧ send.deliverable takesFiles = true := by
  have ready : id ∈ (pending.filter (SavedSend.deliverable takesFiles)).map (·.id) := by
    cases steer with
    | none => exact List.mem_of_mem_head? (by simpa [select] using selected)
    | some named =>
        simp only [select] at selected
        split at selected
        · rename_i present
          cases selected
          simpa using present
        · contradiction
  simp only [List.mem_map, List.mem_filter] at ready
  obtain ⟨send, ⟨member, deliverable⟩, same⟩ := ready
  exact ⟨send, member, same, deliverable⟩

theorem explicit_steer_keeps_queue (pending : List SavedSend) (send : SavedSend)
    (takesFiles : Option Bool) (present : send ∈ pending)
    (deliverable : send.deliverable takesFiles = true) :
    select pending takesFiles (some send.id) = some send.id := by
  simp only [select, List.contains_iff_mem, List.mem_map, List.mem_filter, ite_eq_left_iff]
  exact fun absent => absurd ⟨send, ⟨present, deliverable⟩, rfl⟩ absent

/-- A send that was taken back or acknowledged has left the pending queue and is
never selected, steered to or not. -/
theorem removed_send_is_never_selected (pending : List SavedSend) (takesFiles : Option Bool)
    (steer : Option String) (id : String) :
    select (pending.filter (·.id != id)) takesFiles steer ≠ some id := by
  intro selected
  obtain ⟨send, member, same, _⟩ := selected_send_is_deliverable _ _ _ _ selected
  simp [same] at member

theorem only_an_unacknowledged_send_is_taken_back (bindingMatches pending sent : Bool)
    (taken : withdraw bindingMatches true pending false sent = .withdrawn) : pending = true := by
  cases bindingMatches <;> cases pending <;> cases sent <;> simp_all [withdraw]

/-- A send that may be on its way is never said to be taken back for certain. -/
theorem a_send_on_its_way_is_never_withdrawn_for_certain
    (bindingMatches retainedExists pending takenBack : Bool) :
    withdraw bindingMatches retainedExists pending takenBack true ≠ .withdrawn := by
  cases bindingMatches <;> cases retainedExists <;> cases pending <;> cases takenBack <;>
    simp [withdraw]

/-- The first withdrawal finds a pending record or none; a repeat finds what it
left and answers the same. -/
theorem taking_back_twice_answers_the_same (retainedExists sent : Bool) :
    withdraw true true false true sent = withdraw true retainedExists retainedExists false sent := by
  cases retainedExists <;> cases sent <;> rfl

/-- A new chat derives its missing session identity from the stable authored
submission identity. Replaying the same input cannot allocate another session. -/
def sessionBinding (submission : String) (session : Option String) : String :=
  session.getD submission

theorem session_binding_replay (submission : String) :
    sessionBinding submission none = submission := rfl

end ClientAuthoredOutbox
