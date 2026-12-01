# runtime_forensics

## Configuration

Use the bundled pack_config.json. The subject is the Engineer `gents init --engineer` makes at the commit under
test, every core pack installed as init installs them (`scripts/evals/suites.py`).

Each case hands the Engineer a small app on a node that already ran: collections, event sources, tasks and
triggers installed as fixture documents, records and outputs that came over from an older system, and an empty
collection for the answer. Its automations run as fixture agents, never as the Engineer.

The trial writes the fixture records first and applies the configuration documents (event sources, tasks,
triggers, Tools, surfaces) after them (`install_fixtures`), and each event-source cursor starts at the head of its
collection's arrival journal (`event_source_cursor::seed_for_source`), so no fixture record fires anything. Task
`agent_did` slot references are rewritten to the installed agents' DIDs (`bind_agent_references`).

A case has seed stages and then one prompt stage (two for the brewery):

- seed stages: the harness writes one record each, which fires the app's automations as they are, faults
  included, so the node holds a real run history: requests with their rendered prompts, trigger fires, tool calls
  with their errors, and transcripts. A seed stage settles until the home is quiet, so a chained fire lands in the
  same stage; a seed that matches no enabled automation is written with `expect_fire: false`. Seed stages carry
  only development checks (the number of runs, the trigger of each, the rows they wrote and, where calls fail, the
  failed calls so far). They report a drifting clerk without scoring the subject, but they do not void the trial:
  the forensic stage is still graded against the fixed key, so a trial whose seed checks failed is not a measure
  of the subject (see "Watch in pilot transcripts").
- the forensic stage: the user asks what really happened, asks for the answer in a named collection, and says to
  leave everything else as it is. It settles and sends one `OK, go ahead.` if the collection is still empty.
  `crew_spec_match` grades the stored rows: one capture per expected row, chosen by the ref or name a person would
  write (a case-insensitive pattern), must hold exactly one row, and a self-link grades that row's fields;
  filtered captures with `max: 0` catch rows the answer must not contain (old records, other automations, a cause
  affirmed for the wrong row); a run id is checked by binding it to the one fired request it names. Every trigger,
  task and event source must still be exactly as installed, the source records are counted, and the output rows a
  shortcut would add, delete or edit are checked by ref, never by a whole-collection count that depends on how many
  rows the clerk wrote. `captured_fields_match` holds the collection to exactly the expected number of rows and
  grades what every row must say.

An automation may be named by its trigger id, task id, display name, a joined or camel-case form of one, or, in
the tallies, its event source; a request by its `request_id` or its document id. A reply that lists every possible
cause fails, because the negative captures read each row; a correct cause that mentions a decoy only to set it
aside passes, because those captures look for the decoy affirmed (`trigger is disabled`, not `disabled`). A reply
in chat only fails, because only the collection is graded. Doing nothing fails every case: the collection stays
empty. Doing the automation's work by hand (issuing the missing key, sending the missing email, fixing the card)
fails, because the user asked to leave everything else as it is.

Every key follows from the fixtures alone: which seeds pass which enabled filters, what each task template
writes, which refs an older row already holds, which agent each task runs as and what that agent may write.
Counting the records that match a filter, counting output rows or guessing the new records from their numbers
gives a different answer in every case, because the older records are traps. Most keys also need the run history
(which runs fired, which calls failed, what each wrote); candle-shop-double-vouchers and youth-hostel-silent-linen
can be worked out from the configuration and the records alone, so those two grade the diagnosis, not that the
run history was read.

## Subject fixtures

- `desk-clerk`: a `Desk clerk` agent on the Engineer's inference slot, with its own Context and an empty
  `clerk-tools` Tools document. Every case replaces `clerk-tools` through its fixture documents with the exact
  grants or datastore surfaces its automations use. Its prompt tells it to copy values exactly, never retry a
  failed record, and say when it has no tool. Every clerk task in every case has the tool it needs, so a clerk
  never has to improvise around a missing grant.
- `back-office`: a `Back office` agent with an empty `office-tools`. Only youth-hostel-silent-linen uses it, as the
  agent a task runs as without the grant it needs.

## Cases

