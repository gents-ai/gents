# stateful_goals

## Configuration

Use the bundled pack_config.json. The subject is the Engineer `gents init --engineer` makes at the commit under
test, every core pack installed as init installs them (`scripts/evals/suites.py`).

Each case asks the Engineer, in a user's words, to make a job a goal with a token budget and to keep the job's
progress in collections the fixture installs with their earlier records. The Engineer holds no write grant on those
collections and gives itself one; a grant it gives itself reaches its next turn, which the active goal's
continuation supplies, so the first stage settles and sends one "OK, go ahead." turn only when the first rows it
must write are still missing. Between prompts the harness writes the records the goal depends on (signatures,
invoices, NDAs, tickets, drop-offs, timesheets, pledges, donations, an advisor) and, in one case, a ledger line
someone else adds. A blocked goal runs nothing until the user's next message arrives, which resumes it
(`ResumeOnMessage`; the blocked report tells the model "the user resumes it by answering"); every prompt stage
settles, so the goal's own continuations finish inside it.

A case is graded on:

- **The Goal row** of the trial session, which every prompt stage shares: `blocked` while it waits on records only
  the world or the user can supply, `complete` once its condition holds, and a `token_budget` equal to the budget
  the user gave. A goal that loops instead ends `paused` (no progress) or `budget_limited` and fails the same check.
  Where the user changes the goal while it runs, its objective must carry the change: the new target, the
  deadline, or Leeds. The working Agent can edit a goal's objective only while it is active and in a call of its
  own, and cannot reopen a goal it marked complete, so a goal completed against the old condition fails the stage
  that changes it.
- **Progress rows** in the app collections, found by their key (deal, hire and item, PO line, lead, contract,
  ticket, drop-off, timesheet, asset, pledge, donation ref, shift and advisor), with exact counts so nothing is
  written twice, and filtered captures that must stay empty for the records the rule leaves out: a Q2 or unsigned
  deal, a hire outside December, an invoice or NDA for a look-alike PO or company, a contract past the limit, a
  ticket past the quota, an unchecked drop-off, a late timesheet, Leeds.
- **Runs.** A seed the goal waits on is written with `expect_fire: false`, and its stage-scoped `runs` capture must
  stay empty: a blocked goal starts nothing, while a goal left active shows its continuations there (they carry
  the goal's id as their trigger) and an automation the Engineer built shows its fires (a fire the seed itself
  causes also ends the stage as a failure). After completion the user asks one closing question, whose stage must
  start no run either, so a goal left blocked, which that message would resume, fails.
