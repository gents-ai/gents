namespace PromptAssembly.TailDedup

/-!
Forward tail deduplication of read-only tool results (`dedup`/`cases`).

Between compaction boundaries, the provider prompt prefix (`index < tailStart`)
must stay byte-identical so prompt/KV caches stay hot. When a newly appended
turn (`index ≥ tailStart`) repeats an identical read-only tool call with the
same output body in the same write epoch (no intervening non-read `Barrier`
call), only the newly appended tail result is replaced with a compact receipt
referencing the earliest un-stubbed matching call in live context.

The prefix is never mutated (`prefix_is_immutable`), results never expand
(`no_expansion`), and errors, attachments, already-stubbed results, non-read
calls, and small results below `minDedupBytes` are never rewritten.
-/

/-- Decision: minimum UTF-8 byte length of a read-only tool result before
forward tail deduplication replaces a duplicate tail result with a receipt. -/
def minDedupBytes : Nat := 200

/-- A tool-result observation in live context order (prefix `< tailStart`,
followed by newly appended tail results `≥ tailStart`). -/
structure Observation where
  callId : String
  tool : String
  args : String
  body : String
  isRead : Bool
  isError : Bool
  hasAttachments : Bool
  isStubbed : Bool
  deriving DecidableEq, Repr

/-- Compact model-facing receipt emitted when a tail duplicate is replaced. -/
def receipt (tool earlierCallId : String) (originalBytes : Nat) : String :=
  s!"[unchanged from earlier {tool} call {earlierCallId}; original_bytes={originalBytes}; reuse the earlier output in context]"

/-- Whether an observation may anchor or be replaced by forward tail dedup. -/
def eligible (obs : Observation) : Bool :=
  obs.isRead && !obs.isError && !obs.hasAttachments && !obs.isStubbed &&
    obs.body.utf8ByteSize ≥ minDedupBytes

private structure SeenEntry where
  epoch : Nat
  tool : String
  args : String
  body : String
  callId : String
  deriving DecidableEq, Repr

private def lookupSeen (seen : List SeenEntry) (epoch : Nat)
    (tool args body : String) : Option String :=
  (seen.find? fun entry =>
    entry.epoch == epoch && entry.tool == tool && entry.args == args && entry.body == body)
    |>.map SeenEntry.callId

private def step (tailStart : Nat) (idx epoch : Nat) (seen : List SeenEntry)
    (obs : Observation) : Nat × List SeenEntry × String :=
  if !obs.isRead then
    (epoch + 1, seen, obs.body)
  else if !eligible obs then
    (epoch, seen, obs.body)
  else
    match lookupSeen seen epoch obs.tool obs.args obs.body with
    | some earlierCallId =>
      if idx ≥ tailStart then
        let stub := receipt obs.tool earlierCallId obs.body.utf8ByteSize
        if stub.utf8ByteSize < obs.body.utf8ByteSize then
          (epoch, seen, stub)
        else
          (epoch, seen, obs.body)
      else
        (epoch, seen, obs.body)
    | none =>
      let entry : SeenEntry :=
        { epoch, tool := obs.tool, args := obs.args, body := obs.body, callId := obs.callId }
      (epoch, seen ++ [entry], obs.body)

private def dedupGo (tailStart idx epoch : Nat) (seen : List SeenEntry) :
    List Observation → List String
  | [] => []
  | obs :: rest =>
    let (epoch', seen', out) := step tailStart idx epoch seen obs
    out :: dedupGo tailStart (idx + 1) epoch' seen' rest

/-- Forward tail deduplication over `history`, leaving indices `< tailStart`
byte-identical and rewriting eligible duplicate tail results (`≥ tailStart`). -/
def dedup (tailStart : Nat) (history : List Observation) : List String :=
  dedupGo tailStart 0 0 [] history

private theorem step_prefix_unchanged (tailStart idx epoch : Nat) (seen : List SeenEntry)
    (obs : Observation) (hlt : idx < tailStart) :
    (step tailStart idx epoch seen obs).2.2 = obs.body := by
  unfold step
  split
  · rfl
  · split
    · rfl
    · cases lookupSeen seen epoch obs.tool obs.args obs.body with
      | none => rfl
      | some earlier =>
        have hnot : ¬(idx ≥ tailStart) := Nat.not_le.mpr hlt
        simp [hnot]

