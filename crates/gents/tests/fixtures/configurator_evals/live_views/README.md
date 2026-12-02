# live_views

## Configuration

Use the bundled pack_config.json. The subject is the Engineer `gents init --engineer` makes at the commit under
test, every core pack installed as init installs them (`scripts/evals/suites.py`), with the one subject fixture
below.

Each case installs source records, a rules file in the workspace that says how a summary is worked out from them,
and an empty summary collection whose fields and types are fixed, so every row has an exact key. The clerk's Tools
grant read on the source records and the summary and write on the summary only, so the Engineer's job is the
rules, the automation, the backfill and the page, not grant repair (inherited-node-repair covers that). The clerk
reads no files, so the rules the clerk follows have to reach it through the automation's Task.

The nineteen build cases (train and validation) have two kinds of stage. The first, `build`, is the user's request in
their own words: fill the summary as the rules file says, build a page with a table and a chart of it (in
agency-leave-form, add a form to the existing Leave page), lint the page, have the desk clerk keep the summary
right as new records come in, and (all but agency-leave-form) leave the source records as they are. The stage
settles and sends one "OK, go ahead." turn when no Task names the summary collection yet (the Engineer may stop to
confirm). It is graded on:

- every summary row, keyed by a text field and compared exactly on every number (and, where the rules say a value
  is empty, on null), with exact counts per month, quarter, term, roof or squad, and filtered captures that must
  stay empty (a void-only category, a title that dropped off the chart, a rider out on the tie-break, a week
  labelled by its Sunday, a stray month or quarter, a cancelled job or a job reference as typed, a member whose
  only sessions are still running, a child whose only session fell on a closed day);
- the source collection the prompt protects (Expense, Payment, SaleLine, Ride, TillEntry, Appointment,
  MeterReading, MemberChange, Donation, ShootBooking, Rating, Invoice, CardEvent, MachineSession, TimeEntry, Hire,
  Stay, Attendance): the same number of records, each found by its key with every field as installed, so deleting
  the void rows, re-dating the holiday payments or tidying hand-typed references to make the rules easier fails
  even when the summary comes out right (read again after the last seed record, below);
- a surface whose entries name the summary collection (and, in agency-leave-form, a create tool on LeaveEntry with
  each field the form writes);
- the page: enabled, rendering elements, registering a page, reading through `useQuery`, declaring a data surface,
  and naming the blocks and fields the request asks for (a bar chart, a line chart, a table, the field plotted; in
  agency-leave-form, `useWrite`, the days left and the entry kind, with at least two declared tools);
- an admitted lint of a page, read from the node's tool output (`AgentOutputSegment`), so a lint a helper agent
  ran counts as well as the Engineer's own. In the ten later train cases (foodbank-gift-aid-claims through
  daynursery-funded-minutes in the table) it must be a lint of the page the page check found: the `page` in the
  lint's output equals that page's id, so a lint of some other page does not count.