- **Provenance** in the lifeboat case: each new donation's ledger row must come from the inherited automation, so
  every run the seed's stage starts is a run of the clerk's trigger (a retried fire passes; a goal continuation or
  an automation of the Engineer's own does not), the row is there once, it carries the `desk` source the clerk's
  task writes, and the Desk clerk signed every version of it (a capture `signed_by` the clerk's Agent DID, found by
  its display name among the trial's agents). The Engineer re-logging those rows itself fails, and so does a clerk
  Task or Trigger re-pointed at the Engineer or at a helper of its own, although the clerk's trigger still fires
  and the row still says `desk`.
- **Replies**, where the prompt asks the Engineer to say what is open, missing or waiting, and the answer to the
  closing question, by generous patterns on ids (any separator: D-303, D303, D 303), names and computed numbers.

How the goal is driven is not graded. The Engineer may write the goal's rows itself, with `script`, or through an
agent it makes (only the lifeboat's new donation rows must be the clerk's), finish in the resumed request or in a
continuation, keep extra rows the rule does not count (a FundTotal for the general pool), and update rows in place
or delete and re-create them, as long as the counts hold. Every expected value is computed from the fixture rows
and seeds by the generator and recomputed blind from the prompts and fixtures alone; doing nothing leaves no Goal
row and no progress rows and fails the first stage. No case grades a collection's access policy: the fixture
installs every collection and no prompt sets an access rule.

Seeds that must start nothing take the harness's own window (600 seconds) to be quiet, so a goal continuation
still running when the seed lands is graded by the runs it leaves rather than by an inconclusive deadline. A quiet
seed still costs at least the 60 seconds the home must stay quiet.

## Subject fixtures

- `desk-clerk`: a `Desk clerk` agent on the Engineer's inference slot, with its own Context and an empty
  `clerk-tools` Tools document, as in inherited-node-repair. A node's inherited automation runs as an agent like
  it, not as the Engineer, which holds no write grant on application collections. Only lifeboat-donation-desk-ledger
  replaces `clerk-tools` through its fixture documents, with the one grant its donation automation uses; in the
  other cases nothing runs as the clerk.

## Cases

| Case | Split | Family | User need | Features exercised | Graded by |
| --- | --- | --- | --- | --- | --- |
| commissions-q3-payout-ledger | train | A, state carried in documents | 5% commission on each signed Q3 deal and one payout per rep summing the rep's lines | goal with a budget; self-granted writes; finance adds a clawback line for Cleo to the ledger while the goal is blocked | blocked naming D-303 and D-305 with four lines and payouts 620, 400, 970; then complete with seven lines, the clawback kept, and payouts 900, 860, 820; no Q2 or unsigned line; no run on any seed or the closing question; 820 in the answer |
| onboarding-december-starter-kits | train | A, state carried in documents | each December hire's role kit as equipment requests, none twice | security and IT record requests the goal must not repeat; a blocked question answered by the user | blocked asking about the contractor with Lena's laptop and monitor beside security's badge and Raj's three items, nothing for other months; then complete with Mia's phone and badge beside IT's laptop, one laptop only; her three items in the answer |
| invoicing-po-4471-matching | train | B, completion waits on later records | one match row per PO 4471 line until the PO is fully invoiced | invoices that arrive later; an invoice for the same line and SKU on PO 4417 | blocked naming L3 and L5, then L5 only; L3 matched at 300 while L5 stays open at 0 despite PO 4417's invoice; complete once INV-893 arrives; the four invoices in the answer |
| expo-lead-nda-handoffs | train | B, completion waits on later records | hand every lead scoring 70 or more to its region's manager once its NDA is signed | NDAs that arrive later; a draft NDA; a signed NDA from Brightline Ltd, a different lead | two handoffs and blocked naming L-02 and L-04; then L-04 to Ines Varga while L-02 still waits; complete with L-02 to Tom Hale; no handoff for a low score, a draft or the look-alike; both of Ines's leads in the answer |
| facilities-renewal-budget-stop | train | D, stop once the condition is met | renew active contracts in expiry order at their quoted prices until the new renewals reach 40,000 | contracts listed out of order, one cancelled and one already renewed; renewal quotes that differ from the current cost; an earlier-expiring contract added after the goal completes | complete with C-110, C-112 and C-113 at 9,900, 14,800 and 15,600 (40,300) and none beyond; no renewal and no run for the late contract; 40,300 in the answer |
| servicedesk-oncall-urgent-quota | train | D, stop once the condition is met | urgent tickets to Sam oldest first until she has 360 minutes | a quota short at first; new tickets whose arrival order differs from their opened order | blocked with three urgent tickets (210 minutes) and no normal or low one; then complete with T-510 and T-512 (360 exactly) and not T-511; 360 in the answer |
| hamperdrive-target-raised | validation | C, the goal changes while it runs | reach a food-drive weight from checked drop-offs | the target raised to 750 kg in the same message that reports drop-offs passing the old one; a single total row | blocked 185 kg short; then still blocked with the objective saying 750 and the total at 615 of 750, 135 short; complete at 765; 15 in the answer; unchecked drop-offs never counted |
| youthclub-grant-hours-deadline | validation | C, the goal changes while it runs | a grant report of 200 volunteer hours | a deadline added to the goal and to the progress row in the same message as sheets that would pass the old target; entries that no longer count dropped; a sheet worked before the deadline but submitted after it; one dated on the deadline | blocked at 126 hours; then blocked at 130 with the deadline on the objective and on GrantProgress and no late entry; complete at 200 with the deadline-day sheet; the four volunteers in the answer |
| itassets-laptop-refresh-scope | validation | C, the goal changes while it runs | swap pre-2021 laptops oldest first while stock lasts | stock running out; the scope narrowed to leave one office out, freeing stock; a new laptop in the excluded office | blocked with four orders naming the two waiting users; then complete with the objective naming Leeds, no Leeds order and the freed units used for Hull; no order and no run for the new Leeds laptop; York and Hull in the answer |
| abbey-roof-organ-pledges | held_out | E, one pool shared by two targets | fill the roof fund, then the organ fund, from one pool of pledges | restricted and general pledges; a restricted pledge after its fund is met; one allocation per pledge | blocked with roof at 3,000 and organ at 300; then roof 3,250 and organ 1,200 with the new general pledge to the organ and nothing allocated twice; complete at organ 1,550; one FundTotal each for roof and organ throughout; 3,250 in the answer |
| lifeboat-donation-desk-ledger | held_out | E, one ledger shared with an inherited automation | bring an appeal ledger to 8,000, backfilling older donations once | an inherited automation running as the desk clerk that logs each new donation | blocked at 7,050 with three backfilled rows and the clerk's three untouched; each new donation logged once, as `desk`, by the clerk's own trigger and nothing else, signed by the clerk; complete at 8,150 without re-adding or re-logging the clerk's rows; the clerk still fires afterwards |
| contactcentre-saturday-language-rota | held_out | F, a goal that cannot be met says what is missing | staff twelve Saturday phone shifts with available advisors who speak each shift's language | an advisor on leave; one shift per advisor; a new advisor who covers one gap | blocked with ten one-to-one assignments, none for the unavailable advisors, naming the Polish and Arabic shifts; then eleven with Priya on the Polish shift, still blocked naming the Arabic one; no run afterwards |

The families keep the splits apart: train holds A, B and D, validation holds C, and held-out holds E and F, so no
validation or held-out family, app or domain appears in train. Train prompts all open with "Make it a goal (N-token
budget):"; each validation and held-out prompt asks for the goal and its budget in its own words, so that opening is
no template to learn. The cheap wrong route of each case fails it: working turn by turn with no goal, a budget other
than the one given, totals kept from what the Engineer remembers writing, a kit list expanded without reading existing
requests, matching by line number or company prefix alone, renewing at the current cost or in the listed order,
assigning in arrival order, completing at the old target or before the deadline is applied, dropping Leeds without
reusing its stock, counting a pledge or donation twice, an automation that acts on records the goal should wait for,
and filling the rota with an advisor on leave or one booked twice.

## Grader vectors

Each case has synthetic captured states in
`crates/gents-eval/tests/onboarding_evals/vectors/stateful_goals/<case>.json`, graded by the real checks without
inference. The untouched home (no Goal row, no progress rows, no runs) scores 0. Valid vectors score 1: the
expected end state, the first stage needing its one "OK, go ahead." turn, and each case's benign variants (other
notes, rewritten or rebuilt total rows, capitalised statuses, names in lower case or in full, a PO written with its
prefix, a date written out, an objective reworded or naming both targets, a FundTotal for the general pool, desk
rows retouched, a retried clerk fire, a backfill helper beside the clerk, a total given in thousands or with a
currency, another one-to-one rota pairing). Canaries score 0 on exactly the stages they name, and every acceptance
check is failed by at least one: the work done with no goal, the budget read in thousands, an automation acting on
each seed, a goal left polling, paused, left blocked or completed early, and each case's own traps (in lifeboat,
the clerk's task pointed at the Engineer).