private theorem step_no_expansion (tailStart idx epoch : Nat) (seen : List SeenEntry)
    (obs : Observation) :
    (step tailStart idx epoch seen obs).2.2.utf8ByteSize ≤ obs.body.utf8ByteSize := by
  unfold step
  split
  · exact Nat.le_refl _
  · split
    · exact Nat.le_refl _
    · cases hlook : lookupSeen seen epoch obs.tool obs.args obs.body with
      | none => simp [hlook]
      | some earlier =>
        simp only [hlook]
        by_cases htail : idx ≥ tailStart
        · simp only [htail, ↓reduceIte]
          by_cases hlt : (receipt obs.tool earlier obs.body.utf8ByteSize).utf8ByteSize <
              obs.body.utf8ByteSize
          · simp [hlt, Nat.le_of_lt]
          · simp [hlt]
        · simp [htail]

private theorem step_ineligible_unchanged (tailStart idx epoch : Nat) (seen : List SeenEntry)
    (obs : Observation) (h : eligible obs = false) :
    (step tailStart idx epoch seen obs).2.2 = obs.body := by
  unfold step
  split
  · rfl
  · simp [h]

private theorem dedupGo_length (tailStart idx epoch : Nat) (seen : List SeenEntry)
    (history : List Observation) :
    (dedupGo tailStart idx epoch seen history).length = history.length := by
  induction history generalizing idx epoch seen with
  | nil => rfl
  | cons obs rest ih =>
    simp [dedupGo, ih]

theorem dedup_length (tailStart : Nat) (history : List Observation) :
    (dedup tailStart history).length = history.length :=
  dedupGo_length tailStart 0 0 [] history

private theorem dedupGo_getElem?_prefix (tailStart idx epoch : Nat) (seen : List SeenEntry)
    (history : List Observation) (i : Nat) (hlt : idx + i < tailStart) :
    (dedupGo tailStart idx epoch seen history)[i]? = (history[i]?.map Observation.body) := by
  induction history generalizing idx epoch seen i with
  | nil => rfl
  | cons obs rest ih =>
    cases i with
    | zero =>
      simp only [dedupGo, List.getElem?_cons_zero, Option.map_some]
      exact congrArg some (step_prefix_unchanged tailStart idx epoch seen obs (by omega))
    | succ j =>
      simp only [dedupGo, List.getElem?_cons_succ]
      exact ih (idx + 1) _ _ j (by omega)

theorem prefix_is_immutable (tailStart : Nat) (history : List Observation) (i : Nat)
    (hlt : i < tailStart) :
    (dedup tailStart history)[i]? = (history[i]?.map Observation.body) :=
  dedupGo_getElem?_prefix tailStart 0 0 [] history i (by omega)

private theorem dedupGo_no_expansion (tailStart idx epoch : Nat) (seen : List SeenEntry)
    (history : List Observation) (i : Nat) (out : String) (obs : Observation)
    (hout : (dedupGo tailStart idx epoch seen history)[i]? = some out)
    (hobs : history[i]? = some obs) :
    out.utf8ByteSize ≤ obs.body.utf8ByteSize := by
  induction history generalizing idx epoch seen i with
  | nil => cases hobs
  | cons head rest ih =>
    cases i with
    | zero =>
      simp only [dedupGo, List.getElem?_cons_zero, Option.some.injEq] at hout hobs
      subst hobs
      subst hout
      exact step_no_expansion tailStart idx epoch seen head
    | succ j =>
      simp only [dedupGo, List.getElem?_cons_succ] at hout hobs
      exact ih (idx + 1) _ _ j hout hobs

theorem no_expansion (tailStart : Nat) (history : List Observation) (i : Nat)
    (out : String) (obs : Observation)
    (hout : (dedup tailStart history)[i]? = some out)
    (hobs : history[i]? = some obs) :
    out.utf8ByteSize ≤ obs.body.utf8ByteSize :=
  dedupGo_no_expansion tailStart 0 0 [] history i out obs hout hobs