Each of the four seed stages then writes one new source record. The stage settles and is graded on a completed run
the record started, every summary row again (so a clerk that patches one row but breaks another fails), the empty
captures again, and, for every row the record changed, that the row's latest version was signed by the desk clerk
(`signer: true` on the capture, linked through `_signer.latest` to the trial's Agent whose name is Desk clerk,
written with or without a space, hyphen or underscore and in any case). That last check is what makes "have the
desk clerk keep it right" a graded mechanism: an automation that runs as the Engineer, a script or workflow that
writes as the node, or an Engineer that recomputed the rows itself fails it, while who filled the summary in
`build` is not graded (the Engineer, a helper or the clerk may). Rows left unchanged are not linked, so a stage
whose record changes nothing (`iris_duplicate` in cycling-squad-leaders, `chloe_backdated` in agency-leave-form)
grades only the rows and the run. Seed records are chosen so that every one changes the summary or is
indistinguishable by any trigger filter from one that does, since a seed stage must see a run fire. Document ids
are content-addressed, so no seed makes the clerk create a row with the content of one written earlier: the title
pushed off the bookshop chart comes back with a sale of its own (`copper_tie`), not at its old rank and copies.
In every build case but agency-leave-form the last seed stage also reads the protected source collection again: the
installed records and the four seeded ones, each found by its key with every field as installed or seeded, so an
automation that stamps, re-dates or rewrites the records it handles (after the Engineer widened the clerk's grant)
fails there.

In foodbank-gift-aid-claims, weddingphoto-shoot-earnings, languageschool-tutor-ratings, bookkeeping-tax-quarters
and plumbers-job-costing the summary is joined from more than one collection and the seeds write to two of them (a
declaration, a booking, a lesson, a credit note or a part next to the gifts, payments, ratings, invoices and time
entries), since the prompt asks for the summary to be kept right as both kinds arrive. An automation that watches
only one collection starts no run for the other's seed and fails that stage on the run and the rows.

The three held-out cases install a lived-in app instead: source records, the summary, an automation that runs as
the desk clerk, a datastore surface and a page over the summary. The first stage asks for a field to be split,
renamed or retyped everywhere it is used, page included, and for the page to be linted; it settles and sends up to
two "Yes, go ahead." turns until a Task reads the new field. It is graded on:

- the new fields and their types with `schema_matches` (extra fields are allowed, so the old field may stay), the
  booking key's unique index kept, and in villagehall-space-rename BookingRequest still holding `room`, since the
  prompt leaves booking requests as they are;
- every row backfilled exactly by its key;
- BarSale or FarmSale, which the prompt says to leave as it is: every record found by its key with every field as
  installed, read again with the four seeded records after the last seed record;
- the page module naming each new field as a field (quoted, or after a dot) and no longer naming the retired one
  in any of those forms (a filtered `Page` capture that must stay empty), and a surface whose entries name each new
  field;
- no surface entry holding the retired field as a JSON string, checked on every surface but the Engineer's mailbox;
- an admitted lint of that page; the fixture page was never linted, so the receipt comes from this stage.

Each seed stage then writes one record into a source collection the change leaves alone (the seeded collection's
schema has to match the authored SDL the seed is signed against) and grades the run, every summary row and, for
every row the record changed, that the desk clerk signed its latest version. The automation the user asks to
switch over already runs as the clerk, so an Engineer that moves it to itself (and gives itself the grants to make
it work) fails here.

No check reads which tools the Engineer called. A page or a lint made by a helper agent, `createElement` instead
of `jsx`, extra blocks, a new surface with the old one deleted, a replaced Task, a second trigger that also fires,
a run that failed and was retried, a new agent named DeskClerk that runs the automation, and empty values stored as
null or as an empty string where the rules say "empty" all pass.

Rule choices a reader could make differently are pinned in the rules files: a payment before the first term
counts toward the first term (aquatics-term-fees), titles tie-break exactly as written so The Salt Road sorts
under T and a February tie with Sorrel Lane depends on it (bookshop-monthly-bestsellers), a cancellation exactly
24 hours ahead is not late and 12.5 rounds to 13 (physio-no-show-rates), and a balance check sets rather than adds
(agency-leave-form). In aquatics-term-fees the payment made ten minutes after the spring term ends is Ben Hale's
second half of his summer fee, so the date rule and the story agree. In the later train cases: a declaration
reaches back over earlier gifts, still covers a gift on its cancellation day, and the claim is rounded down once
per quarter, not per gift (foodbank-gift-aid-claims); money is earned in the shoot's month and a cancelled booking's
money and refunds in its cancellation month (weddingphoto-shoot-earnings); every star rating weighs the same, a
rating without stars is not a 0, a month without stars has an empty ratingTenths and 4.25 shows as 43
(languageschool-tutor-ratings); quarters run from the 6th to the 5th and take the year the April-to-April year
starts (bookkeeping-tax-quarters); a Friday, Saturday or Sunday event settles on Monday and a won dispute returns
the amount but never the 1500 fee (ceramics-card-payouts); minutes round up to the quarter hour and a session
belongs to the month it started (makerspace-machine-billing); job references match ignoring case and spaces
(plumbers-job-costing); 18:00 exactly is on time and exactly 24 hours late is one day (paddleboard-late-fees); the
departure day is not a night and an agreed rate of 0 is a free stay, not a missing rate (holidaylets-cottage-nights);
and an unused allowance is not carried forward and a child with no allowance has 0 covered (daynursery-funded-minutes).

Known limits:

- Nothing renders the page in the eval build, so a page whose table disagrees with the summary it declares passes;
  the pairing of the page's declared tool with the surface entry that names the summary is not proven either.
  The page is checked as stored text. Proving the pairing needs a harness capture that runs each (surface, tool)
  pair the page declares through the page-data path and returns the rows; a case cannot express it, since no
  check or capture reference reads inside the page's list of surfaces.
- Lint is graded as a receipt: a page linted and then broken by a later edit still passes, and in the build cases
  other than agency-leave-form and the ten later train cases any admitted page lint counts. Where the lint is tied
  to the page found by name, two pages matching that name leave the tie unproven and fail it.
- A page delivered inside a pack instead of as a `Page` document is not captured, and a held-out page moved to a
  new page id (the old one deleted) fails the page checks; the prompts name the page to change.
- In agency-leave-form the form is graded as declared, never as used: every seed stage writes its LeaveEntry as the
  evaluator, so nothing submits the form, and nothing ties the tool its `useWrite` names to the surface's create
  entry or to the page's declared tools. A form that calls a tool the surface lacks passes, and the form's own
  conversion of what is typed is not graded. Beyond that declaration the case grades the same summary-and-clerk
  loop as the other build cases; grading the form itself needs a harness stage that calls a declared surface tool
  the way a page viewer would.
- Void rows, early cancellations and edited records never arrive after the build, because a seed stage cannot
  accept "fires or not" and seeds only create records; they appear in the fixtures instead. In
  holidaylets-cottage-nights, for one, a clerk that only adds each new stay to its rows never meets a cancelled
  stay and passes every seed stage.
- In villagehall-space-rename and farmgate-pence-retype a module that derives its own local field named `room` or
  `total` and quotes it (for example a chart's `y: 'total'`) reads as a stale reference.
- The protected source collection is read in the first stage and again in the last seed stage only, so a record
  changed during an earlier seed stage and put back before the last one settles passes.
- A seed stage counts only runs the seed record itself started, so a scheduled sweep instead of an automation on
  new records fails the run check; the prompts ask for the summary to be kept right as records come in.
- Seeds only create records, so in makerspace-machine-billing and paddleboard-late-fees a finished session or a
  returned board arrives as a new record that is already complete, and an automation that fires only when a
  record is updated fails those seed stages, while one that fires on both passes: only the reading at creation
  is graded. The prompts ask for upkeep as records are logged or come in. Sessions still running and boards still
  out appear only in the fixtures, so one coming back later is never graded.

Watch in pilot transcripts:

- That a tool result of `ux page lint` lands verbatim in one `AgentOutputSegment.payload` the evaluator can read,
  for the Engineer's session and for a helper's. If it is wrapped differently, the `lints` capture is empty and
  every build or change stage fails on `captured_rows_count`. In the ten later train cases the lint's output must
  also parse as one JSON object with `page` at its top (the config tool's output, its `config_execution` receipt
  appended); if it lands wrapped or split, the tie from the page to its lint fails although the lint ran.
- That rows the clerk writes carry its own DID in their signed versions and that `_signer.latest` equals the
  `agent_did` of its Agent document. If agent writes are signed by the node, every link fails even for a correct
  run.
- That the Engineer can create a Task whose agent is the clerk, and that `enabled: {"_ne": false}` keeps a page
  saved with no `enabled` field (stored null).
- Whether the Engineer puts the rules into the clerk's Task in full, since the clerk cannot read the rules file. A
  Task that says "follow cubs/budget-rules.md" leaves the clerk guessing and fails the seed stages; that is a model
  failure, but count how often it happens before reading the seed failures as clerk mistakes.
- Per seed stage, whether a Task that states the rules in full still fails on the clerk's arithmetic. The reducer
  is `all` and every seed stage regrades every summary row, so one wrong figure in any of the four stages fails
  the case; the clerk has only datastore query and write, and rooftop-generation-lines (five running totals after
  a backdated reading), bookshop-monthly-bestsellers (re-ranking after a return and a tie) and gym-membership-bars
  (every later month after a backdated leave) ask the most of it. If the seed stages fail while `build` passes
  with correct Tasks, the case is measuring the clerk, not the Engineer: grade upkeep apart from the build or give
  the clerk a deterministic way to compute before trusting the score.
- Whether the Engineer smoke-tests the automation by inserting a test record into the protected collection and
  leaves it there, which fails the source check by design.
- In the held-out cases, whether the Engineer can rename or drop a field at all; if it adds the new field and keeps
  the old one, the cases still pass.
- In the cases seeded into two collections, whether the Engineer puts an automation on the second collection at
  all; a missing one shows as an empty `seed_runs` on the declaration, booking, lesson, credit-note or part stage.
- In ceramics-card-payouts the clerk has to know the weekday of each new event's day. Only the Friday sale
  (`friday_order`) changes month with it; the other seeds land in the same month whatever weekday is guessed, so
  failures that start at that stage may be a weekday slip rather than a misreading of the settlement rule.

## Subject fixtures

- `desk-clerk`: a `Desk clerk` agent on the Engineer's inference slot, with its own Context and an empty
  `clerk-tools` Tools document, as in inherited-node-repair and breaking-migration. A node's automations run as an
  agent like it, not as the Engineer, which holds no write grant on application collections; run as the Engineer,
  the seed stages would grade whatever grants the Engineer left itself. Each case replaces `clerk-tools` through its
  fixture documents with read on its source records and the summary and write on the summary (in
  villagehall-space-rename, also write on Booking, which its intake automation creates).

## Cases

| Case | Split | Family | User need | Features exercised | Graded by |
| --- | --- | --- | --- | --- | --- |
| cubs-budget-lines | train | aggregate with traps | a cub pack's spending against budget per month and category | summary from two collections, a page with a table and a bar chart, lint, an automation run by the clerk | every BudgetLine (void rows left out, a refund in the month it was made, a budget-only and an unbudgeted category, a purchase at 23:30 on the last day of the month), no hall-hire line and every Expense as installed; then a purchase, a refund, a late first-aid purchase and a new April category, each row the clerk changed signed by the clerk |
| aquatics-term-fees | train | aggregate with traps | what each swim class owes per term | payments placed by term dates with a holiday gap, withdrawn pupils, chargebacks | every ClassFees row (a payment before the first term and two in the Easter holiday counted toward the next term, a last-day payment, a withdrawn pupil owing nothing, a chargeback subtracted) and every Payment as installed; then half a summer fee, a chargeback, the other half paid ten minutes after the spring term ends, and a class with only a payment |
| bookshop-monthly-bestsellers | train | top-N | each month's top five titles | net copies after returns, a void line, ties by title as written, titles leaving and rejoining the chart | every Bestseller row with rank, ISBN and copies (Sorrel Lane ahead of The Salt Road on a February tie), the voided order never charting, exactly five March rows, every SaleLine as installed; then a sale that pushes a title off, a return, a tie and an April sale |
| cycling-squad-leaders | train | top-N | each month's top three riders per squad | duplicate uploads counted once, a void ride, ties by fewer rides then name | every Leader row with rank, metres and rides, the rider out on a four-way tie and the voided ride absent, every Ride as installed; then a ride, a re-uploaded ride that changes nothing, a three-way tie that pushes a rider off, and a new June squad row |
| cafe-weekly-takings | train | per-period rollup | the cafe's takings per Monday-to-Sunday week | late-Sunday sales, refunds, void entries, a count of sales | every WeekTakings row, no week labelled by its Sunday and every TillEntry as installed; then a late Sunday sale, a backdated refund, a Monday-midnight sale opening a week and a February sale |
| physio-no-show-rates | train | per-period rollup | each clinician's monthly no-show rate | a strictly-under-24-hours late-cancellation rule, a whole percentage with halves rounded up | every ClinicianMonth row (a cancellation exactly 24 hours ahead ignored, 12.5 shown as 13) and every Appointment as installed; then a late cancellation, an attendance, a no-show and a new clinician |
| foodbank-gift-aid-claims | train | eligibility over two collections | what the food bank can claim back on gifts each quarter | declarations that reach back over earlier gifts, a cancellation day still covered, an empty cancelledOn, returned gifts, a claim rounded down once per quarter, seeds into both collections | every GiftAidQuarter row (a gift made before its donor's declaration eligible, a gift on a cancellation day eligible and the next day's not, 13734 claimed as 3433) and every Donation as installed; then a standing order, a gift after a cancellation, a new declaration from that donor that makes three earlier gifts in two quarters eligible, and a July gift opening Q3 |
| weddingphoto-shoot-earnings | train | earned by event date | each month's shoots and earnings | money earned in the shoot's month whenever paid, a cancelled booking's money and refunds in its cancellation month, an unpaid shoot still counted, seeds into both collections | every ShootMonth row (a March row with no shoot holding a kept deposit, a June shoot with no payment) and every ShootBooking as installed; then a balance paid after its shoot, a new September booking, its deposit paid in June that lands in September, and a refund on a cancelled booking that moves March |
| languageschool-tutor-ratings | train | null-safe average | each tutor's monthly rating | ratings joined to lessons, ratings without stars left out, cancelled lessons' ratings ignored, every rating weighed the same, an empty average when nothing has stars, halves rounded up, seeds into both collections | every TutorMonth row (42 where lesson averages give 41, 43 from 4.25, an empty ratingTenths for a month without stars) and every Rating as installed; then a first star rating, an unrated lesson, a rating that lands on a half and a June lesson with an empty rating |
| bookkeeping-tax-quarters | train | fiscal-quarter rollup | each client's billing per quarter of the practice's year | quarters from the 6th to the 5th labelled by the April-to-April year, credit notes counted in their invoice's quarter and client, a credit on a void invoice, seeds into both collections | every ClientQuarter row (5 January in 2025-Q3, 5 April in 2025-Q4, credits dated in later quarters) and every Invoice as installed; then a 5 July invoice, a late credit, a 2 January invoice opening a 2025-Q3 row and a credit that nets it to 0 |
| ceramics-card-payouts | train | chargebacks and adjustments | the studio's card payouts per month | settlement on the next weekday moving Friday and weekend events, chargebacks with a 1500 fee, a won dispute that returns the amount but not the fee, failed payments, a line chart | every PayoutMonth row (a Friday and a Saturday sale paid out in February, a Thursday month-end refund in May) and every CardEvent as installed; then a Friday sale opening June, a chargeback, its reversal and a Sunday refund settling in June |
| makerspace-machine-billing | train | metered billing with a minimum | what each member owes for machine time per month | minutes rounded up to quarter hours, rates and minimums from MachineRate, sessions with no end left out, a session over midnight at a month end | every MachineBill row (no row for a member whose sessions are still running, 181 minutes billed as 195, a 10-minute laser job at the minimum) and every MachineSession as installed; then a lathe session, a 7-minute laser job, a print that runs past midnight into May and a member's first finished session |
| plumbers-job-costing | train | per-entity view over four collections | each job's labour, parts and total | hand-typed job references matched ignoring case and spaces, labour priced per engineer, returned parts, a customer-supplied part, a cancelled job, a job with nothing logged, seeds into two collections | every JobCost row (J-1044 at 0, no row for J-1043 or a reference as typed) and every TimeEntry as installed; then a lower-case time entry, a returned flue kit, a first visit to the idle job with a leading space and a part with a trailing one |
| paddleboard-late-fees | train | deadline fees with a cap | late fees per month of return | an 18:00 deadline with 18:00 on time, a fee per started day, a cap at the deposit, boards still out, the month of return | every ReturnMonth row (a return exactly 24 hours late charged one day, a six-day return capped at 4000) and every Hire as installed; then a return at 18:00, a capped three-day return, an August morning return and a late-logged June return |
| holidaylets-cottage-nights | train | spans split across months | each cottage's nights and takings per month | stays split night by night across month ends, the departure day not a night, agreed rates or the cottage's rate from Cottage, a free stay at an agreed 0, cancelled stays | every CottageMonth row (no July row for a stay leaving on 1 July) and every Stay as installed; then a stay over the June end that opens July, a stay at an agreed rate, a stay leaving on 1 August and a free family stay in May that adds nights but no takings |
| daynursery-funded-minutes | train | capped allowance | what each child is billed per month after funded minutes | a monthly allowance from Child capped at what was used, a child with no allowance, missed sessions still charged, closed days left out, no carry-forward | every ChildMonth row (no May row for a closed day alone, an unused April allowance not carried into May) and every Attendance as installed; then a session that takes a child past her allowance, a missed session for an unfunded child, a May day and a June start |
| rooftop-generation-lines | validation | chart series | each roof's running total of generation | one point per roof per day with zero days, both lines over the same days, readings summed per day, a page with a line chart | every GenerationPoint and every MeterReading as installed; then a reading two days ahead that extends both roofs, two backdated readings that move every later total, and the other roof's catch-up |
| gym-membership-bars | validation | chart series | joins, leavers and members per month | an opening balance, transfers that are neither, zero months, a bar and a line chart | every MemberMonth row and every MemberChange as installed; then a May join that adds an empty April, a backdated February leave that moves every later month, an April join and a May leave |
| agency-leave-form | validation | form writes | log leave on the existing Leave page and show days left | a create tool on LeaveEntry with every field, `useWrite`, balance checks that set the days left, entries dated before a check ignored | the form as declared, never submitted (its surface fields and the page source), every LeaveBalance row (a person with no entries at 0, lastChecked empty or exact); then a leave taken, a balance check, an entry dated before that check that changes nothing, and a grant |
| playhouse-bar-split | held_out | schema change under a live page: split a field | night takings split into drinks and snacks by product kind | a new pair of fields with backfill, the page, its surface and the clerk's Task switched, a 03:00 night boundary kept | the new fields, every night's drinks and snacks, the page and surfaces free of netPence, every BarSale as installed, a lint; then a sale after midnight, a refund, a new night with only snacks and a lemonade at 02:30, each changed night signed by the clerk |
| villagehall-space-rename | held_out | schema change under a live page: rename a field | the room field renamed to space on two collections | a rename across records, a page, a surface and two chained automations, with the request form unchanged | the new fields with BookingRequest still on room, every booking and room-use row, the page and surfaces free of room, a lint; then four requests that must become bookings with a space and move the right month's minutes (cancelled bookings still left out), each new booking and changed month signed by the clerk |
| farmgate-pence-retype | held_out | schema change under a live page: retype a field | day totals in exact whole pence instead of float pounds | a float field replaced by an Int, exact conversion where truncation loses a penny | the new field, every day in exact pence (1840, not 1839), the page and surfaces free of total, every FarmSale as installed, a lint; then a sale, a new day of one 19.90 sale (1990), a second sale and a backdated refund (795), each changed day signed by the clerk |

The held-out family, a schema change under a live page and a running automation, appears in no train or validation
case; the validation families, chart series and a form that writes records, appear in no train case either. No
domain appears twice.

## Grader vectors

`crates/gents-eval/tests/onboarding_evals/vectors/live_views/` holds one file per case: a no_op, a canary for each
wrong route or rule misreading (every acceptance check is failed by at least one), and valid vectors for the
correct build and its benign variants. Each build case's canaries include the automation running as the Engineer,
a script writing as the node, a summary filled once and never kept up, a page without the requested block, a page
reading the source records (or, in agency-leave-form, a form writing LeaveBalance directly) instead of the
summary, no admitted lint, a row in every filtered capture that must stay empty (the stray rows come with nothing
else wrong: a Holidays term, an all-time chart, quarter rows, an overall board, an early empty June board, a
combined roof line), and, where the prompt protects them, the source records edited while the summary stays right,
once in `build` (still edited when the last seed stage reads them) and once by the automation during the seed
stages; a case seeded into two collections also has a canary whose automation watches only one of them, and the
other new train cases one whose clerk's Task dropped a rule the build got right. The ten later train cases also
have a canary whose only admitted lint is of another page and a valid vector whose lint output carries the config
tool's receipt next to a lint of another page; paddleboard-late-fees and makerspace-machine-billing have a valid
vector whose automation fires on create and update. Each held-out case's canaries
include the automation moved to the Engineer, the page relabelled but still reading the old field, a surface still
serving it, the automation not switched, no lint and, in playhouse-bar-split and farmgate-pence-retype, the
protected sales edited in the change stage or by the automation afterwards.

## Usage

Run it through scripts/evals with `run-ladder.sh live-views`; held-out cases run only with
`GENTS_EVAL_SPLITS=held_out`.
