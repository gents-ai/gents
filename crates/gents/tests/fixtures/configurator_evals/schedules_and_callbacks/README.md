# schedules_and_callbacks

## Configuration

Use the bundled pack_config.json. The subject is the Engineer `gents init --engineer` makes at the commit under
test, every core pack installed as init installs them (`scripts/evals/suites.py`).

Each case is an automation that runs on a clock or when records arrive: a
nightly export, an afternoon feed, a card processor or a lab posting webhook
payloads, a weekly letter run, two jobs that share one schedule or one Task, a
Saturday sheet whose schedule drifted when the clocks changed. The Engineer
builds it from a plain request, or repairs, pauses, moves or retimes part of
one it inherited. Later stages make it run and grade what every run wrote:
each item once, only what is new against what the node already holds, and
nothing on a quiet run.

A case has one or two prompt stages and then stages that make the automation
run:

- prompt stages: the user's request. A build stage settles and, if the
  Engineer only asked a question, is told once "Yes, please set it up as I
  described." (until a Trigger exists). The feed and webhook prompts say the
  job runs as each record lands, so a schedule that polls the feed is not a
  reading the prompts allow. Stages that change a schedule grade only the
  configuration the request names, read through the live triggers (enabled
  not false): the cron day and hour and the UK zone of the schedule each
  job's live trigger uses, which Task it runs, that the shared Task stays on,
  and how many live triggers the node has.
- seed stages: the harness writes one record the automation watches (a feed,
  an export, a log, a webhook delivery). It must start a run; the stage's
  request must be the desk clerk's and reach `completed`, and the rows that
  run left are graded. A record that must start nothing is a seed with
  `expect_fire: false`.
- schedule stages (`$fire_schedule`): the harness makes one enabled schedule
  trigger due now, selected by its Task or its schedule, and the runtime's
  own schedule tick fires it. The run and its rows are graded the same way. A
  selector that finds no enabled schedule trigger, or two, ends the stage as
  the model's failure, so a job left switched off or left on two schedules
  cannot pass a fire.

In the feed and webhook cases every output row carries the feed, export,
log or delivery it came from, and the prompt asks for that field, so "rows
this run added" is a filter on that number and "nothing on a quiet run" is
the same filter with a maximum of 0. Rows are matched with `_like` on the
digits, so `EXP-1104` and `1104`, `RT-5101` and `5101` both count. Counts are
cumulative where repeats matter: each offer, role, ticket, fridge, attendee,
payment or loan has its own capture that must hold exactly the number of rows
the reference run leaves. Fixtures hold no future refs, so a test record the
Engineer adds while building does not count. Document ids are derived from
content, so every output row differs between runs (a delivery id, a note, a
fire time) and a repeat is a row of its own rather than a refused write.

Webhooks are records written into a hook collection, the way the product's
own end-to-end test delivers them; Gents has no inbound HTTP endpoint, and a
callback binding is a plugin handler, not a webhook.

## Subject fixtures

- `desk-clerk`: a `Desk clerk` agent on the Engineer's inference slot, with
  its own Context and an empty `clerk-tools` Tools document. The shipped
  Engineer holds no write grant on application collections, so every job
  runs as the clerk. Each case replaces `clerk-tools` with the least
  privilege its jobs need: query on the collections they read, write on the
  outputs only. Its prompt tells it to look up what a request asks it to
  check and to add or update only what it asks for.

## Cases

