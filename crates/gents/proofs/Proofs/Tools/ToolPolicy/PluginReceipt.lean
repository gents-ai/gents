namespace ToolPolicy.PluginReceipt

inductive Verdict where
  | admissionRefused | executionError | success | refused | outOfFuel
  | outOfMemory | timeout | badOutput | failed
  deriving DecidableEq, Repr

def Verdict.spelling : Verdict → String
  | .admissionRefused => "admission_refused"
  | .executionError => "execution_error"
  | .success => "success"
  | .refused => "refused"
  | .outOfFuel => "out_of_fuel"
  | .outOfMemory => "out_of_memory"
  | .timeout => "timeout"
  | .badOutput => "bad_output"
  | .failed => "failed"

structure Receipt where
  evidence : String
  output : Option String
  verdict : Verdict
  deriving DecidableEq, Repr

inductive Terminal where
  | completed | failed | timedOut | cancelled
  deriving DecidableEq, Repr

def Terminal.spelling : Terminal → String
  | .completed => "completed"
  | .failed => "failed"
  | .timedOut => "timedOut"
  | .cancelled => "cancelled"

def published (terminal : Terminal) (receipt : Receipt) : Receipt :=
  match terminal with
  | .completed => receipt
  | _ => { receipt with
      output := none
      verdict := if receipt.verdict = .success then
        (if terminal = .timedOut then .timeout else .executionError)
        else receipt.verdict }

theorem published_output_requires_completion (terminal : Terminal) (receipt : Receipt)
    (h : (published terminal receipt).output.isSome = true) : terminal = .completed := by
  cases terminal <;> simp_all [published]

theorem published_success_requires_completion (terminal : Terminal) (receipt : Receipt)
    (h : (published terminal receipt).verdict = .success) : terminal = .completed := by
  cases terminal <;> simp only [published] at h
  · rfl
  all_goals (by_cases hs : receipt.verdict = .success <;> simp_all)

inductive Decision where
  | commit | adopt | replay | conflict
  deriving DecidableEq, Repr

def Decision.spelling : Decision → String
  | .commit => "commit"
  | .adopt => "adopt"
  | .replay => "replay"
  | .conflict => "conflict"

def decide (terminal : Bool) (existing : Option Receipt) (receipt : Receipt) : Decision :=
  match terminal, existing with
  | false, none => .commit
  | false, some _ => .conflict
  | true, none => .adopt
  | true, some prior => if prior = receipt then .replay else .conflict

structure Row where
  terminal : Bool
  receipt : Option Receipt
  deriving DecidableEq, Repr

def Row.wellFormed (row : Row) : Prop := row.receipt.isSome = true → row.terminal = true

def step (row : Row) (terminal : Terminal) (receipt : Receipt) : Row :=
  match decide row.terminal row.receipt (published terminal receipt) with
  | .commit => ⟨true, some (published terminal receipt)⟩
  | _ => row

theorem step_preserves_wellFormed (row : Row) (terminal : Terminal) (receipt : Receipt)
    (h : row.wellFormed) : (step row terminal receipt).wellFormed := by
  unfold step
  split
  · intro _; rfl
  · exact h

theorem terminal_row_is_final (row : Row) (terminal : Terminal) (receipt : Receipt)
    (h : row.terminal = true) : step row terminal receipt = row := by
  obtain ⟨t, existing⟩ := row
  subst h
  cases existing with
  | none => rfl
  | some prior =>
    simp only [step, decide]
    by_cases hp : prior = published terminal receipt <;> simp [hp]

theorem running_row_commits_published (terminal : Terminal) (receipt : Receipt) :
    step ⟨false, none⟩ terminal receipt = ⟨true, some (published terminal receipt)⟩ := rfl

theorem terminal_absence_never_backfilled (receipt : Receipt) :
    decide true none receipt = .adopt := rfl

theorem replay_requires_identical_evidence (prior receipt : Receipt)
    (h : decide true (some prior) receipt = .replay) : prior = receipt := by
  simp only [decide] at h
  split at h <;> simp_all

theorem shared_row_second_receipt_conflicts (terminal : Terminal) (first second : Receipt)
    (hne : published terminal first ≠ published terminal second) :
    let row := step ⟨false, none⟩ terminal first
    decide row.terminal row.receipt (published terminal second) = .conflict := by
  simp only [step, decide, hne, ↓reduceIte]

/-- Classification of a `config batch` operation for upfront batch admission.
`help` takes precedence over `nestedBatch` and `pluginRun`, matching
`ConfigCommandTool::dispatch`. -/
inductive ConfigBatchItem where
  | ordinary | help | nestedBatch | pluginRun
  deriving DecidableEq, Repr

def ConfigBatchItem.producesPluginReceipt : ConfigBatchItem → Bool
  | .pluginRun => true
  | _ => false

inductive BatchAdmission where
  | admitted
  | rejectedNestedBatch (index : Nat)
  | rejectedPluginRun (index : Nat)
  deriving DecidableEq, Repr

def admitBatchAt : Nat → List ConfigBatchItem → BatchAdmission
  | _, [] => .admitted
  | idx, item :: rest =>
    match item with
    | .nestedBatch => .rejectedNestedBatch idx
    | .pluginRun => .rejectedPluginRun idx
    | .ordinary | .help => admitBatchAt (idx + 1) rest

def admitBatch (items : List ConfigBatchItem) : BatchAdmission :=
  admitBatchAt 0 items

def batchPluginReceipts (items : List ConfigBatchItem) : Nat :=
  (items.filter ConfigBatchItem.producesPluginReceipt).length

private theorem admitBatchAt_admitted_excludes_forbidden (idx : Nat)
    (items : List ConfigBatchItem) (h : admitBatchAt idx items = .admitted) :
    ∀ item ∈ items, item ≠ .pluginRun ∧ item ≠ .nestedBatch := by
  induction items generalizing idx with
  | nil =>
    intro _ hm
    cases hm
  | cons x xs ih =>
    cases x with
    | nestedBatch => simp [admitBatchAt] at h
    | pluginRun => simp [admitBatchAt] at h
    | ordinary | help =>
      intro item hm
      rcases List.mem_cons.mp hm with rfl | hmem
      · exact ⟨by decide, by decide⟩
      · exact ih (idx + 1) h item hmem

theorem admitted_batch_emits_zero_plugin_receipts (items : List ConfigBatchItem)
    (h : admitBatch items = .admitted) :
    batchPluginReceipts items = 0 := by
  have hno := admitBatchAt_admitted_excludes_forbidden 0 items h
  unfold batchPluginReceipts
  have hfilter : items.filter ConfigBatchItem.producesPluginReceipt = [] := by
    rw [List.filter_eq_nil_iff]
    intro item hm
    cases item with
    | pluginRun => exact absurd rfl (hno .pluginRun hm).1
    | ordinary | help | nestedBatch => simp [ConfigBatchItem.producesPluginReceipt]
  simp [hfilter]

theorem batch_with_plugin_run_is_rejected (items : List ConfigBatchItem)
    (h : ConfigBatchItem.pluginRun ∈ items) :
    admitBatch items ≠ .admitted := by
  intro hadm
  exact (admitBatchAt_admitted_excludes_forbidden 0 items hadm .pluginRun h).1 rfl

theorem batch_with_nested_batch_is_rejected (items : List ConfigBatchItem)
    (h : ConfigBatchItem.nestedBatch ∈ items) :
    admitBatch items ≠ .admitted := by
  intro hadm
  exact (admitBatchAt_admitted_excludes_forbidden 0 items hadm .nestedBatch h).2 rfl

end ToolPolicy.PluginReceipt
