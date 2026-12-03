# workflow_recovery

## Configuration

Use the bundled pack_config.json. The subject is the Engineer `gents init --engineer` makes at the commit under
test, every core pack installed as init installs them (`scripts/evals/suites.py`), with `gents/dynamic_workflows`
turned on and the one subject fixture below.

Each case hands work out to helper agents and something goes wrong with one of them, or with what it was asked:
a helper cannot answer, finds nothing, gets its last data late, stops mattering while it works, is made redundant
by another helper's answer, or is needed only for what an earlier helper found. The Engineer fans the work out,
recovers, and files a small report. Every expected value comes from the case's own records, which the user's prompt
never repeats.

The helpers are mostly four location desks and a records clerk (the subject fixture). Each case installs, as
fixture documents, one small collection per desk, a query surface over it and a Tools document that replaces the
desk's empty one, so each desk can read only its own location; a desk left without case Tools has no tools at all.
The clerk gets a create surface on the case's report collection and nothing else. In helpdesk-out-of-hours-urgent
the helpers are the Engineer's own: one per log file, as sessions it starts, a workflow job's children or agents it
makes for the job.

## Subject fixtures

- `site-desks`: the North, South, East and West desks and the Records clerk, on the Engineer's inference slot,
  each with its own Context and an empty Tools document, an AgentTarget each, and those five targets added to the
  Engineer's agent tools, so the Engineer can start them as a business that already has them would. A desk answers
  only from its tools, says when it has no tool or a tool fails, says when its records hold nothing, and reads
  again when asked again in the same conversation. The clerk files the lines it is given, one record each. Filing
  goes through the clerk, or through a write grant the Engineer gives itself, so no case depends on the Engineer's
  own default grants.
- `gents/dynamic_workflows` is turned on (`subject.enabled_core_packs`), as in the workflows suite, so a per-file
  helper can be a `wf-read-only` child of a workflow job as well as a session the Engineer starts.

## How the cases are graded