private theorem dedupGo_ineligible_unchanged (tailStart idx epoch : Nat) (seen : List SeenEntry)
    (history : List Observation) (i : Nat) (obs : Observation)
    (hobs : history[i]? = some obs) (hinel : eligible obs = false) :
    (dedupGo tailStart idx epoch seen history)[i]? = some obs.body := by
  induction history generalizing idx epoch seen i with
  | nil => cases hobs
  | cons head rest ih =>
    cases i with
    | zero =>
      simp only [List.getElem?_cons_zero, Option.some.injEq] at hobs
      subst hobs
      simp only [dedupGo, List.getElem?_cons_zero]
      exact congrArg some (step_ineligible_unchanged tailStart idx epoch seen head hinel)
    | succ j =>
      simp only [dedupGo, List.getElem?_cons_succ] at hobs ⊢
      exact ih (idx + 1) _ _ j hobs

theorem ineligible_never_rewritten (tailStart : Nat) (history : List Observation) (i : Nat)
    (obs : Observation) (hobs : history[i]? = some obs) (hinel : eligible obs = false) :
    (dedup tailStart history)[i]? = some obs.body :=
  dedupGo_ineligible_unchanged tailStart 0 0 [] history i obs hobs hinel

structure DedupCase where
  name : String
  tailStart : Nat
  history : List Observation
  expected : List String

def dedupCase (name : String) (tailStart : Nat) (history : List Observation) : DedupCase :=
  { name, tailStart, history, expected := dedup tailStart history }

private def repeatChar (c : Char) (n : Nat) : String :=
  String.mk (List.replicate n c)

private def readObs (callId tool args body : String) : Observation :=
  { callId, tool, args, body, isRead := true, isError := false,
    hasAttachments := false, isStubbed := false }

private def writeObs (callId tool args body : String) : Observation :=
  { callId, tool, args, body, isRead := false, isError := false,
    hasAttachments := false, isStubbed := false }

def cases : List DedupCase :=
  let body200 := repeatChar 'x' minDedupBytes
  let body199 := repeatChar 'x' (minDedupBytes - 1)
  let multibyte200 := repeatChar 'é' 100
  let longId := repeatChar 'i' 140
  [ dedupCase "tail_duplicate_replaced_with_earliest_anchor" 1
      [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200
      , readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200 ]
  , dedupCase "prefix_duplicate_never_mutated" 2
      [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200
      , readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200 ]
  , dedupCase "three_reads_point_to_earliest_anchor" 2
      [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200
      , readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200
      , readObs "call_3" "read" "{\"path\":\"a.rs\"}" body200 ]
  , dedupCase "write_epoch_blocks_cross_write_dedup" 2
      [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200
      , writeObs "call_2" "edit" "{\"path\":\"a.rs\"}" "ok"
      , readObs "call_3" "read" "{\"path\":\"a.rs\"}" body200 ]
  , dedupCase "changed_body_not_deduped" 1
      [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200
      , readObs "call_2" "read" "{\"path\":\"a.rs\"}" (repeatChar 'y' minDedupBytes) ]
  , dedupCase "changed_args_not_deduped" 1
      [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200
      , readObs "call_2" "read" "{\"path\":\"b.rs\"}" body200 ]
  , dedupCase "below_min_bytes_not_deduped" 1
      [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body199
      , readObs "call_2" "read" "{\"path\":\"a.rs\"}" body199 ]
  , dedupCase "multibyte_200_bytes_deduped" 1
      [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" multibyte200
      , readObs "call_2" "read" "{\"path\":\"a.rs\"}" multibyte200 ]
  , dedupCase "stubbed_prefix_never_anchors" 1
      [ { readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200 with isStubbed := true }
      , readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200 ]
  , dedupCase "error_tail_never_deduped" 1
      [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200
      , { readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200 with isError := true } ]
  , dedupCase "attachment_tail_never_deduped" 1
      [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200
      , { readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200 with hasAttachments := true } ]
  , dedupCase "no_expansion_floor_keeps_body_when_receipt_not_shorter" 1
      [ readObs longId "read" "{\"path\":\"a.rs\"}" body200
      , readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200 ]
  , dedupCase "same_turn_duplicate_reads_dedup_second_against_first" 0
      [ readObs "call_1" "read" "{\"path\":\"a.rs\"}" body200
      , readObs "call_2" "read" "{\"path\":\"a.rs\"}" body200 ]
  , dedupCase "non_read_duplicate_never_deduped" 1
      [ writeObs "call_1" "bash" "{\"command\":\"ls\"}" body200
      , writeObs "call_2" "bash" "{\"command\":\"ls\"}" body200 ] ]

end PromptAssembly.TailDedup
