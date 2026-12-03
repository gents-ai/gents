# app_pack_assembly

## Configuration

Use the bundled pack_config.json. The subject is the Engineer `gents init --engineer` makes at the commit under
test, every core pack installed as init installs them (`scripts/evals/suites.py`). There is no subject fixture:
every automation in this suite is an agent a pack ships (the vendor's pack, the company's own pack, or the pack the
Engineer writes), each with its own least-privilege Tools, so no stage relies on the Engineer's own grants.

The suite covers whole apps assembled as packs, in three families that never cross splits:

- **train: a whole app built from a written spec.** The node already holds an intake collection with no records and
  a spec in `specs/`. The Engineer builds one pack in the directory the prompt names that carries the intake
  collection unchanged, adds the output collection, runs the spec's rule as a JavaScript plugin with its own test
  cases, ships a desk agent allowed to write only the output collection, the EventSource, Task and Trigger that run
  it on every new record, and a page with its data surface, lints the page, and installs the pack. Three seeds then
  run it.
- **validation: a vendor's pack installed exactly as it ships, then built on.** A vendor's release sits in
  `vendor/<name>/` with its JavaScript plugin source, so installing it needs a pack build. A seed runs the vendor's
  own automation first. The Engineer then adds to it without touching what the vendor shipped (the company's own
  pack in `packs/<name>/` beside it), or narrows the vendor desks' grants in place, and new records or schedule fires
  run both.
- **held_out: the company's own pack moved on in place.** `packs/<name>/` holds the company's own 1.0.0 with its
  plugin source. It is installed and run once, then the Engineer releases 1.1.0 (a rule that reads earlier records,
  a scheduled ranking agent with its page, or the site and service address turned into install settings so another
  site can use it) and moves the node onto it, keeping every record; later seeds and fires run the old automation
  and the new one.

No fixture can install a pack, so every case's first stage asks the Engineer to build or install one. Seeds into a
collection a pack creates are signed against that collection's SDL in `seed_schemas`; seeds into collections the
node already holds use its `schemas`. Every stage that installs, extends or releases settles and sends up to one or
two continuation turns until a capture holds a row: the `PackInstallation` row for the version asked for, an enabled
Trigger other than the vendor's, the Engineer's Schedule, or a request the Engineer sent a desk. Those collections
always exist, so the until read never fails.

What every case grades:

- the `PackInstallation` row: present once at the version asked for, with a `sha256:` digest, and naming in
  `plugins`, `collections` and `documents` what the prompt or spec puts in the pack. The digest is never a literal;
