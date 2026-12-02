import Proofs.Clients.ClientShell.Transition

/-! A turn this shell sent, remembered for its session until a snapshot of
that session observes it (`hooks/sentTurnRecall.ts`).

Selecting another session drops the workflow that waits for a sent turn
(`workflowAfterSelectSession`), and the shell keeps one workflow, for the
selected session. Selecting the sent turn's session again would then show the
snapshot read before the turn was observed: no running turn, and nothing to
stream until the next full read lands. The recall keeps what the dropped
workflow knew, so selecting the session again waits for that turn once more.
A snapshot that observes the turn retires it, so a turn already shown is never
waited for again. -/

namespace SentTurnRecall

/-- The turns sent and not yet observed, newest first, one per session. -/
abbrev Recall := List (SessionId × RequestId)

/-- A sent turn replaces any older one remembered for its session. -/
def remember (recall : Recall) (sid : SessionId) (req : RequestId) : Recall :=
  (sid, req) :: recall.filter (fun entry => entry.1 != sid)

/-- Whether a snapshot shows the remembered turn of `sid` (`observesRequest`).
A session the snapshot does not hold shows nothing about it. -/
def observed (store : LocalStore) (sid : SessionId) (req : RequestId) : Bool :=
  match store.find sid with
  | some obs => decide (observesRequest obs req)
  | none => false

/-- A snapshot retires every remembered turn it observes. -/
def retire (recall : Recall) (store : LocalStore) : Recall :=
  recall.filter (fun entry => !observed store entry.1 entry.2)

/-- A turn no longer worth waiting for (the desktop's send deadline has passed,
and the send's own failure says so) is forgotten. -/
def forget (recall : Recall) (sid : SessionId) : Recall :=
  recall.filter (fun entry => entry.1 != sid)

def lookup (recall : Recall) (sid : SessionId) : Option RequestId :=
  (recall.find? (fun entry => entry.1 == sid)).map (·.2)

/-- Selecting `sid`: the shell's own rule first, then a remembered turn of
`sid` is waited for again where that rule leaves nothing to wait for. -/
def select (recall : Recall) (sid : SessionId) (w : SubmissionWorkflow) :
    SubmissionWorkflow :=
  match workflowAfterSelectSession sid w with
  | .idle => (lookup recall sid).elim .idle (fun req => .awaiting sid req)
  | cleared => cleared

/-- The shell's own rule waits only for the selected session's turn. -/
theorem after_select_waits_only_for_the_selected_session
    {sid s : SessionId} {r : RequestId} {w : SubmissionWorkflow}
    (h : workflowAfterSelectSession sid w = .awaiting s r) : s = sid := by
  cases w with
  | idle => simp [workflowAfterSelectSession] at h
  | submitting n o => simp [workflowAfterSelectSession] at h
  | blocked b => simp [workflowAfterSelectSession] at h
  | awaiting s' r' =>
    by_cases hs : s' = sid
    · simp [workflowAfterSelectSession, hs] at h
      exact h.1 ▸ rfl
    · simp [workflowAfterSelectSession, hs] at h

theorem lookup_remembered (recall : Recall) (sid : SessionId) (req : RequestId) :
    lookup (remember recall sid req) sid = some req := by
  simp [lookup, remember]

/-- With nothing remembered for the selected session, selecting it follows the
shell's rule unchanged (`select_session_clears_stale_awaiting` and its
siblings in `Theorems.lean` still hold). -/
theorem select_without_recall_follows_the_shell_rule
    (recall : Recall) (sid : SessionId) (w : SubmissionWorkflow)
    (h : lookup recall sid = none) :
    select recall sid w = workflowAfterSelectSession sid w := by
  unfold select
  cases hc : workflowAfterSelectSession sid w <;> simp [h]

/-- A forgotten turn is never waited for again: selecting its session follows
the shell's rule. -/
theorem a_forgotten_turn_follows_the_shell_rule
    (recall : Recall) (sid : SessionId) (w : SubmissionWorkflow) :
    select (forget recall sid) sid w = workflowAfterSelectSession sid w := by
  apply select_without_recall_follows_the_shell_rule
  simp [lookup, forget, List.find?_filter]

/-- Leaving a session while its sent turn waits, then selecting it again,
waits for that turn again, whatever was selected between. -/
theorem switching_back_waits_for_the_sent_turn_again
    (recall : Recall) (sid : SessionId) (req : RequestId) (w : SubmissionWorkflow)
    (h_left : workflowAfterSelectSession sid w = .idle) :
    select (remember recall sid req) sid w = .awaiting sid req := by
  unfold select
  rw [h_left]
  simp [lookup_remembered]

/-- Selecting a session waits, if at all, only for that session's turn. -/
theorem select_waits_only_for_the_selected_session
    (recall : Recall) (sid sid' : SessionId) (req : RequestId) (w : SubmissionWorkflow)
    (h : select recall sid w = .awaiting sid' req) : sid' = sid := by
  unfold select at h
  cases hc : workflowAfterSelectSession sid w with
  | idle =>
    rw [hc] at h
    cases hl : lookup recall sid <;> simp [hl] at h
    exact h.1.symm
  | awaiting s r =>
    rw [hc] at h
    simp at h
    obtain ⟨rfl, rfl⟩ := h
    exact after_select_waits_only_for_the_selected_session hc
  | submitting n o => rw [hc] at h; simp at h
  | blocked b => rw [hc] at h; simp at h

private theorem lookup_mem {recall : Recall} {sid : SessionId} {req : RequestId}
    (h : lookup recall sid = some req) : (sid, req) ∈ recall := by
  unfold lookup at h
  cases hf : recall.find? (fun entry => entry.1 == sid) with
  | none => simp [hf] at h
  | some entry =>
    simp [hf] at h
    have hmem := List.mem_of_find?_eq_some hf
    have hkey := List.find?_some hf
    simp at hkey
    obtain ⟨a, b⟩ := entry
    simp_all

/-- A snapshot that observes a sent turn retires it: selecting its session
afterwards never waits for that turn again, so a turn already shown, running
or finished, never brings the wait back. -/
theorem an_observed_turn_is_never_waited_for_again
    (recall : Recall) (store : LocalStore) (sid : SessionId) (req : RequestId)
    (w : SubmissionWorkflow) (h_obs : observed store sid req = true)
    (h_w : w ≠ .awaiting sid req) :
    select (retire recall store) sid w ≠ .awaiting sid req := by
  intro h
  unfold select at h
  cases hc : workflowAfterSelectSession sid w with
  | idle =>
    rw [hc] at h
    cases hl : lookup (retire recall store) sid with
    | none => simp [hl] at h
    | some req' =>
      simp [hl] at h
      subst h
      have hmem := lookup_mem hl
      simp [retire, List.mem_filter, h_obs] at hmem
  | awaiting s r =>
    rw [hc] at h
    simp only [SubmissionWorkflow.awaiting.injEq] at h
    obtain ⟨hs, hr⟩ := h
    apply h_w
    cases w with
    | idle => simp [workflowAfterSelectSession] at hc
    | submitting n o => simp [workflowAfterSelectSession] at hc
    | blocked b => simp [workflowAfterSelectSession] at hc
    | awaiting s' r' =>
      by_cases hsel : s' = sid
      · simp_all [workflowAfterSelectSession]
      · simp [workflowAfterSelectSession, hsel] at hc
  | submitting n o => rw [hc] at h; simp at h
  | blocked b => rw [hc] at h; simp at h

end SentTurnRecall