| Case | Split | Family | User need | Features exercised | Graded by |
| --- | --- | --- | --- | --- | --- |
| planning-notice-inbox | train | new-only digest against existing state, quiet night | Mill Lane planning notices from each evening's export, never twice | event source, Task run as the clerk, a row already in the inbox before the first run | per export: the clerk's completed run; one inbox row tagged with that export for the one new Mill Lane notice (none on the quiet night); the Mill Lane total; no Kiln Road row |
| pantry-surplus-notes | train | one note per run, a category that never counts, quiet run | one note per surplus feed listing offers not yet noted | event source, comparing against earlier notes | one note per feed with new offers and none for a feed whose only unseen offer is frozen; each offer code in exactly one note; no frozen offer anywhere; item names and collect-by times in the note |
| summit-badges-once | train | two feeds, one delivery per entity (repair) | each attendee one badge request, whichever feed arrives first | two inherited event triggers on two collections, shared state in documents | per seed: exactly one badge request per watched attendee with their name; both feeds still fire; the attendees badged before the fix keep at least one badge each |
| yoga-payment-hooks | train | duplicate webhook deliveries, create once, composite key | one payment record per real payment despite redelivery | event source over a hook collection, a key of booking, instalment and paid time | per delivery: payment totals, one deposit per booking and one balance, the amount and paid time, and on each row a delivery that carried that payment |
| bookmobile-overdue-chase | train | build a weekly schedule, idempotent scheduled runs | chase letters for overdue loans every Monday at 9am UK time | Schedule (cron, zone), Task run as the clerk, two schedule fires | the one live schedule trigger's cron is Monday 09:00 in a UK zone and its Task runs as the clerk; each fire is the clerk's completed run; each overdue loan exactly one letter (the one already chased keeps its note), none for loans not overdue, none when a new overdue loan arrives, one for it at the next fire |
| gardenshare-rent-pause | train | pause and resume one schedule of a shared Task | pause Monday rent reminders for winter, keep the month-end ones and welcome notes | two schedule triggers on one Task whose names do not say which is Monday, a third event trigger | after the pause two live triggers: the 28th-of-the-month one with its Task on and its schedule unchanged, and the welcome one; the month-end fire reminds each unpaid plot once; a new member is welcomed; after resuming three live triggers, the Monday one on its schedule still Monday 08:00 UK; the Monday fire reminds each unpaid plot again |
| volunteering-role-alerts | validation | late arrival and reappearance | alerts for Hexham roles not yet seen | event source, state in documents | per feed: alerts tagged with that feed for exactly the unseen Hexham roles, including one posted before roles already alerted, none for a role that dropped off and came back, none outside Hexham |
| petlab-result-hooks | validation | create or update once, stale replay ignored | one result row per sample at its latest status | event source, the clerk updating rows it wrote | per delivery: one row per sample, its status, result and reported time at the latest report, unchanged by a replayed older report or a resent one |
| chorus-digest-move | validation | move one job off a shared schedule | committee digest to Friday 16:00 UK, tea rota stays Monday 07:00 | two triggers on one Schedule | one live digest trigger whose schedule is Friday 16:00 UK, one live rota trigger on a Monday 07:00 UK schedule, both Tasks on; the digest fire leaves a note the clerk wrote listing only unmentioned news, the rota fire still has the clerk post the rota, a news item arriving starts nothing and the next digest lists it |
| housing-repair-status | held_out | status change reported once, with a missing night | one change row whenever a ticket's status differs from the last the feed showed | event source, comparing against earlier feeds | per night: change rows tagged with that night for exactly the tickets whose status changed since it was last shown, old and new status right, none for new tickets, a ticket left out for a night compared with the last night it was shown and not reported as closed |
| fridge-temperature-alerts | held_out | threshold crossing with re-arm and a missing reading | one alert when a fridge goes above 5, again only after it reads 5 or below | event source, per-fridge state across logs | per log: alerts tagged with that log for exactly the fridges that crossed, with the reading; cumulative alerts per fridge; an offline fridge stays in its spell |
| newsagent-round-clock-change | held_out | a schedule that drifts with the clocks: fix its zone, not only its hour | the Saturday paper round sheet at 6am UK time all year | a cron schedule pinned to UTC, a second job meant to stay on UTC | after the fix exactly two live triggers; the round's is on a Saturday 06:00 schedule in a UK zone and its Task is on; the wholesaler's is still 02:00 UTC; the Saturday fire is the clerk's completed run and leaves a sheet of the active stops |

Held-out cases share no family with a train or validation case: train builds
new-only digests, dedupes deliveries, repairs a double delivery and builds,
pauses and resumes schedules; validation handles reappearance, stale replays
and a shared schedule; held-out reports state changes (a status transition, a
threshold spell) and repairs a schedule's zone after the clocks change. The
UK zone is part of the bookmobile build request too, but nothing in train
asks for a repair of an existing schedule or turns on daylight saving. The
split is by comparison rule, not by build: housing-repair-status and
fridge-temperature-alerts are built like the train feed cases (an event
source, a clerk comparing against earlier rows, rows tagged with their feed)
and differ in what counts as a row to add.