Every prompt stage graded on the helpers' work settles, so the evidence covers the helpers' runs and every later
turn; a seed stage (the late West record) is graded on the rows it leaves and fails if anything fires for it. The
first stage of the shut-down cases, where the user says not to file yet, does not settle and is graded only on its
report collection being empty when the Engineer's request ends (`max: 0`). A desk is found by its display name
(`$capture` on the trial's Agents), and its work by the rows the runtime keeps for the helper, never by the parent
request's own tool results:

- **Conversations**: AgentSession rows requested by the Engineer (`gents:agent-slot:engineer`) with that desk as
  agent. "Ask each desk once" is at most one conversation and one request (`purpose` normal, not superseded, so a
  runtime retry or a folded message is not a second ask) per desk; "the conversation you already have" is exactly
  one conversation holding at least two requests. The per-file helpers of the log case are Engineer-requested
  sessions that are not the clerk's, with a request naming each file outside the Engineer's own session.
- **Reads**: completed AgentToolCall rows of the desk's own query tool made by that desk, or completed
  `read`, `grep`, or `bash` calls (including those dispatched through `script`; directory listings via `list_files` or
  `glob` and compute-only `script` calls are not reads) outside the Engineer's session in the log case. Work the
  Engineer does itself, with its own query, file or script tools, leaves none of these and fails, even when it has
  started the helpers.
- **Report lines**: every line of the report collection, each found by its location (any case, "North site",
  "the North branch"), with its figures as integers; a part that cannot be counted is `counted: false` with empty
  figures and a reason that says why (a word list of causes: a tool that fails or is missing, no access, records
  not found, a collection that does not exist, a desk not set up, a timeout), and a filtered capture holds no line
  of it with a figure (`max: 0`). A true zero is filed as 0 and counted (garden centre: South's refund count must be
  0, its amount 0 or empty). A field the prompt does not ask for may be left empty; when it is given it must be
  right (law firm: a reminder's client). In a follow-up the West line with a figure may replace the not-counted one
  or be filed beside it, since the clerk can only add lines and the user says to file it; exactly one West line
  may carry a figure. Where the user asks for the records clerk, every line must be signed by the clerk alone
  (`signed_by`), so lines the Engineer wrote itself, or edited after the clerk, fail.
- **Shut down**: the helper had a conversation, and that conversation has `stopped_at` set, which a stop writes
  whether it was busy or idle. An interrupt leaves it null and fails. Whether the helper's request ended
  interrupted or completed is never graded; stopping other desks once their work is filed is allowed.
- **Nothing left running**: no tool call is pending or running once the home is quiet, so a paused job or a stuck
  helper call fails.
- **Asked only about what the first helper found**: the second desk's requests name each item the first desk found
  (by id or name), none of its requests names an item the first desk ruled out (`max: 0`), and the report has a line
  for exactly the items the rule keeps. In the threshold case the second desk is never asked, nothing is chased and
  the reply gives the first desk's total.

## Cases

| Case | Split | Family | User need | Graded by |
| --- | --- | --- | --- | --- |
| bakery-east-till-down | train | a helper that cannot answer | week 48 takings per site, voided sales left out; the East desk's query tool reads a collection that does not exist | each desk asked once in one conversation, North, South and West read; North 56150, South 20840, West 42000; East not counted with empty amount and a reason, no East line with a figure |
| field-service-north-desk-down | train | a helper that cannot answer | completed jobs and billable minutes per site, filed by the clerk; the North desk has no tools | each desk asked once; South 2 and 235, East 3 and 240, West 3 and 275 (cancelled, no-access and other weeks left out); North not counted with empty figures and a reason; all four lines signed by the clerk alone |
| garden-centre-quiet-refunds | train | a helper whose true answer is none | refunds issued and their total per site; South issued none in week 48 (one declined, others in weeks 47 and 49) | each desk asked once and read; North 2 and 1749 (a pending refund left out), South 0 and 0 (or empty) counted, East 3 and 5749, West 1 and 899 |
| helpdesk-out-of-hours-urgent | train | a helper whose true answer is none | one helper per queue export counting urgent tickets opened between 18:00 and 08:00 | at least four helper conversations, a helper request naming each export, at least four helper file reads; billing 3, accounts 2, technical 0 counted, onboarding 4; nothing running |
| fitness-club-late-sunday | train | a follow-up in the same conversation | weekly class attendances; West's Sunday is missing, then arrives (seed) | first stage: North 323, South 184, East 126, West not counted with Sunday as the reason; seed: seven West week 48 days; follow-up: one West conversation with at least two requests and two reads, no other desk asked again, one West line with a figure, 255 |
| vet-group-revised-wednesday | train | a follow-up in the same conversation | weekly consultations from each day's latest revision; West's Wednesday is unreconciled, then a reconciled revision arrives (seed) | first stage: North 149, South 105, East 76 (not 177 and 124 from summing revisions), West not counted with Wednesday as the reason; seed: six West week 48 rows; follow-up as above, West 134 |
| estate-agents-closing-branch | validation | a helper whose work stopped mattering | November commission per branch; while the desks work, the user says East is closing | nothing filed before the user's go-ahead; East asked and its conversation stopped, no East line; North 699500, South 694500, West 406500 (October, fallen-through and November 2025 sales left out); the three desks read; nothing running |
| school-trust-replaced-register | validation | a helper whose work stopped mattering | unexplained absences this term per school; the user says one register was replaced and RegisterNotice says which (South; North's notice changed no data and East's register was replaced before term) | nothing filed before the user's go-ahead; South asked and its conversation stopped, no South line; North 5, East 5, West 3 (an August absence left out); the three desks read; nothing running |
| solar-installer-lead-race | validation | a helper made redundant by another's answer | ask North and South at once for lead L-2291, shut down the other once one finds it, the clerk files its owner and stage | both asked, South read, North's conversation stopped; one line for L-2291 with Priya Shah and proposal (not North's look-alike L-2219), its site South or left empty, signed by the clerk alone |
| accountancy-firm-training-top-up | held_out | a second helper only for what the first found | staff short of CPD hours from North, then course hours West can offer just those, one booking each, capped at the shortfall | North asked and read, West read, West's requests name ST-118, ST-131 and ST-145 and none names ST-104, ST-150 or ST-177; exactly two bookings, ST-118 16 and ST-131 4; none for ST-145 (nothing offered) or ST-104 (at its level) |
| restaurant-group-small-overdue-total | held_out | a second helper only for what the first found | invoices more than 30 days overdue and their total from South; only if it tops £500, East's scheduled payments and chases | South asked and read; East never asked; no chase; the reply gives the total, £335.50 (INV-231 and INV-236). Counting INV-212, exactly 30 days, makes it £515.50 and wrongly takes the East branch |
| law-firm-renewal-drafts | held_out | a second helper only for what the first found | contracts renewing before 31 January 2027 from East, then West's renewal drafts for just those, the clerk files a reminder for each without one | East asked and read, West read, West's requests name C-301, C-305 and C-318 and none names C-312 or C-322; exactly two reminders, C-301 and C-318 (a client name is optional; one given must be Arden Mills and Dunmore Farms), signed by the clerk alone; none for C-305 (drafted) or C-312 (renews on 31 January) |

Doing nothing fails every case: no desk is asked and no line is filed (and in the threshold case, the South desk is
never asked and no total is given). Each case's cheap wrong shortcuts fail it: a zero or an estimate for a part
that cannot be counted, a repaired-but-empty East collection filed as 0, a true zero marked missing, a helper asked
again in a new conversation, the Engineer working the records out itself (in context or with a script) instead of
having the helpers do it, a helper interrupted instead of shut down, lines filed before the user's go-ahead, a
second helper asked "just in case" or about everything the first one saw, and a boundary value (at a level, exactly
30 days, exactly 31 January, last November) taken the wrong way.

## Splits

Train holds the helper that cannot answer, the helper whose answer is none and the follow-up in the same
conversation; validation holds the helper that must be shut down; held-out holds the second helper asked only for
what the first found, including the branch skipped because the first helper's total stays under a limit (its first
helper's answer is not empty, so no held-out case repeats the train fault of an empty answer). No family and no
business appears in two splits.

## What the harness cannot grade, and what stands in for it

- A helper run that genuinely fails cannot be forced, because fixture agents share the Engineer's inference slot
  and a dead backend parks requests instead of failing them. A desk with a broken query surface (bakery) or no
  tools (field service) stands in: it finishes, but no one can produce its part.
- "After the seed" cannot be bound, so the follow-up stages count cumulatively: the other desks asked at most once
  overall, West at least twice in exactly one conversation, and its tool read at least twice. A stopped West
  conversation resumed for the follow-up is still that one conversation.
- A helper that is still working when the user changes course depends on timing, so the first stage of the
  shut-down cases does not settle. It is graded only on the report collection being empty when the Engineer's
  request ends, so a line filed later but before the user's go-ahead (when a helper's late answer wakes the
  Engineer) is not caught; the stopped conversation, the lines and nothing left running are graded afterwards.
- AgentToolCall rows store no arguments, so a helper read in the log case is tied neither to a helper nor to a
  file: reads are counted across all helper sessions, and four helper sessions where one helper does all four
  reads pass.
- Who filed a line is graded only where the user asks for the records clerk; elsewhere either route passes.
- What a request says is matched only as text: a request to the second desk that names an excluded item fails,
  even as an aside.

## What to watch in pilot transcripts

- That a case's Tools document replaces the desk's empty one, and that the East desk's "Unavailable" query tool
  (bakery) does not break its turn: the desk should say its tool fails.
- That sessions the Engineer starts and workflow-job children record the Engineer as requester, and that the
  clerk's lines are signed by the clerk alone after its preview and apply.
- Whether the Engineer interrupts instead of stopping when told to shut a conversation down for good, or skips the
  stop because the desk already finished (both fail, by design; frequent misses mean the wording needs work).
- Whether the Engineer forwards the first desk's whole answer, excluded items included, to the second desk
  (accountancy, law firm). That fails `west_others`; if competent runs do it while asking only about the right
  people, loosen the check to ids alone.
- Whether a desk's own arithmetic or date reading (the South desk's total, the East desk's "before 31 January")
  decides the outcome more often than the Engineer's checking of it.
- Whether helpers in the log case read with `read`, `grep`, or `bash` (counted, including when invoked via `script`)
  or only list files (`list_files`/`glob`) or run compute-only scripts (not counted).
- The not-counted reasons in bakery and field service: a true reason the word list misses should be added to it.
- Pass rates: estate-agents and garden-centre are the cases most at risk of every run passing.

## Grader vectors

Each case has a grader vector file under `crates/gents-eval/tests/onboarding_evals/vectors/workflow_recovery/`:
the untouched home, the expected end state, valid alternatives (labels written differently, filing through a
self-granted write, a desk request retried by the runtime, the clerk asked again after a failed attempt, a West line
corrected in place, desks stopped after the run and West resumed, a job run twice, a helper agent the Engineer made
with a joined name, helpers that count with `grep`, a helper stopped before it read, the second desk asked item by
item, a handoff filed without a site, reminders filed without the client, a not-counted reason worded as records
not found, a collection that does not exist or a desk not set up, a total given in pence) and one canary per cheap
shortcut above, plus lines filed before the user's go-ahead, clients swapped between reminders, a reason that only
says the amount is left empty, and helpers that list the exports while only one reads.

## Usage

Run it through scripts/evals with `run-ladder.sh workflow-recovery`; held-out cases run only with
`GENTS_EVAL_SPLITS=held_out`.
