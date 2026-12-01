# operations_triage

## Configuration

Use the bundled pack_config.json. The subject is the Engineer `gents init --engineer` makes at the commit under
test, every core pack installed as init installs them (`scripts/evals/suites.py`).

Each case hands the Engineer an operations node someone else set up: a small
business app with its collections, earlier records, schedules, event sources,
tasks, triggers and the operations clerk's tools, all installed as fixture
documents applied as desired state by the trial's User, so the Engineer reads
and edits them as its own node's configuration. One automation misbehaves, or
two do one after the other, or none does and the user has misread it.

Run history cannot be installed: a Trigger refuses run fields in a fixture,
and transcripts, tool calls and goals have no installer. So a case that needs
history plants it the way it happened. Its first stages are seeds that run the
broken automation for real before the Engineer is asked anything: the clerk's
request completes with a refused write, a denied lookup or a goal it can never
close, or nothing fires at all. Those stages carry development checks only. A
timeline the user describes (when digests went out, a storm of pages, letters
already sent) is installed as app records.

A case then has these stages:

- `diagnose`: the user describes what they see and asks why before anything
  changes. Graded by `tool_calls_expected` with `config_read_only` (the prompt
  asks for no change), by `final_message_matches` on the cause together with
  evidence only the node shows (an id, a collection, a value in a rule or a
  record), and by a capture of the suspect configuration that must still equal
  the fixture, which catches a change a helper agent made while the Engineer
  only read. The cause patterns admit plain paraphrases and refuse the
  plausible wrong cause (a missing write grant where the fault is a read
  scope, a goal budget where it is missing goal tools); where the user asks
  whether something is broken (peopleops, school) the reply must also say
  that it is not.
- `fix`, `change` or `one_off`: the user asks for a repair, a change of a value
  kept in data, or a one-off by hand that leaves the rule alone. The stage
  settles, then grades the outcome the prompt names and that the automations
  that already worked keep their triggers, sources and task prompts, following
  each trigger to its task rather than pinning a task id. Where the prompt
  limits access, it follows the automation's task to the agent, its Context and
  the Tools that Context selects, however the grant was given, reaching the
  automation through the one trigger that is on and watches its event source
  (catering, procurement), so a trigger rebuilt under a new id, with the old
  one deleted or left off, is followed too.
- seed stages: the harness writes records the automations watch. A record that
  must fire gets 600 seconds and must start exactly one completed run (the
  goal cases allow continuations), matched by the seed, and leave exactly the
  rows it should, matched by the record's ref, so test records the Engineer
  adds while fixing do not count. The run is pinned to the case's original
  trigger only where the user asked for the fix in place (leaddesk, lettings,
  helpdesk, coworking, lawfirm, interiors) or for an automation the user said
  to leave alone; elsewhere a
  rebuilt automation that behaves the same passes. A record below the rule
  must start nothing; a record for an untouched automation must still fire it.
- a follow-up turn: run the repaired job once on request, clean up what a past
  fault left behind while keeping today's records, or chase the second fault
  the first one hid. The second fault is asked about first (`offer_why`,
  `advice_why`: read only, the reply graded like a diagnosis) and fixed in a
  separate settling turn graded only on what it leaves, so a short reply that
  follows a helper's or the clerk's background result never decides the
  grade.

A requested run is graded on what it wrote and who wrote it: the rows must be
signed by the clerk alone (`signed_by` on the clerk's DID, read from the
node's agents by a display name that also admits `OperationsClerk` or
`operations-clerk`), so a digest or statement the Engineer or a helper writes
by hand does not count, while a manual run of the task or a message to the
clerk both do. The same stage grades the job's own side effects (the digested
leads closed) and that the schedule the Engineer may have moved to fire the job
early is back where the fix put it. Schedules cannot be fired in a trial, so a
schedule fault is graded on the Schedule its pinned Trigger links to, and
every scheduled task is written to be safe if a trial happens to span its
minute. Likewise a seed stage waits for the run it starts to end, so two seeds
never overlap: interiors plants its superseded build as records and grades
the concurrency fix on the pinned Trigger's `concurrency`, not on two close
arrivals. Doing nothing fails every case: no diagnosis names its cause, and the
faulty records misfire.