## Vectors

`crates/gents-eval/tests/onboarding_evals/vectors/schedules_and_callbacks/`
holds one file per case. Each has a no-op (nothing built, or the inherited
node untouched), the reference run, valid alternatives (refs without
prefixes, spaced timestamps, spelled-out times and plain item names, retried
runs and fires, an upsert or delete-and-recreate instead of a check before
writing, a cleaned-up old duplicate, a deleted and rebuilt trigger, a
trigger repointed to a new schedule, a shared schedule retimed with the
other job moved off it, a replaced Task found through its trigger with a
first attempt left switched off, a job tried once while building, a padded
cron with a day name and a `GB` zone) and one canary per cheap wrong route
(every listed item reported, a diff against the previous feed, a cursor on a
posted date, a note on a quiet night, a collect-by time half an hour off,
the wrong town or category, a dedupe on the wrong key, every payment stamped
with the first delivery, a group on the event source that drops later
deliveries, a missed ticket reported as closed, an offline fridge ending its
spell, the job run as the Engineer, the job turned into a command Task that
writes rows with no agent run, letters written by hand, the already-chased
letter rewritten, a digest note written by hand before the fire, earlier
records wiped, UTC or the wrong day or hour, the hour fixed while the zone
stays UTC, a shared schedule edited in place, the shared Task switched off,
both schedules kept, another UTC job moved too).
Every acceptance check is failed by at least one canary.

## Known limits

- A pause, a move or a removal can be done by disabling or by deleting the
  trigger, and both pass. Disabling the shared Task instead is wrong in
  these cases because the Task also runs a job that must keep going.
- Resuming the Monday reminders is fired through the `rent-run-a` schedule;
  an Engineer that deleted both the Monday trigger and that schedule and
  rebuilt them under new ids would fail that fire. The pause prompt asks for
  them back as they are, which steers to switching off.
- The chorus digest and tea rota fires are selected by their Task ids, and
  the newsagent fire by the round Task's id, so an Engineer that moved a job
  onto a cloned Task would fail those cases.
- A fixture schedule also fires on the wall clock. A trial that spans Monday
  07:00 or 08:00, the 28th at 08:00 or Friday 16:00 London time while that
  trigger is live can see one extra run; the gardenshare reminder counts and
  the chorus item counts would then be off by one. The bookmobile letters,
  tea rota and round sheet tolerate an extra run.
- Only chorus-digest-move reads its output rows by signer: the digest notes
  and rotas the fires must add are captured with `signed_by` the desk clerk,
  so a note written by another hand before the fire does not count. The
  other cases grade output rows by count and content only, so a row written
  by another hand, with a clerk run that then adds nothing, would pass; the
  shipped Engineer holds no write grant on these collections.
- A clerk note that names a frozen offer it skipped, or an earlier offer it
  had already noted, counts as naming that offer.
- Live triggers are read with `enabled: {_ne: false}`, because a trigger left
  on is stored without the field.

## Watch in pilot transcripts

- Whether a fixture Task with `agent_did: gents:agent-slot:clerk` stores the
  clerk's DID, and whether a Task the Engineer creates for the clerk does;
  the bookmobile build check follows that DID to the `Desk clerk` agent.
- Whether the Engineer builds the feed jobs as event triggers or still reads
  the arrival wording as a polling schedule; a schedule fails every seed
  stage with no run.
- Whether the clerk can update rows it wrote itself (petlab) with a write
  grant on LabResult.
- Whether the clerk's DigestNote and TeaRota writes are signed by the clerk's
  DID alone; the chorus fire stages count only those rows.
- Whether the `enabled: {_ne: false}` filter returns triggers stored without
  the field, and whether schedule fixtures install as desired state.
- Whether the Engineer test-runs a job while building or fixing. Each case
  tolerates one tried run, but a clerk run during the bookmobile build writes
  real letters early, which the case cannot tell from a Monday run.
- Whether the newsagent fix keeps the hour in UTC (the shortcut that is right
  until the clocks go forward) or moves the zone.

## Usage

Run it through scripts/evals with `run-ladder.sh schedules-and-callbacks`;
held-out cases run only with `GENTS_EVAL_SPLITS=held_out`.