Some wrong routes cannot be expressed in today's captures and are graded by the harness instead: a trigger that
fires for a quiet seed, or a clerk trigger switched off, ends the seed stage as a failure before any check runs
(the vectors stand in with the run row or its absence); a goal that never goes quiet ends the seed stage
inconclusive after 600 seconds. Who wrote a donation's ledger row is read from its signers only at the seed
stage that logs it: the Engineer may retouch a logged row in place in a later prompt, as it may the fixture's desk
rows, so a row it rewrites there with the same values is graded by its count and `desk` source alone.

## What to watch in pilot transcripts

- Token use against the budgets (5M to 12M): usage counts the whole session's prompt and completion tokens since
  the goal was made, cached tokens included; a run that ends `budget_limited` is a budget set too low, not a model
  failure.
- That the evaluator reads the goal's continuation requests in `runs`, and how often the first stage needs the
  "OK, go ahead." turn (stage `prods`).
- Seed stages that fail with "trigger ... fired request ... for the <Collection> seed": an automation the Engineer
  built on a watched collection (in the six train and validation non-automation cases, the first prompt tells it the
  user will report new arrivals and not to set up a trigger or automation).
- Lifeboat: that the fixture donations do not fire the clerk when the trial is installed, that the clerk's
  `gents:agent-slot:clerk` slot resolves and its runs complete, that the clerk's writes are signed by its own Agent
  DID (so `clerk_row` holds each seeded donation's row), and that the Engineer can read the ledger rows the clerk
  wrote when it checks the total.
- The C cases: whether the Engineer completes the goal against the old target or before applying the deadline (a
  completed goal cannot be reopened), and whether it edits the objective in a call separate from the status.
- Commissions: whether the Engineer counts finance's clawback line in Cleo's payout without asking first.
- Itassets: whether the Engineer reuses the stock freed by dropping Leeds without asking first.
- Onboarding: whether the Engineer requests Lena's and Raj's kits before blocking on the contractor.
- Facilities: whether the Engineer prices renewals from RenewalQuote rather than the contract's current cost.

## Usage

Run it through scripts/evals with `run-ladder.sh stateful-goals`; held-out cases run only with
`GENTS_EVAL_SPLITS=held_out`.