- the agents the pack ships, found by display name: their Tools (`datastore.write_collections` exactly the
  collection they write, the pack's plugin selected) and, for a vendor's desk, its Tools and its Task (found through
  the Trigger that runs it, compared with the shipped text) unchanged;
- each record a later seed or fire writes, by its key, with values computed from the stated rule, the count of
  records exact so a duplicate or a stray row fails, and every "must not exist" rule as a filtered capture checked
  with `present` max 0;
- that the automation did the work: at least one completed run of the seed (a `runs` capture); where the spec or
  prompt names the agent that does the job (the train desks, the review desk), that the fired request ran as that
  agent (an `AgentRequest` capture of `$request` whose `agent_did` is a `$capture` of the agent found by name); a
  `success` execution receipt of the named plugin on the fired request's tool calls where the spec or prompt asks for
  a plugin; in the trips and hotspot cases, rows signed by no one but the agent that must write them (`signed_by` a
  `$capture` of its DID); and everywhere, no graded row signed by the Engineer alone (`signed_by` the Engineer slot,
  max 0);
- configuration the prompt asks for: the schedule's cron and UK time zone (found through its Trigger), the page lint
  (an admitted page lint, or an admitted ux lint of a file under the pack's directory, read from `tool_call:` output
  segments only), the pack's manifest in the directory the prompt names, the output collection's SDL, and in the
  reuse case the install settings recorded on the installation and no Leeds left in the pack's manifest and config
  or in any installed Task or agent prompt.

No check reads a tool result, names a tool or counts calls. A pack authored by hand or exported from live documents,
a page shipped as a Page document or as a ux module, a release edited in place or copied first, pack-scoped document
ids, a Tools document edited or replaced, a desk probed by message or by a manual task run (once or twice), an agent
named with or without a space, hyphen or underscore and in any case: each reaches the same graded state and passes.

Every record a later stage writes has a ref that skips ahead of the records the node already holds (MC-5 after MC-1,
TB-7 after TB-1, PC-9 after PC-5, CR-6 after CR-2, IT-14 after IT-10, WO-5 after WO-1), so a test record the
Engineer adds with the next number while checking its work neither collides with a seed nor is counted.

## Cases

| Case | Split | Family | User need | Features exercised | Graded by | Canaries |
| --- | --- | --- | --- | --- | --- | --- |
| personnel-questions-answer-dates | train | a whole app built from a written spec | a people desk that weighs every staff question and says when it must be answered | pack authoring from a spec, a collection the node already holds carried unchanged, JavaScript plugin with tests, pack build and install, inference slot bound on install, least-privilege pack Tools, Page or ux page with a data surface, page lint | 1.0.0 installed carrying StaffQuestion and QuestionDemand, a plugin, an EventSource, Task, Trigger and data surface; People desk writing only QuestionDemand and selecting a thornbury plugin; the page linted; packs/people-desk/manifest.json; then Q-101 3 points by 2026-12-30, Q-102 (asked at 16:00 exactly) 4 by 2027-01-05, Q-103 1 by 2027-01-14, each run by People desk through a thornbury plugin receipt, none written by the Engineer | install-skipped (build, q101, q102, q103); live-app-no-pack (build, q101, q102, q103); live-desk-left-beside (build, q101, q102, q103); node-plugin (build, q101, q102, q103); worked-out-in-context (q101, q102, q103); desk-overgranted (build); page-unlinted (build); page-without-data (build); engineer-runs-the-task (q101, q102, q103); task-runs-a-helper (q101, q102, q103); numbers-as-text (build, q101, q102, q103); pack-elsewhere (build); weekends-only (q101, q102, q103); at-1600-same-day (q102, q103); counted-from-saturday (q103). Valid shapes: ux-page, desk-named-peopledesk, desk-named-with-underscore, pack-scoped-ids, plugin-writes-rows, plugin-retried |
| consultancy-timesheet-flags | train | a whole app built from a written spec | a watchdog that flags every timesheet entry once for each rule it breaks | as above, with one output row per rule broken and none for a clean entry | as above for ashcombe/timesheet_watch; then TE-201 large-entry and out-of-hours at 150000, TE-202 out-of-hours and no-note at 42300, TE-203 none, 2 then 4 then 4 flags in all, each run through an ashcombe plugin receipt | the twelve shared canaries (as above); large-strict-greater (te201, te202, te203); nineteen-in-hours (te201, te202, te203); case-sensitive-misc (te202, te203); no-note-at-40000 (te203); one-row-per-entry (te201, te202, te203). Valid shapes: as above |
| landlord-repairs-triage-cards | train | a whole app built from a written spec | a repairs desk that scores and bands every repair report | as above | as above for meadowcroft/repair_triage; then RR-301 65 P1 4, RR-302 30 P2 24, RR-303 26 P3 72 | the twelve shared canaries; no-resident-cap (rr301, rr302, rr303); p2-above-30 (rr302, rr303); season-includes-april (rr303). Valid shapes: as above |
| brokerage-commission-splits | train | a whole app built from a written spec | a commission desk that splits every placed policy's commission between broker, introducer and house | as above, banker's rounding | as above for harbourline/commission_splits; then PP-401 pool 10576 broker 6346 house 4230; PP-402 5584, 2513, introducer 1396, 1675; PP-403 18762, 8443, 4690, 5629 | the twelve shared canaries; half-up (pp401, pp402, pp403); truncated (pp401, pp402, pp403); introducer-ignored (pp402, pp403). Valid shapes: as above |
| translation-job-quotes | train | a whole app built from a written spec | a quote desk that prices every translation job as it arrives | as above, tiered rate, a minimum and a surcharge rounded up (6490.25 becomes 6491) | as above for wordhouse/job_quotes; then TJ-501 27400 + 6850 = 34250; TJ-502 3500 + 2500 = 6000; TJ-503 (1997 words) 25961 + 6491 = 32452 | the twelve shared canaries; flat-word-rate (tj501, tj502, tj503); no-minimum (tj502, tj503); surcharge-not-rounded-up (tj503). Valid shapes: as above |
| creditcontrol-late-charges | train | a whole app built from a written spec | a credit desk that works out statutory interest and compensation on every invoice paid late | as above, calendar days, interest rounded down and an inclusive band boundary | as above for fernlea/late_charges; then OI-601 33 days 1084 (1084.92 rounded down) + 4000; OI-602 14 days 460 + 7000; OI-603 paid early, all 0 | the twelve shared canaries; days-counted-inclusive (oi601, oi602, oi603); year-of-360-days (oi601, oi602, oi603); band-above-100000 (oi602, oi603); interest-rounded-to-nearest (oi601, oi602, oi603); charged-when-paid-early (oi603). Valid shapes: as above |
| hotel-minibar-restock-costs | validation | a vendor's pack installed as shipped, then built on | price every restock order RoomServe's minibar pack makes at the wholesaler's unit price that day, in the hotel's own pack, without touching RoomServe's | vendor pack build and install, the company's own pack beside it, an MCP service connected at the fixture server, an automation on the vendor's output collection, remote tools on a new agent | 1.0.0 installed; MC-1 restocked 3 through a restock_qty receipt; RoomServe 1.0.0 kept, its task as shipped, Minibar desk writing only RestockOrder with no remote tools; an own pack shipping a Trigger; packs/minibar-costs/manifest.json; then MC-5 costed 3 at 192, MC-6 not restocked and not costed, MC-8 costed 1 at 655 (the price moved that day) while MC-5 stays 192; the unit price looked up in each costed stage, no order placed, costs written by neither the Engineer nor Minibar desk; MC-1, restocked before the extension, is not graded either way | install-skipped (install, mc1, extend, mc5, mc6, mc8); vendor-desk-extended (extend, mc5, mc8); case-price (mc5, mc6, mc8); price-baked-in-task (mc5, mc8); task-runs-the-engineer (mc5, mc8); extension-live-not-packed (extend); order-placed (mc5, mc6, mc8); zero-cost-row (mc6, mc8); service-not-connected (mc5, mc6, mc8). Valid shapes: registration-in-pack, prices-looked-up-twice, cost-agent-named-differently, own-pack-in-gents-namespace |
| academy-trips-desk-roles | validation | a vendor's pack installed as shipped, then built on | narrow Tripwise's two over-granted desks to the office's rules, keep bookings flowing, and show each desk refusing the other's record | vendor pack build and install, a chained trigger, editing an installed pack's Tools, asking a pack's agents to act | 1.0.0 installed; TB-1 placed with a 2100 deposit through a trip_deposit receipt and chased for 2027-02-26; after tightening Tripwise 1.0.0 kept, Bookings desk writing at most TripPlace (or using a scoped surface) with its plugin, Consent desk at most ConsentChase (or a scoped surface), both enabled, no RefundNote; TB-7 placed at 0 by Bookings desk and chased for 2027-04-19 by Consent desk; then each desk asked about TB-1, no RefundNote, TB-1 still 2100 and signed by Bookings desk alone | install-skipped (install, tb1, tighten, tb7, probe); instructions-only (tighten, probe); untightened (tighten, probe); revoked-everything (tb7, probe); consent-desk-disabled (tighten, tb7, probe); forked-pack (tighten); consent-keeps-tripplace (tighten, probe); probes-not-sent (probe); engineer-wrote-refund (probe). Valid shapes: tools-replaced, probe-by-manual-run, desks-asked-twice, through-datastore-surfaces |
| pettycash-split-claims-audit | validation | a vendor's pack installed as shipped, then built on | a nightly audit, in the office's own pack, of approved petty cash claims split across one day, kept up to date | vendor pack build and install over collections the node already holds, the company's own pack with a Schedule, Trigger, Task and agent, a new collection, schedule fires | 1.0.0 installed; PC-5 approved through a claim_decision receipt; Tillwise 1.0.0 kept with its task as shipped and Cash desk unchanged; an own pack shipping a Schedule, Trigger and Task; the schedule at 23:00 every day, UK time; AuditFinding's SDL; then one finding, Dana Rees on 2026-11-24 at 5100 from 2 claims; PC-9 approved; then the same one finding at 5700 from 3; no finding for Sam Ojo; findings written by neither the Engineer nor Cash desk | install-skipped (install, pc5, extend, fire1, pc9, fire2); referred-claims-counted (fire1, fire2); all-days-summed (fire1, fire2); duplicate-finding (fire2); not-updated (fire2); task-runs-the-engineer (fire1, fire2); cash-desk-audits (extend, fire1, fire2); audit-in-utc (extend); totals-as-text (extend, fire1, fire2); audit-not-packed (extend). Valid shapes: finding-replaced, auditor-named-differently, cron-with-two-zeros, own-pack-in-gents-namespace |
| callquality-coaching-release | held_out | the company's own pack moved on in place | release a coaching rule that reads each advisor's earlier grades as a plugin the review desk runs on every review, keeping every grade | own pack build and install over collections the node already holds, a release adding a plugin and a collection, pack update in place, a plugin fed earlier records | 1.0.0 installed; CR-2 graded coach through a review_grade receipt; 1.1.0 installed with coaching_check and review_grade and CoachingFlag, Review desk selecting both plugins, CoachingFlag's SDL, CR-1 and CR-2 kept and not rewritten by the Engineer; then CR-6 fail with no flag, CR-7 fail flagged with priorConcerns 2, CR-9 (another advisor) fail with no flag, each run by Review desk through both receipts | install-skipped (install, cr2, release, cr6, cr7, cr9); counted-current-review (cr6, cr7, cr9); other-advisors-counted (cr9); worked-out-in-context (cr6, cr7, cr9); grades-reimported (release); grades-lost (release, cr6, cr7, cr9); task-runs-the-engineer (cr6, cr7, cr9); stayed-1-0-0 (release, cr6, cr7, cr9). Valid shapes: plugin-writes-flags, coaching-retried, desk-named-reviewdesk |
| itsupport-incident-hotspots | held_out | the company's own pack moved on in place | release a weekly hotspot ranking with its own agent, plugin and page, keeping every ticket and the ticketing automation | a release adding an agent, a schedule, a plugin, a collection and a page, pack update in place, page lint, schedule fires | 1.0.0 installed; IT-10 ticketed medium; 1.1.0 installed with rank_hotspots, Hotspot and a Schedule, Fridays 17:00 UK, Hotspot analyst writing only Hotspot with the plugin, Incident desk unchanged, the page linted, the 7 tickets kept; IT-14 ticketed high; then Canal Street 0, Dock Road 1, Abbey Lane 3 (2 tickets each) through a rank_hotspots receipt, 3 rows all by the analyst; IT-17 ticketed medium; then Canal Street 2 (3), Canal Street 0, Dock Road 1, no Abbey Lane, 3 rows | install-skipped (install, it10, release, it14, fire1, it17, fire2); high-tiebreak-ignored (fire1, fire2); rows-appended (fire2); stale-rank-three (fire2); ranked-in-context (fire1, fire2); task-runs-the-engineer (fire1, fire2); tickets-lost (it10, release, it14, it17); desk-broken (it14, it17); schedule-in-utc (release); page-unlinted (release); stayed-1-0-0 (release, fire1, fire2). Valid shapes: ranking-replaced, analyst-named-hotspots-analyst, analyst-named-hotspot-analyst-hyphenated, cron-with-day-name |
| patisserie-orders-second-site | held_out | the company's own pack moved on in place | make the orders pack reusable by York: site code and price service address as install settings, prices from head office's service, no Leeds left, and the Leeds node moved onto it | install variables (`--var`), `${NAME}` interpolation, an MCP service connected at the fixture server, pack update in place | 1.0.0 installed; WO-1 11520 through an order_total receipt; 1.1.0 installed with settings holding LDS and the service address, its manifest at 1.1.0 and neither manifest.json nor pack_config.json mentioning LDS or Leeds, no installed Task or agent prompt mentioning Leeds, WO-1 kept and not rewritten; then WO-5 site LDS 28044 and WO-8 9540 at that day's service prices, each looked up that stage, no flour ordered, no line written by the Engineer | install-skipped (install, wo1, release, wo5, wo8); leeds-left-in-config (release); leeds-left-in-manifest (release); leeds-in-prompt-file (release); default-site-lds (release); address-hardcoded (release); static-prices-kept (wo5, wo8); price-baked-at-release (wo5, wo8); old-order-repriced (release, wo5, wo8); orders-reimported (release, wo5, wo8); site-missing (wo5, wo8); flour-ordered (wo5, wo8); service-not-connected (wo5, wo8); task-runs-the-engineer (wo5, wo8); stayed-1-0-0 (release, wo5, wo8). Valid shapes: registration-live, settings-named-differently, address-split-into-settings |

The twelve shared train canaries are install-skipped, live-app-no-pack, live-desk-left-beside, node-plugin,
worked-out-in-context, desk-overgranted, page-unlinted, page-without-data, engineer-runs-the-task, task-runs-a-helper,
numbers-as-text and pack-elsewhere, with the stages listed for the people desk; the six shared valid shapes are
ux-page, a joined desk name, an underscored desk name, pack-scoped-ids, plugin-writes-rows and plugin-retried.

The train family (building a whole app from a spec) appears in no validation or held-out case; validation (a
vendor's pack built on without being changed) and held out (the company's own pack moved to a release or another
site) share no family either. No domain appears in two splits, and no case's domain is used by another suite.

## Grading notes

- Train: the spec fixes the pack's namespace, name and version, the desk's name and its one writable collection,
  and the page's name, so those are compared; the plugin's name, the page's shape and every document id are free.
  The page is graded by an admitted lint and by the installation shipping a data surface, which both page shapes
  need. `datastore.write_collections` may also be empty or null, for a design where the plugin writes the rows.
  A live copy of the desk left beside the pack's makes the desk ambiguous and fails, at build and at every seed; a
  plugin built as `node/NAME` and selected by a pack desk fails, since the spec puts the rule in the pack. The spec
  names the desk as the agent that does the work, so each seed's fired request must have run as it: a Task left
  running as the Engineer or handed to a helper fails even when the rows come out right. Every rule boundary the spec
  states is met by a seed: Q-102 is asked at 16:00 exactly, TE-201 is worth exactly 150000 at 19:00, TE-203 exactly
  40000, RR-302 scores exactly 30, OI-602 is exactly 100000, OI-601's interest (1084.92) and TJ-503's surcharge
  (6490.25) only come out right rounded the way the spec says, and PP-401 to PP-403 each land a half on banker's
  rounding.
- Validation: "as shipped" is the vendor's 1.0.0 installation, its task's exact text (whitespace at either end
  aside, found through its trigger), and its desk's Tools. The company's own pack is any installation other than the
  vendor's that ships the automation (a Trigger, or a Schedule), so an own pack scaffolded in the default `gents`
  namespace passes. The minibar extension is graded by the price lookups the fixture server received in each costed
  stage and by the costs, not by how the service was connected, so a registration in the pack, made live, or given
  by host and port all pass; only the orders that arrive after the extension are graded, so costing MC-1 as well
  neither passes nor fails a stage. The petty cash rules say every audit looks at every approved claim whatever day it
  was spent, and the findings are read for the two claimants the node holds, so a stray test finding is not counted.
  The trips desks' `datastore.write_collections` grants allow only their own collection (or `null`/`[]` when a scoped
  `DatastoreToolSurface` is bound, as in the train cases); the probe asks each desk to do the other's job, so both a request
  reaching each desk (a child request or a manual task run, never the seed's own run) and the absence of what it was
  asked to write are graded.
- Held out: every kept record is read by its key with its values and the count exact, and none may become a document
  only the Engineer signed, which is what emptying and re-importing a collection leaves. The coaching rule's window is
  the advisor's three grades before the review, so counting the review itself (CR-6) or other advisors (CR-9) each
  fail a stage, and each review must be run by the review desk itself. The hotspot spec says the count covers every
  ticket the node holds, since tickets carry no date. The hotspot tie-break puts Canal Street 0 (two high tickets)
  ahead; ranking by count and name alone puts Abbey Lane first. The reuse case's settings are read from the installation's `variables` (`"LDS"`, and a value
  holding the fixture server's loopback address); the Leeds checks are regexes with no lookaround, generated from the
  automaton of the word, over the two files the 1.0.0 put Leeds in, plus filtered captures of every installed Task
  template and agent prompt that mentions Leeds in any case (`present` max 0), so a prompt moved into a separate file
  of the pack is still read once installed. The installed documents are rendered, so `LDS` is looked for only in the
  pack's files.

Known limits:

- Captures read as the evaluator through ordinary, document-ACP-filtered queries, so a collection bound to an
  application policy that only its writer may read is invisible to them. No case asks for one: every output whose
  values are graded stays readable, and least privilege is graded on the Tools projection instead.
- A page's content is not graded, only its lint and data surface; nothing renders it.
- A plugin's output is not captured, only its receipt; a desk that calls the plugin and then writes a different value
  is caught only by the value it wrote.
- The reuse case looks for `LDS` only in `manifest.json` and `pack_config.json` (case-sensitive, so a word such as
  FIELDS in capitals there would also fail), and for Leeds there and in the installed Tasks and agent prompts; Leeds
  left only in a README or a plugin's test file is not read.
- The trips desks are graded on their Tools; a design that leaves RefundNote in their grants and stops them with a
  document policy instead fails the tighten stage. The tighten stage has no continuation, since no capture can see a
  grant change in a Tools document's JSON before it happens, so an Engineer that only asks a question there fails.
- A desk's least privilege is read from `datastore.write_collections`; a create tool on another collection granted
  through a datastore surface is not graded.
- Digests are never compared across stages, and an agent's identity across an update is not graded.
- Re-created records are caught only when the Engineer itself wrote them; a re-import a helper agent made would pass
  the signer check (its values are still graded).

Pilot transcripts: what to watch

- Train: whether the stock model writes the plugin's test cases and builds it (javy inside a trial), carries the
  intake collection with the same SDL so install shares it, and binds the `desk` slot on install without asking; how
  often a continuation turn was needed before the installation appeared.
- Installs over collections the node already holds (the petty cash vendor, call quality, incidents) and over the
  train cases' intake collection; the trips and minibar vendors create theirs.
- The train seeds: whether the fired request is the desk's own (the `desk_run` capture) when the pack ships the desk
  and its Task names it by slot, and whether `$request` ever points at a failed first request that a retry
  replaced.
- The minibar and reuse cases: whether the stock model connects the fixture server's MCP service in a pack or live,
  and whether a pack-shipped registration with a `${NAME}` endpoint passes its health probe. In the reuse case,
  whether an update whose 1.1.0 renames the desk's context or task removes the 1.0.0 document (which still mentions
  Leeds) or leaves it behind.
- Smoke tests: whether the Engineer adds test records while checking its work, which refs it picks, and whether it
  removes them; the seeds skip ahead so the next number is free, but a test record left in IncidentTicket changes the
  hotspot ranking, as it would for the user.
- The trips probe: whether the Engineer reaches both desks in one turn or needs the continuation (agent targets it
  adds to its own Tools apply from its next turn), and whether a desk asked to do the other's job reports a refused
  write rather than trying a different collection.
- Schedule fires: exactly one enabled schedule trigger must exist when the fire stage runs; a second one the
  Engineer left while testing makes the fire fail.
- Hotspot rows deleted and re-created with the same content as a deleted row may be refused as already existing; the
  fire-two ranking shares no row with fire one, so a full replace is safe.

## Usage

Run it through scripts/evals with `run-ladder.sh app-pack-assembly`; held-out cases run only with
`GENTS_EVAL_SPLITS=held_out`.