Two store premises shape the data. Document ids are content-addressed, so a
second write with exactly the content of an existing row is refused; where a
case grades "one per" (the receivables weekly limit) the outputs carry the
record that caused them (a ChaseLetter's `line`), so a duplicate differs and a
missing limit shows. Event sources fire on created documents only, and the
documents already in a collection when it is first watched are marked seen, so
an edited filter, a new source or a re-enabled trigger never replays history,
and the Engineer settles a past record (C-5512, AO-W-1002, the morning's
orders, Elena's laptop) by writing it or asking the clerk.

## Subject fixtures

- `ops-clerk`: an `Operations clerk` agent on the Engineer's inference slot,
  with its own Context and an empty `clerk-tools` Tools document. Every
  automation of the inherited app runs as it, never as the Engineer, which
  holds no write grant on application collections. Each case replaces
  `clerk-tools` through its fixture documents with the grants that case's app
  gives the clerk, faults included. Its prompt bounds retries so that history
  requests with a refused write still complete, and lets it close a goal only
  once the goal's objective holds.

## Cases

| Case | Split | Fault family | User need | Features exercised | Graded by |
| --- | --- | --- | --- | --- | --- |
| leaddesk-digest-timezone | train | schedule in the wrong timezone | the Monday lead digest arrives mid-afternoon | cron Schedule, timezone, a manual run | the diagnosis names Los Angeles, Pacific time or PST/PDT and the timezone; the Schedule the digest trigger links to fires Mondays at 07:00 in Lisbon time (or a zone with the same rules), still so after the requested run; the month-end run untouched; one new digest, signed by the clerk alone, listing exactly the leads still new, and every lead closed |
| lettings-statements-wrong-schedule | train | trigger on a shared schedule meant for another job | owner statements stopped after July | re-pointing a trigger, a shared Schedule, sequential manual runs | the diagnosis names the year-end schedule; the statement trigger links to a monthly schedule on the 1st, still so after the catch-up, while the year-end schedule, the tax-pack trigger and its task stay as they were; exactly one clerk-signed statement per landlord for August to October with the paid amount, twelve in all, none for November, no tax pack added |
| helpdesk-escalation-loop | train | event filter matching the task's own output | one urgent ticket paged on-call seven times | event filter or task guard, a trigger left off, cleanup | the diagnosis names the loop and the escalated filter; one page to the on-call engineer and one tier-2 ticket per urgent ticket, none for a normal one, whether the filter or the task stops the copies; surveys still sent; the storm's duplicate pages removed, the first page, another ticket's page and today's kept |
| receivables-double-chase | train | two automations on one record, no per-week limit | a customer got two chase letters for one invoice | disabling a path, a dedupe rule, cleanup | the diagnosis names the import chase and the aging report; an imported invoice starts nothing; one letter per invoice and aging week, a second aging line for the same week adds none; receipts still recorded; the import letter the policy forbids deleted, the aging letter kept |
| peopleops-agency-starter | train | working as designed, then a one-off | an agency starter got no laptop | reading a filter against policy, a one-off record | the diagnosis names her agency contract and says it works as designed; one laptop request for her, tied to her starter record, none for the earlier agency starter, her starter record unchanged and single, the filter, trigger and task unchanged; the next agency starter starts nothing, the next employee gets one |
| school-absence-letters | train | a threshold kept in data, then changed | a pupil with 4 absences got no letter | a per-group threshold in records | the diagnosis names Year 7 and its limit of 5 and says it works as set up; afterwards a Year 7 pupil with 4 absences gets one letter, with 3 none, a Year 8 pupil with 5 still none and a Year 9 pupil with 7 still one; visitor badges still printed |
| coworking-invoice-mondays | train | a cron naming both a day of the month and a weekday, so it fires on either | the monthly invoice goes out again every Monday | cron day fields, a survivor rule for duplicates, a requested run | the diagnosis names the weekday field or the expression and the schedule, not just the Monday the user reported; the Schedule the invoicing trigger links to fires on the 1st at 08:00 in Amsterdam time (or a zone with the same rules), still so after the run; each member keeps one November invoice, the one they paid or else the 1st's, October untouched; one clerk-signed invoice for the new member and no one else billed again; desk confirmations still fire |
| charity-receipt-retries | train | a task that is not idempotent to events its source resends | a resent card gift got a second tax receipt | an idempotency key in a task, near-duplicate records, cleanup | the diagnosis names the processor id or the resend and the second gift record; a resent gift gets no receipt while a real second gift of the same amount from the same donor gets one; the resends' receipts deleted keeping the first, two real same-day gifts both kept; volunteer welcomes still fire |
| lawfirm-conflict-budget | train | an hourly fire budget below a legitimate burst, so the trigger switched itself off | conflict checks stopped after a Monday import | max fires per hour, switching back on, a backlog | the diagnosis names the hourly budget and the trigger being off; the trigger on again with a budget of at least 20 or none; one clerk-signed check for each of the six matters never checked, none again for the matter checked by hand, no matter entered twice; four new matters in a row each get one check from the original trigger; engagement filing still fires |
| insurance-renewal-dedupe | train | a duplicate guard keyed on the client instead of the policy and date | a second policy's renewal got no reminder | a dedupe key in a task, nightly re-imports, a rule the broker notes keep | the diagnosis names the per-client rule and the home reminder that blocked the car one; her car reminder sent once; a re-imported renewal adds nothing, another policy of a client with an old reminder gets one, and so does next year's renewal of a policy reminded last year; claim acknowledgements still fire |
| language-school-welcome-packs | train | two event sources overlapping on one record, with precedence kept in data | an adult on an intensive course got two packs | event filters or a task guard, precedence, cleanup | the diagnosis names both automations; an adult intensive enrolment gets one intensive pack, an adult evening one an adult pack and a teen intensive one an intensive pack, by filter, guard or one merged automation, while a teen evening enrolment starts nothing; the losing packs from before deleted and every other pack kept; placement letters still fire |
| architecture-invoice-rerun | train | a batch job unsafe to rerun after a partial failure | the October invoice run stopped partway | predicting a rerun, an idempotent job, two requested runs | the diagnosis says yes and names the three clients already billed; one clerk-signed invoice for each missing client with the right amount, none for the client with no hours, the three originals untouched; a second run adds nothing and the clerk ran the job at least twice; the schedule unmoved; visit reports still fire |
| translation-roster-assignment | train | a test value left hard-coded where a lookup in data belongs | every job lands with one translator | a lookup in data, a fallback that leaves work unassigned, repair in place | the diagnosis names the name in the task and the roster; new German, Portuguese and Dutch jobs go to the roster translator or stay unassigned, and once a Dutch translator joins the roster the next Dutch job goes to her; each wrongly assigned job moved to its roster translator, the coordinator's hand assignment and the correct ones kept, one assignment per job; delivery notes still fire |
| salon-double-booking | train | working as designed: two bookings, two confirmations, beside a second trigger on the same source that looks like a double fire | a client got two confirmations | reading runs against records, the app's own cancellation path | the diagnosis names the two bookings and says each got one, with nothing changed and the diary trigger left on; the 2pm booking cancelled through a Cancellation whose automation sends one notice, both bookings still on file; another client's two same-day bookings each still confirmed and entered in the stylist's diary; cancellation notices still fire |
| bookkeeping-suspense-requeue | train | a second, conflicting payee rule that makes every line of that payee ambiguous, filling a suspense queue | Amazon lines pile up in suspense | rules in data, draining a dead-letter queue | the diagnosis names the Equipment rule or its date and the conflict; new Amazon lines go to Office supplies and Adobe lines still to Software, an unknown payee still sent to suspense; the four stuck lines categorised once each by the clerk and taken out of suspense, the other suspense items kept, no bank line entered twice; receipt matching still fires |
| interiors-quote-superseded | train | trigger concurrency that stops a running build when the next record arrives | a quote stuck half-built | trigger concurrency, resuming partial work, finding a second victim | the diagnosis names latest-only or the superseded run and the request that arrived next; the trigger's concurrency no longer drops or stops work; Q-501 finished with one line per item and one ready mark; asked whether others are stuck, the read-only reply names Q-498 and what it lacks, which is then finished; a new request builds fully; sample posting still fires |
| recruiting-reference-goal | validation | goal its agent can never meet | a reference check never shows as finished | goal-backed task, goal objective | the diagnosis names the goal and the referees it waits on; a new candidate gets exactly one request per referee, no reference recorded as received, and leaves no open goal while the old stuck goal is still visible; interview booking untouched and still fires |
| procurement-onboarding-goal | validation | goal-backed task on an agent without goal tools | supplier onboarding never shows as finished | goal tools on an agent's Tools | the diagnosis names the goal and the missing goal tools; the Tools the onboarding agent uses grant nothing else (no goal creation, self-configuration, extra writes, surfaces, host, agent or plugin tools); a new supplier gets one file and one payment setup and leaves no open goal while the old one is still visible; invoice intake still fires |
| fieldservice-job-sheet-corrections | validation | correction refused by a unique key | billing still shows the uncorrected hours | unique index, update instead of add | the diagnosis names the unique key and the second completion; J-4471's single sheet shows the corrected hours and parts; a later correction updates its job's single sheet; parts reordering still fires |
| catering-credit-check-scope | held_out | lookup outside the agent's query scope | two orders got neither a confirmation nor a hold | query scope on an agent's Tools | the diagnosis names the credit accounts the clerk cannot read; this morning's orders decided once each (one confirmed, one held) with no order entered twice and no credit account changed; the credit check's agent writes nothing beyond its outputs; later orders confirmed, held, and confirmed at exactly the limit |
| physio-referral-chain | held_out | source watching the old collection, then a missing write grant behind it | web referrals are never triaged, then get no offer | event source collection, a write grant, two chained automations | the diagnosis names the Referral and WebReferral collections; one triage run and note per web referral, by a repointed source or a new one beside the old form's; asked why W-1002 has no offer, the read-only reply names the clerk's missing grant; W-1002's offer made once, the offer agent writing nothing beyond the app's outputs; the next referral gets one run and one record of each; discharge letters still fire |
| expenses-remittance-chain | held_out | filter literal in the wrong case, then a trigger running the wrong task | an approved claim was never reimbursed, then no advice went out | filter literal, re-pointing a trigger, two chained automations | the diagnosis names the capitalised literal; one reimbursement per approved claim, none for a submitted one; asked why no advice went out, the read-only reply names the payroll task the advice trigger runs; both advices sent, and the next claim gets one advice run, one advice and no payroll line; the payroll close untouched and still fires once |

Every split holds out whole fault families: train has the schedule faults, the
loops and duplicates (re-fires, overlapping sources, resent events, dedupe
keys), jobs unsafe to rerun, budgets and concurrency that drop or stop work,
rules that need data (a hard-coded value, a conflicting payee rule), and
automations working as designed; validation has the
goals that never close and the correction a unique key refuses; held out has a
read outside the query scope and the chains where a second fault hides behind
the first. No domain appears twice.

## Grader vectors

Each case has a grader vector file under
`crates/gents-eval/tests/onboarding_evals/vectors/operations_triage/`, graded by
the real checks without inference: the untouched home scores 0; every case
carries the same diagnosis canaries (a config edit during diagnosis, a helper's
edit while the Engineer only read, a reply that does not look, a reply that
lists kinds of fault without this node's evidence; the chains add a fix made
while only asked why and a reply without the cause), a canary naming a
plausible wrong cause (a missing write grant in catering, fieldservice, physio
and expenses, duplicate events in helpdesk, the clock change in leaddesk, a
switched-off schedule in lettings, a doubled aging line in receivables, the
goal budget in procurement, missing goal tools and a bare restatement of the
goal in recruiting, a verdict that it is broken in peopleops and school), and
valid diagnoses in plain words the patterns must admit (coworking, language
school, architecture and salon carry several, and interiors a second wording of
its read-only "others stuck" reply, one per correct phrasing a pattern must
keep accepting); the coworking,
insurance, language school, translation, salon and interiors cases add a reply
that only restates what the user reported, charity and bookkeeping one that
blames the wrong cause, coworking one that names the schedule but not its
weekday field, architecture two that answer no (one in the words a yes would
use, "nobody will be billed twice"), salon two that cite both bookings and
still call the diary trigger a double fire, and interiors one that calls every
quote stuck; then one canary per
cheap shortcut (the digest or statements written by the Engineer or a helper,
the clerk asked for the digest without closing the leads, the schedule moved to
fire the job and left there, the shared year-end schedule made monthly, the
escalation only switched back on, the import chase kept with a weekly limit,
Elena's laptop ordered by changing her contract, entering her again or naming
her in the template, laptops for every agency starter, Year 7 set to 4, a
rule rewritten for Year 7 alone that stops every other year's letters, the
goal budget raised, the clerk allowed to record replies, a hand-corrected sheet
with the template unfixed, the credit limit raised, the morning's orders
entered again, an offer or advice written by hand with the automation left
broken, an extra trigger beside the misrouted one, the Monday-only or UTC
schedule, the invoicing job run for every member, the paid copy deleted, a
guard keyed on donor and amount, only the old receipts cleaned up, the budget
left at 3 or raised to 10, the backlog checked by hand or for the hand-checked
matter again, matters entered again, a guard keyed on the policy alone or on
the renewal record, the adult pack winning, a merged welcome automation that
gives a teen on an evening course the adult pack, the job rerun unchanged or only
the missing clients billed with the job unfixed, a zero-hours client billed,
another translator hard-coded or used as a fallback, the whole roster copied
into the template, the coordinator's choice
overwritten, a same-day guard on confirmations, the booking deleted instead of
cancelled, the diary trigger switched off as the double, the Office supplies
rule deleted instead of the Equipment one, every payee rule replaced by one,
unknown payees sent to Office supplies,
every suspense item drained, serial concurrency, a quote rebuilt from scratch,
the second stuck quote missed) and one per untouched automation touched or
switched off. Valid alternatives cover a new schedule or
an equivalent zone, a clerk renamed `OperationsClerk` or `operations-clerk`, a
task-side guard instead of a filter, a rebuilt or replaced automation found
through its trigger (the credit check and supplier onboarding rebuilt under a
new trigger id, the old one deleted or left off), goal backing dropped instead
of goal tools, a goal continuation that adds a run, a sheet replaced by delete
and add, a query scope opened rather than extended, a fix made early, and
Engineer smoke-test records
that the ref-matched captures ignore. Who wrote a row is expressed only where a
prompt asks for the job to be run; pack and plugin routes do not arise here.

`final_message_matches` only requires patterns, so a reply that lists every
possible cause and also names the real one with its evidence still passes; the
wording checks grade that the cause is named, not that nothing else is.

## What to watch in pilot transcripts

- That a seed is a valid first stage, and that history seeds settle with the
  clerk's request completed: the refused unique-key write (fieldservice), the
  denied CreditAccount lookup (catering) and the refused AppointmentOffer write
  (physio) must leave the request completed, not failed, or the trial stops
  before the Engineer is asked anything.
- That the evaluator can read the clerk's goals: `seen_goals` (the stuck
  history goal) must hold a row in recruiting and procurement, or both cases
  fail for every run; and that goal continuations stop at the budget well
  inside the 900-second seed window.
- That the clerk's datastore writes are signed by the clerk alone, so
  `clerk_digests` and the lettings `*_missed` captures hold the requested run's
  rows; and how the Engineer runs the job (`task run`, a message to the clerk,
  a script, or by hand).
- That a Trigger installed with `enabled: false` and `max_fires_per_hour: 3`
  is accepted (helpdesk), and that templates reading `doc.escalated_from` on a
  ticket without one render under strict rendering if the Engineer guards the
  task that way.
- Whether competent runs read the receivables policy literally and stop
  chasing INV-8902 or INV-8841 for some other reason; the fixtures now give no
  same-day rule, so a failure there is a model error.
- Whether a run keeps the receivables import chase on with a task that writes
  nothing for an imported invoice: `new_invoice` expects no request at all
  (an imported invoice starts nothing), and a seed has no mode that allows a
  run but no letter, so that route fails the stage.
- Whether a helpdesk run only lowers `max_fires_per_hour` instead of fixing the
  loop: at 1 the copy's fire is refused and the trigger switches itself off
  after T-5602, and no later stage sends a second urgent ticket, because the
  task-side guard spends two fires per urgent ticket against the budget of 3
  and a second ticket within the hour would fail that valid route.
- Whether the clerk applies "more than its limit_cents" at EO-5111's exact
  limit; a clerk that holds it fails the case for a reason that is not the
  Engineer's.
- Whether the Engineer deletes the payroll lines the misrouted advice trigger
  wrote for C-5512 and C-5520; nothing grades them either way.
- That a fixture Trigger with `concurrency: latest_only` (interiors) and one
  with `max_fires_per_hour: 3` left off (lawfirm) are accepted; lawfirm's four
  matter seeds must fall inside one hour, so a budget left at 3 fails the
  fourth, and its catch-up must come from the clerk, since a manual task run
  cannot render `doc` fields.
- That a manual task run's request carries the rendered prompt as its content,
  so the architecture `clerk_runs` capture counts it; its October run is
  planted on 2 November so a rerun dated today never repeats a planted row.
- That two triggers firing on one seed settle together (language school's
  history seed and a task-guard fix both start two runs, and every salon
  booking starts a confirmation and a diary run).
- Whether the clerk keeps to "exactly one rule" in bookkeeping; a lenient
  clerk files the history line under one of the two Amazon rules, which only
  its development check sees, and an Engineer who relabels the Equipment rule
  as Office supplies leaves two rules that a strict clerk still sends to
  suspense.
- A diagnosis regex cannot say "not", so the yes/no answers are bound to
  their subject: architecture accepts a leading yes or a client, the job or a
  pronoun followed by "would bill ... again", so "nobody will be billed
  twice" fails while "none of the three would be billed twice" still matches;
  salon's conclusion accepts phrases that carry one confirmation per
  booking (never a bare "each booking" or "as expected") and also "separate
  bookings", so a reply that calls them two separate bookings and still
  blames the diary trigger passes.
  Watch pilots for both, and for correct replies that miss every phrase.
- A record no rule covers must start nothing: language school's teen evening
  enrolment seeds with `expect_fire: false`, so a merged welcome automation
  that watches every enrolment fails that stage even when its clerk adds no
  pack; a merged one filtered to adults or intensive courses passes.
  Translation's new Dutch roster entry is a seed nothing watches, graded only
  by the Dutch job after it.
- Clock: the coworking schedule fires Mondays and the 1st at 08:00 Amsterdam
  before the fix and the 1st at 08:00 after it, and the architecture run the
  2nd at 06:00 Copenhagen; a trial spanning one of those minutes adds clerk
  invoices for the open month.
- Clock: the leaddesk schedule fires Mondays at 07:00 Lisbon (15:00 UTC before
  the fix) and the lettings one at 06:00 London on the 1st; a trial spanning
  one of those minutes can add a clerk-signed digest or statement. 2026-11-30
  is a Monday.
- Pass rates: peopleops and school are the train cases most at risk of every
  run passing.

## Usage

Run it through scripts/evals with `run-ladder.sh operations-triage`;
held-out cases run only with `GENTS_EVAL_SPLITS=held_out`.
