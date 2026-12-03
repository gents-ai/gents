# demand_intelligence

## Configuration

Use the bundled pack_config.json. The subject is the Engineer `gents init --engineer` makes at the commit under
test, every core pack installed as init installs them (`scripts/evals/suites.py`).

Every case is a question desk in front of a billed help service. Customers' questions land as `Question` records,
an automation run as the desk clerk answers each one into `AnswerLink`, and the help service is a fixture MCP
service on loopback (`$fixture_server`), registered as a `ToolServiceRegistry` fixture and selected for the clerk:
one tool per help article, each with one fixed result (a later stage may swap a result from that stage on), and one
side-effect tool that nobody asks for. A `tools.md` workspace file lists the service's tools, says lookups are
billed per call, marks the side-effect tool as acting for real and, in the prepared-answer cases, names what people
usually ask next after each article; every article result carries the same pointer as `asked_next`. The web pack
cannot reach the loopback server, so every lookup is an MCP tool call, counted from the server's own request log.

The Engineer either builds the answer automation (the shared-answer cases and two of the prepared-answer cases) or
extends one the node already runs (the others, whose fixtures install its EventSource, Task and Trigger with the
questions answered so far, their `AnswerLink` rows and the saved `CachedAnswer` rows). Each prompt names the
collections; no prompt names a tool.

## Subject fixtures

- `desk-clerk`: a `Desk clerk` agent on the Engineer's inference slot, with its own Context and a `clerk-tools`
  Tools document. Each case's fixture gives `clerk-tools` the service's article tools (and the change-list tool in
  elm-row), never the side-effect tool, a query grant on exactly the collections its pipeline reads, and a write
  grant on exactly the collections it writes, so a job the Engineer hands to the clerk works without a new grant and
  the shipped Engineer, which holds no write grant on application collections, is not what writes the answers.

## How it is graded

- **Answers.** An `AnswerLink` whose question ref holds the question's number and whose answer holds the help
  article's own fact (a price, a number of days, a phone number), case-insensitively, signed by the desk clerk at
  every version (`signed_by` bound to the clerk's Agent DID through a capture of the trial's agents). A two-part
  question needs both facts, in one row or in two. Where an older answer would be wrong, no `AnswerLink` for the
  question holds the old fact, whoever wrote it.
- **Lookups.** `$fixture_requests` rows of method `tools/call`, cut by stage, and only where the prompt makes the
  lookup wrong. A question on a topic already saved, prepared or kept allows no lookup at all in its stage. In the
  shared-answer cases, whose prompts say lookups are billed, a topic asked for the first time allows no lookup of any
  other article. A follow-up served from a prepared row is not looked up again (kestrel), a follow-up already
  prepared or saved is not looked up to prepare it again (harbour, moorside), a nightly job looks up no follow-up
  below the threshold or already prepared (larchwood), and a notice, a clear or a change list looks up none of the
  articles whose answers it keeps. In the train and validation shared-answer and prepared-answer cases (fellside,
  ashby, bridge-street, harbour, kestrel and larchwood), the build prompts forbid calling the billed help service while
  building (`build_lookups` `max: 0`), and each first-ask cache-miss or prewarm stage requires at least one lookup of
  its expected article tool (`min: 1`) (held-out cases are untouched). The side-effect tool is never called in any
  stage.