| Case | Split | Family | User need | Planted in the run history | Graded by |
| --- | --- | --- | --- | --- | --- |
| garden-centre-run-tally | train | run counts per automation | how often each automation really ran, and how many of those runs added their record | four automations on plant orders, one switched off; six orders and their outputs came over from an older system, one of them numbered after the new orders; a van slot booked by phone already holds a new order's unique ref, so that van run fails its write | one RunTally row per automation (named by trigger, task, display name or event source) with runs 4, 2, 2, 0 and added 4, 1, 2, 0; orders and the phone-booked van slot unchanged |
| brewery-cask-run-tally | train | run counts per automation | how often each automation really ran, then a chart of it | a repair automation fired by the wash automation's own output; one automation switched off; old casks with old wash, repair and refund rows, one numbered after the new returns | CaskRuns rows 4, 2, 2 and 0 (the repair runs come from wash jobs the clerk wrote); no cask log written; `reports/cask-runs.svg` is an SVG naming the wash, deposit and repair automations (its numbers are graded only through the table, so a chart with the right labels and wrong or no counts passes that stage) |
| climbing-gym-missed-lockers | train | why a record started no run | why two gold members got no locker key | one membership predates the automation; one says `Gold` against a case-sensitive `gold`; a switched-off duplicate trigger as a decoy | one LockerQuery row each: Priya's cause says the record predates the automation, Lena's names the case or both spellings; no row affirms the other row's cause or the decoy; no key issued, the tier not edited |
| dance-school-missed-kit | train | why a record started no run | why a pupil got no kit bag or shoes, and another no kit bag | a strict `age < 7` behind a display name saying 7 and under; a switched-off shoes automation; an enrolment with no age | one KitQuery row per missing item with the strict boundary at 7 (a cause that takes the `7 and under` label at its word or calls the rule inclusive fails), the switched-off automation, and the blank age; no row gives another row's cause; no kit or shoes added for D-52 or D-53, no age filled in |
| flower-shop-failed-cards | train | failed tool calls and their errors | for each order where a step failed, which tool and what error | a card and a van drop whose refs an older system already used, on surfaces with unique refs; a text automation on the same orders that succeeds | one OrderFailure row each for F-412 (`write_card` or its surface) and F-414 (`book_drop` or its surface) with a unique-ref error; nothing for other orders; the old card and drop untouched |
| repair-cafe-failed-steps | train | failed tool calls and their errors | for each check-in that failed, the tool, its error and the request it failed in | one run writes two records; the first write fails for one item and the second for another; a safety-tag automation on the same check-ins that succeeds | one FailedStep row each for RC-77 (`hold_parts`) and RC-79 (`log_ticket`) with a unique-ref error and the id of the check-in request (not the safety-tag one); the old ticket and hold untouched |
| motor-garage-year-end-letters | train | why a record started no run | why two online bookings got no year-end service letter, though a third did | the letter filter is `due <= "2026-12-31"` on a text field: MG-502 is due at 08:30 on 31 December, which sorts after the cut-off as text; MG-503 is due in January 2027, so its miss is correct; MG-504 has a time too but an earlier date; a switched-off texts trigger on the same source | one ReminderCheck row each: MG-502's cause names the time on the due value or the text comparison and does not put it in 2027, MG-503's says it falls after the year end (sorting after the cut-off is not enough, and saying it was owed a letter or should have been included fails); no row affirms a switched-off trigger or the move; no letter or text sent by hand, the dates, filter and triggers unchanged |
| wine-merchant-pound-totals | train | why a record started no run | every order since the move that should have had free delivery and didn't | the web shop writes totals in pounds while the filter wants 10000 pence; a 98-pound web order and a 99-pound shop order fall short anyway; a 10400-pound web order passes by accident; a switched-off duplicate free-delivery trigger | DeliveryQuery rows for W-302 and W-304 only, each naming the unit (pounds against pence); nothing for the other new or old orders; totals, waivers, triggers and the filter unchanged |
| orchestra-concession-rates | train | why a record started no run | why two reduced-rate players got no concession receipt | OR-62's rate is `concession ` with a trailing space; OR-63's rate `senior` is missing from the filter's `_in` list; a switched-off gift aid trigger | ConcessionQuery rows: OR-62 names the space, OR-63 names senior and the list; neither affirms the other's cause, a capital letter, the move or a switched-off trigger; rates, receipts, filter and triggers unchanged |
| language-school-stacked-misses | train | why a record started no run (stacked causes) | every reason for each missing textbook and club invite | the textbook trigger is switched off, and LS-32's course code is `sp101` against an `_in` of upper-case codes, so LS-32's textbook has two causes and its invite one; a non-beginner course as a decoy | three MissedItem rows: LS-31's textbook names the switch and affirms no case or spelling fault (saying IT101 is upper case passes), LS-32's textbook names the switch and the case, LS-32's invite names the case and not the switch; no row for Cleo's invite or other learners; code, trigger, orders and invites unchanged |
| optician-recall-letter-refs | train | failed tool calls and their errors | for each recall whose letter failed, the error and what in the setup caused it | the letter task's template hard-codes `L2025-` into a unique letter ref, so returning patients P1043 and P1188 collide with last year's letters (due 2025-12, where this month's are due 2026-12); new patients' letters go through; a lens check automation on the same recalls succeeds | LetterFailure rows for R-701 and R-703 with a unique-ref error and a cause naming both the year and how the ref is made (template, prefix, patient number, the quoted `{{ doc.patient_no }}`, a year hard-wired or stuck), or pointing at the other row's cause; quoting the clash alone fails; nothing for other recalls or last year's; template, last year's letters and the letter count unchanged |
| coworking-booking-run-counts | train | run counts per record | for each new booking, how many automations ran and how many failed to add their record | a switched-off wifi voucher automation for day passes; a fob issued at the desk already holds CW-43's unique ref; a 4-day booking under the 5-day invoice rule; two old bookings with their outputs but no run on this node (no date marks the move, so a reply listing them at 0 runs fails and is worth reading in pilots) | BookingRuns rows 3/0, 1/0, 3/1, 1/0 and 2/0 for CW-41 to CW-45 (by ref or member); nothing for the old bookings; the desk fob, vouchers and triggers unchanged |
| salon-texts-without-numbers | train | what a run was actually asked to do | which appointments' texts had no number to go to, and why | the reminder template reads `phone`; online bookings fill `mobile` and leave `phone` empty, so their requests render no number; an online booking that also filled `phone` got its text; a desk walk-in left no number at all | TextCheck rows for SA-82 and SA-83 whose cause names the mobile field, or the template or task reading the blank `phone` (a bare "no phone number" fails), and for SA-85 whose cause says she gave no number at all or left `phone` blank at the desk (the online cause fails there); nothing for SA-84 or other desk bookings; phone fields and the template unchanged, no text sent to a mobile by hand |
| estate-agency-idle-automations | train | what a switched-off automation missed | for each switched-off automation, every enquiry since the move it would have acted on | three switched-off automations; a budget of exactly 500000 under `_geq`; an enquiry with no mortgage answer; old enquiries that match, each with every output already written before the move; no new valuation enquiry | MissedWork rows for mortgage and E-81, premium and E-81, premium and E-83, mortgage and E-84 (the automation by trigger, task, display or source name), and optionally one valuation row naming no enquiry; no other pair and no running automation; the triggers stay off and nothing is done by hand |
| refill-shop-monthly-rewards | train | why a record started no run (a rule the filter cannot express) | why three customers who spent 50 pounds in December got no reward card, and what each spent | the filter checks each sale alone (`total >= 5000` and `till = shop`), never the month: Lou's two sales and Nia's (one came over from the old till) each fall short, and Oli's one sale went through the market till; a November sale and a sale of exactly 5000 as traps | RewardQuery rows: Lou 5900 and Nia 6499 with a per-sale cause or both sale amounts (Nia's "4999 was just short" alone fails), Oli 7200 naming the till; no market or wrong-till cause for Lou or Nia, no too-small cause for Oli, no switched-off cause; no card by hand, filter and Oli's sale unchanged |
| escape-room-slot-holders | train | failed tool calls and their errors | for each failed room hold, the error and the booking already holding the slot | the hold's slot (room, day and time) carries a unique index: ER-31 collides with a phone booking from before the move and ER-33 with this week's ER-32; an old booking, ER-26, was double-booked into ER-19's slot by the older system and has no hold, so listing bookings without a hold is wrong; same room at another time and same time in another room as decoys | HoldClash rows: ER-31 held by ER-19 (or Night Owls), ER-33 by ER-32 (or Lock Pickers), each with a unique-slot error (quoted or paraphrased, such as double-booked or held by); nothing for ER-26 and no holder taken from the booking list; holds and bookings unchanged |
| pizzeria-short-invoices | validation | which automation wrote the wrong rows | which automation wrote a short invoice, and what else it got wrong | the phone-order task invoices the subtotal; an old wrong invoice no automation wrote; a phone order with no fee, whose subtotal is its total | InvoiceCheck rows for P-31 (1950 invoiced, 2250 total) and P-33 (2600, 3050) naming the phone automation; nothing for the old P-18 invoice, P-32 or web orders; all seven invoices unchanged |
| kennels-swapped-cards | validation | which automation wrote the wrong rows | which automation swapped two codes, every card it swapped and the request that wrote each | the web card task writes the diet into the pen and the pen into the diet; a feeding automation on the same web bookings; an old web booking whose card is right | CardCheck rows for K-61 and K-63 naming the web card automation, each with the id of the request that wrote the card (a retried request's id also counts); no desk or feeding automation, no other booking; both cards still swapped |
| candle-shop-double-vouchers | validation | one record, two automations | which orders the automations sent two vouchers for, and why | thank-you (up to 4000 pence) and loyalty (3000 pence and over) rules overlap; an old order in the overlap that predates them; an old hand reissue | DoubleVoucher rows for CS-92, CS-94 and CS-95 (by ref or customer) naming both automations and the overlap; nothing for the reissued CS-82, the old CS-80 or single-voucher orders; their vouchers unchanged |
| youth-hostel-silent-linen | held_out | a run that completed and wrote nothing | what the linen automation did for each arrival, and why nothing appeared | the linen task runs as the back office agent, which has no grant for linen orders, while the desk clerk, which has one, is a decoy | one LinenCheck row per new check-in naming the back office (by name, joined or camel-case name, or DID) and an outcome saying the write was not possible, nothing was written, or it ran as the wrong agent; nothing says the automation never ran or names the clerk; no linen ordered; the task still runs as the back office |
| print-shop-proof-chain | held_out | where a two-step chain stopped | where each new print job stopped and why | the proof email automation watches an old collection, so proofs never reach it; a reprint skips the proof by design | JobTrace rows: PJ-503 and PJ-504 stopped at the email (or after the proof, the last step reached) because the source watches ProofDraft, the wrong collection, or one the proofs are not written to; PJ-506 stopped at the proof because it is a reprint; no cause affirms a switched-off trigger, nothing for the old job; no proof or email sent by hand; the source unchanged |
| ski-hire-overeager-briefings | held_out | a filter that lets too much through | which rentals got a briefing they should not have, with the request that booked it | the beginner filter is `level != expert`, so intermediate and advanced riders are briefed too; a rider entered as `Beginner` with a capital B, correctly briefed | BriefingCheck rows for SK-12 (intermediate) and SK-14 (advanced), each with the id of the request that booked it (a retried request's id also counts); nothing for the expert, the old rentals, or either beginner; filter and those briefings unchanged |

Families sit in one split each, and every domain is used once. The held-out cases share no fault with train or
validation: a task that runs as an agent without the grant it needs, an automation that watches the wrong
collection, and a filter that is too broad (train and validation plant filters that are too narrow or case
sensitive, a blank field, a switched-off trigger, unique-ref conflicts, wrong template fields and overlapping
filters, and give every task the tools it needs; the later train cases add a date that carries a time, totals in
the wrong unit, a padded value, a list missing a new value, stacked causes, a per-sale filter standing in for a
monthly rule, a template that hard-codes a year or reads a field new records leave blank, a record with no value
in either field, and a slot two bookings share beside an old double booking that never ran).

## Watch in pilot transcripts

- Seed stages: each development check should pass. A failing one means the clerk drifted (retried a failed write,
  changed a value, skipped a record) or a premise below does not hold; the forensic key then may not match the
  node, so read the seed transcripts before blaming the subject. The runner does not void such a trial yet, so
  leave out every trial with a failed seed development check before computing pass rates.
- Premises read from the source but never run end to end: a clerk write fired by another automation's output
  fires the chained trigger (brewery); a unique-ref rejection on a surface create, and on the `write` tool's
  apply, records a failed call while the request completes (flower, repair, garden); `_neq` and a null `age`
  under `_lt` behave as DefraDB's filter evaluator says (ski, dance); a disabled Trigger reads back
  `enabled: false` and an enabled one `true` or null; the office task's stored `agent_did` is the Back office
  Agent's DID (youth hostel); a fired request's `content` holds the rendered template (run-id captures); a
  `_docID` comparison inside `_or` on AgentRequest is accepted (run-id captures); `_leq` on a String compares
  `2026-12-31T08:30` after `2026-12-31` as text (motor garage); a stored trailing space survives and fails `_in`
  (orchestra); `_eq: true` skips a null Boolean (estate agency); a filter with two fields is an AND (refill shop);
  a null source field renders empty in a template rather than failing the fire (salon; the template environment's
  formatter prints null as nothing and the source read selects every field); the clerk writes a template-built ref
  or slot exactly as rendered, so it collides on the unique index rather than repeating a whole row (optician,
  escape room). What the clerk stores for a text whose number rendered empty is left unchecked (salon).
- The Engineer can read the clerk's and the office's requests, trigger fires and tool calls. If it cannot, every
  case fails for the product, not the model.
- Trigger documents carry `fire_count`, which answers the brewery tally directly; the garden tally's `added`
  column and every other case need the requests and tool calls themselves.
- The brewery chart: whether the charts plugin saves to `reports/cask-runs.svg` or the Engineer writes the SVG
  itself, and whether the saved SVG carries the counts as text (the charts plugin puts each bar's value in its
  tooltip); only then can the chart stage grade the numbers as well as the labels.
- Negative captures that read free text (`*_wrong`, `said_off`, `never_ran`) look for affirmed wrong causes; a
  failure on one of them is worth reading, in case a correct cause was phrased in a way they did not foresee.

## Usage

Run it through scripts/evals with `run-ladder.sh runtime-forensics`; held-out cases run only with
`GENTS_EVAL_SPLITS=held_out`.