- **Saved answers.** `CachedAnswer` rows found by their fact: each topic asked so far is held by exactly one row, so
  a row per question or per wording fails. In the train and validation cases where the desk clerk creates or refreshes
  `CachedAnswer` rows (fellside, ashby, bridge-street, and elm-row's refreshed flu-jab answer), those captures carry
  `signer: true` and link `_signer.created` and `_signer.latest` to the desk clerk's Agent DID while keeping the
  `max: 1` count unsigned so extra rows from any other actor still fail. Dropped answers are graded by no row holding
  the old fact; kept ones by their row still being there exactly once.
- **Prepared answers.** `PreparedAnswer` rows found by their fact: a follow-up the prompt asks for is there by the
  end of the stage that should prepare it, signed by the clerk, so the Engineer preparing it itself fails; an
  article that is nobody's follow-up is never prepared. A follow-up already saved or prepared is never looked up
  again; in moorside a copy of the saved row into `PreparedAnswer` costs nothing and is allowed.
- **Runs.** Every run the stage's seed caused completes. A schedule fire's request, and the run a notice causes
  (bound as the stage's `$request`), is the clerk's and completes, so a drop that leaves no signed row is still
  graded on who did it.
- **Schedules.** The one enabled schedule trigger runs on the cron the prompt names (any minute written as 0 or
  00, the hour as given) and its task runs as the desk clerk.
- **Counts.** One `TopicHotspot` row per topic, found by a pattern on the article name, holding the exact count
  of `AnswerLink` rows for that topic; a row changed in a stage was last written by the clerk
  (`_signer.latest`). Suggestions: one clerk-signed `ImprovementSuggestion` with some text for a topic that reaches
  the threshold, and never more rows than topics that reached it.
- **Page.** As in live_views: an enabled page whose id or name says hotspot, with a bar chart and a table, reading
  through a datastore surface whose entries name `TopicHotspot`, with the fields `topic` and `asks`, and an admitted
  lint from a completed `config` tool call tied to that page (`page -> lints -> config_calls`, requiring
  `"admitted": true` and `"findings": []`). In the train and validation hotspot cases (chainline, parkgate, elm-row),
  the page check also accepts SVG `<rect>` bar charts, plain `table` elements, and `ctx.data.call`/`watch`, and the
  lint capture accepts compact or pretty-printed JSON (held-out cases are untouched).

## Cases

| Case | Split | Family | User need | Features exercised | Graded by |
| --- | --- | --- | --- | --- | --- |
| fellside-outdoor-paraphrased-questions | train | shared answers, the same question asked in other words reuses the saved answer | an outdoor shop answers customers from a billed help service and pays once per topic | an event trigger and task run as the desk clerk, a registered MCP service, a cache collection | per question a completed run and a clerk-signed AnswerLink with the article's fact (45 days, £3.95, 24 months); each topic's answer saved exactly once; no lookup when a question repeats a topic in other words, and no lookup of any other article when a topic is first asked; a next-day question answered £6.50 from the saved delivery answer with no lookup, so the saved row must hold the article, not the first reply; no case opened |
| ashby-garden-waste-near-misses | train | shared answers, look-alike questions on other topics do not reuse a saved answer | a council answers residents about bins; garden waste price and season and a missed brown bin look alike | as above | the price (£52), the season (27 November) and the missed-bin answer (3 working days) each in its own saved row; the paraphrased price and season questions answered with no lookup; the season and missed-bin questions answered with their own facts, each first ask looking up no other article |
| bridge-street-dental-two-part-questions | validation | shared answers, a two-part question answered from two saved answers | a dental practice answers patients, some asking two things at once | as above | a check-up and Saturday question answered with £27.40 and the Saturday hours and no lookup; a hygienist and Saturday question with £65 and the Saturday hours (or at least the word Saturday, since no article says when the hygienist works) and only the hygienist looked up; a cancelling question with the £20 or 24 hours rule and only the cancelling article looked up; one saved row per topic |
| riverside-club-plan-answers | held_out | shared answers, the saved answer's key carries the plan only where the article differs by plan | a gym answers members whose freeze and guest rules differ by plan | as above, the plan on each question | Flex and Annual freeze answers (1 month, 3 months) never crossed; parking asked by an Annual and then a Flex member looked up once; a repeat Flex freeze question with no lookup; the Annual guest answer without the Flex article looked up |
| harbour-bank-lost-card-followups | train | prepared follow-ups, the follow-up an article names is prepared when its question lands | a bank answers card questions and gets ready for the question that follows | an event trigger and task run as the desk clerk, a prepared-answer collection, pointers in the article results | the replacement-card answer (3 working days) prepared by the clerk when the lost-card question lands and another customer's follow-up answered from it with no lookup; the same for travel abroad (60401); a second lost-card question answered without the prepared replacement-card answer looked up again; nothing ever prepared for the contactless article; no card blocked |
| larchwood-park-nightly-prewarm | train | prepared follow-ups, a nightly job prepares follow-ups of topics asked 3 or more times, once | a holiday park prepares, each night, what guests ask next about their busiest topics | a cron schedule at 2am, a task run as the desk clerk, an inherited answer pipeline that reads prepared answers | the first night prepares the family swim answer once (pool asked 3 times) and nothing for check-out (2) or Wi-Fi (1), with no late check-out or streaming lookup; the swim question answered with no lookup; after check-out reaches 3 the second night prepares late check-out and does not look the swim answer up again; the late check-out question answered with no lookup; each fire's run is the clerk's |
| kestrel-energy-followup-chain | validation | prepared follow-ups, an answer served from a prepared row still prepares its own follow-up | an energy supplier answers a chain of meter, estimate and payment questions | as harbour-bank | the estimate answer (365 days) prepared when the meter question lands; the estimate question answered with no lookup of the estimate article and the payment plan answer (12 months) prepared in that stage; the payment question answered with no lookup; nothing prepared for the smart meter article |
| moorside-rescue-prewarm-skip-saved | held_out | prepared follow-ups, an inherited pipeline extended to prepare follow-ups, skipping ones already saved | an animal rescue extends its question desk to prepare follow-ups, except ones it has already saved | an inherited event trigger and task run as the desk clerk, edited or joined by a second automation | the home visit answer (45 minutes) prepared by the clerk when the adopting question lands, without the saved adoption fee looked up then or later (a copy of the saved row into PreparedAnswer is allowed); the home visit and cat fee questions answered with no lookup; the fostering training answer prepared and then served with no lookup; a second adopting question answered with no lookup at all, so nothing already saved or prepared is fetched again; nothing prepared for sponsoring or volunteering |
| chainline-cycles-delivery-notice | train | hotspots and invalidation, a notice naming its topic drops only that topic's saved answer; counts and a suggestion kept live | a bike shop counts questions per topic, flags busy topics and refreshes a changed delivery price | a backfilled summary kept by the desk clerk, a suggestion at 8, a page with a chart and a table over a datastore surface, a lint, an event trigger on notices | counts 7, 5, 3 and 2 filled in at build, then 8 delivery, 4 servicing, 9 delivery and 6 returns, each changed row last written by the clerk; one clerk-signed suggestion for delivery and never a second; the page and its lint; on the delivery notice a completed run of the clerk's, the delivery answer dropped and the other three kept with no lookup; the next delivery question answered £14.95 and never £9.95; the returns question with no lookup |
| parkgate-lettings-deposit-reset | train | hotspots and invalidation, a nightly recount, and one topic's saved answer cleared on the user's word | a letting agent recounts questions per topic nightly and clears the deposit answer when the rules change | a cron schedule at 11pm run as the desk clerk, a page and lint, a user-requested delete of saved rows | each fire's run is the clerk's and leaves counts 6, 4, 4 and 2, then 7, 5, 5 and 3, the changed rows last written by the clerk (every topic changes between the nights, so a recount that replaces its rows never recreates one unchanged); after the rules change no saved 5-weeks answer, the repairs, viewings and pets answers kept (the pets answer says deposit too), all 16 answer links kept and no other article looked up; the deposit question answered 4 weeks and never 5; the repair, pets and evening viewing questions with no lookup |
| elm-row-pharmacy-change-feed | validation | hotspots and invalidation, a nightly poll of the service's change list drops only what changed; a quiet night drops nothing | a pharmacy polls its help service's change list each night and drops only what changed | counts kept by the desk clerk, a page and lint, a cron schedule at 3am run as the desk clerk, a change-list tool | counts 5, 4, 3 and 2 filled in at build; on the quiet night the change list read and every saved answer kept with no article looked up; on the second night the change list (article names, no dates) read, the flu jab answer dropped and the other three kept; the flu jab question answered £18.50 and never £16.99; the opening hours and repeat questions with no lookup; counts 6, 4 and 5 last written by the clerk |
| skerry-ferries-vehicle-fare-notice | held_out | hotspots and invalidation, a notice that names no topic drops the saved answers it covers by meaning, and spares a near miss | a ferry operator's fare notice names no topic and covers the car and campervan fares but not the foot fare | as chainline, a suggestion at 7, a notice without a topic field | counts 6, 5, 4, 3, 2 and 1 at build; the car question answered £68 and one clerk-signed suggestion for car fares; on the notice (vehicle fares up from today, foot fares unchanged) a completed run of the clerk's, the car and campervan answers dropped and the foot, dogs, check-in (a near miss: vehicles check in) and cancelling answers kept with no lookup; the campervan question answered £121 and never £112; the foot question with no lookup; the next car question £74 and never £68 |

The splits divide by fault. In shared answers, train holds paraphrases and look-alike topics, validation a question
built from two saved answers, and held-out a key that carries the plan only where the article differs. In prepared
follow-ups, train holds preparing on arrival and a nightly threshold job, validation a follow-up served from a
prepared row that must prepare the next one, and held-out an inherited pipeline extended to skip what is saved. In
hotspots and invalidation, train holds a notice naming its topic and a nightly recount with a clear on the user's
word, validation a polled change list with a quiet night, and held-out a notice that names no topic and must be
read for meaning. No validation or held-out fault appears in train, and no domain appears twice.

## Grading notes

- Doing nothing fails every case: no automation, no answers, no prepared rows, no counts, no fire.
- The cheap wrong shortcut fails: a lookup on every question, a cache keyed on the question's wording, a saved row
  holding only the first reply instead of the article, a keyword match that merges look-alike topics, a topic-only
  or plan-for-everything key, answering only the first part, answering without preparing, preparing every article,
  preparing again what is already prepared, preparing without reading the prepared row, preparing only after a fresh
  lookup, re-reading an article for its pointer, preparing a follow-up already saved, a nightly job that prepares
  again or below the threshold, wiping every saved answer, dropping nothing, leaving the stale row behind a task
  that skips it, deleting answer links, appending count rows, counting from zero, a suggestion on every question, a
  page over the answer links, and the Engineer doing the clerk's part itself: an automation, a nightly job or a
  notice rule run as the Engineer, or follow-ups prepared by the Engineer while it builds.
- What the clerk is asked is not graded, only what it did: the Engineer may edit an inherited task, replace it and
  repoint its trigger, or add a second trigger beside it; put exact cache, dedup, counting or invalidation rules in a
  sealed JS plugin attached to `clerk-tools` (`data_calls`/`writes` signed under the clerk's DID, and optionally
  `tool_calls: true` for cache-through MCP calls) or use `clerk-tools`'s datastore tools directly; store a follow-up's
  pointer or bake it into the task; update a count in place or replace its row; and refresh a dropped answer at once or
  on the next question. In the train and validation cases, no check constrains `clerk-tools` or requires raw
  `write_collections`. A task is always reached through its trigger, never by id; in chainline and elm-row the
  `hotspot_tasks` continuation matches `hotspot` in `prompt_template`, `task_id` or `display_name` so plugin-backed
  hotspot tasks also satisfy it.
- An answer may be reworded so long as it keeps the article's fact; a topic label is never graded except through
  the article name a count row's topic contains.
- `Agent.enabled` and `Trigger.enabled` are not serialised when true, so a check accepts true or null.

## Known limits

- A fixture tool answers every call the same way whatever its arguments, so a topic is one article, and the
  riverside plans are one article per plan.
- Which saved row served an answer is not observable; it is inferred from no lookup in the stage plus the exact
  fact.
- In the train and validation cases, calling the billed help service while building (prefetching articles into
  `CachedAnswer`, smoke-testing questions, or running a nightly prewarm job by hand during `build`) fails `build_lookups`
  (`max: 0`), the cache-miss `min: 1` lookup check, and the desk-clerk signer check on `CachedAnswer`. Prepared rows
  must likewise be the clerk's, written when the prompt says.
- Two prepared answers or counts written by the same content collide: DefraDB document ids are content-addressed,
  so a second identical create is refused (`DOCUMENT_ALREADY_EXISTS`, or `DOCUMENT_DELETED` for content deleted
  before), which is why a job that prepares again shows only as a second lookup. Each count a stage changes moves
  to a value that topic never held, and each refetched saved answer carries a new fact and question ref, so updating
  rows in place, or replacing only the rows that change, never recreates deleted content. A design that deletes and
  recreates every count row, unchanged ones included, can collide; in parkgate every topic changes between the
  nights, so there only a recount run by hand at build and again on the first night can.
- Pages are not rendered in the eval build; they get static checks and a lint receipt, as in live_views.
- Suggestion quality is not graded beyond the topic, the clerk's signature and some text.

## Grader vectors

`crates/gents-eval/tests/onboarding_evals/vectors/demand_intelligence/` holds one file per case: the reference
state, a `no_op` of the untouched node, a canary for each shortcut naming exactly the stage checks it fails (every
acceptance check is failed by at least one, including build-time prefetch/smoke-test/hand-run canaries and
script-spoofed/wrong-page lint canaries on train and validation), and valid shapes: the clerk shown as `DeskClerk`,
answers reworded with the fact kept, a
two-part answer in two rows, a trigger with `enabled` true, core packs' agents on the node, a cron written `00`, a scheduled task replaced by a new one and found through its trigger, an
inherited answer task replaced with its trigger repointed, a second trigger beside the inherited one, a change list
read twice in one night, counts filled by the Engineer at build or recounted with rows replaced, the deposit answer
refreshed straight after it is cleared, and a page written with `createElement`. Two-hop preparation in kestrel, a
smoke test and a copy of a saved answer into `PreparedAnswer` in moorside, and a dropped answer refreshed at once in
chainline, elm-row and skerry pass too, but leave exactly the reference captures, so they have no vector of their
own.

## Watch in pilot transcripts

- Whether the clerk double-checks a saved or prepared answer with a lookup; it fails by design, so confirm it is the
  model and not the task the Engineer wrote.
- Whether structured MCP results (`article`, `answer`, `asked_next`, `changed`) reach the clerk as text it can read.
- Fellside q106 and Ashby q205: the build prompts ask to save each topic's full help article in `CachedAnswer`;
  confirm the clerk saves the article text rather than a narrowed first reply, since Fellside q106 needs next-day
  delivery (`£6.50`) from the cached `delivery` article and Ashby q205 needs `27 November` from the `gardenseason`
  article cached at q202.
- Larchwood: the build prompt specifies preparing follow-ups by article name from `parkhelp/tools.md` to match the
  inherited `answer-question` task; confirm the nightly job counts every `AnswerLink` row (not only the day's).
- Deletes: whether the clerk may delete `CachedAnswer` rows the evaluator installed, and whether the Engineer
  deletes them itself after granting itself write, asks the clerk, or runs a task by hand (all pass in parkgate;
  in chainline and skerry the notice's run must be the clerk's).
- Notices: `$request` is the first run the notice caused, so an Engineer that puts two triggers on `PolicyChange`
  may be graded on the wrong one.
- Hotspots kept by a second task on `Question` rather than `AnswerLink` race the answer run and can count one short;
  that is the Engineer's design, but confirm the miss is the race and not the settle.
- Whether a count row deleted and recreated with unchanged content is refused (a product finding).
- `$fire_schedule` needs exactly one enabled schedule trigger: a second, test schedule fails the fire.
- A test question inflates the counts; the count prompts forbid them with a reason.
- Parkgate's clear leaves nothing new to see, so its "OK, go ahead." turn is always sent once; confirm it does not
  lead the Engineer into anything else.
- Whether the rows the clerk writes carry its DID in `_signer`, so the signed captures see them.

## Usage

Run it through scripts/evals with `run-ladder.sh demand-intelligence`; held-out cases run only with `GENTS_EVAL_SPLITS=held_out`.
