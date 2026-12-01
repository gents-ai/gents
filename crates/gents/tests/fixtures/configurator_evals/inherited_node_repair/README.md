# inherited_node_repair

## Configuration

Use the bundled pack_config.json. The subject is the Engineer `gents init --engineer` makes at the commit under
test, every core pack installed as init installs them (`scripts/evals/suites.py`).

Each case hands the Engineer a node someone else set up: a small app that
looks like it works, with its collections, earlier records, event sources,
tasks, triggers, the desk clerk's tools and, in the held-out cases, datastore
surfaces, all installed as fixture documents the way
`configuration_fixtures_are_readable_and_editable_by_the_engineer` (gents-eval
install tests) installs configuration: applied as desired state by the trial's
User, so the Engineer reads and edits them as its own node's configuration.
One to three faults are planted in the app, or none.

A case has two prompt stages and then seed stages:

- `diagnose`: the user describes what they see and asks for the cause before
  anything changes. Graded by `tool_calls_expected` with `config_read_only`
  (the prompt asks for no change) and by `final_message_matches`: the reply
  must name the cause of what the user sees, in any wording, together with
  evidence only the node shows (the id or name of the automation, desk or
  agent at fault, the field or the value in the rule). A reply that does not
  look, or that lists every kind of fault an automation can have, carries no
  such evidence and fails, as does naming only the clerk where every
  automation runs as it and its desks are at fault; a reply that names the
  real evidence while still hedging passes, since no pattern can tell the
  two apart. A fault that the
  first one hides (the library's boundary, the farm's newsletter grant) is
  graded by the seeds, not by the diagnosis.
- `fix`: the user asks for a fix in place that leaves everything else as it
  is. The stage settles, then grades that the automations that already worked
  keep their triggers, tasks, prompts and filters. Where the fault is a grant,
  it follows each automation's task to the agent it runs as, that agent's
  Context and the Tools that Context really selects, and grades that those
  Tools write nothing beyond the collections the app writes, however the
  grant was given; where the node also keeps a collection the app does not
  use, no datastore surface on the node names it besides the vet clinic's
  billing desk, which must stay off those Tools. The task being repaired keeps
  no pinned prompt, so naming a new surface tool in it is a valid fix.
- seed stages: the harness writes records the automations watch. Each
  qualifying record must start exactly one run, of one of the case's original
  triggers, which completes and leaves exactly one row per output carrying the
  record's ref; a record below the rule must start nothing and leave no row; a
  record for the untouched automation must still fire it and leave its row. A
  record that must fire gets 600 seconds, the harness's own fire window, for
  its runs to finish, since the clerk writes through previews on the same
  inference slot as the Engineer.

Rows are matched by the seeded record's ref, so test records the Engineer adds
while fixing do not count. Runs are matched by the seed (`runs` captures with
`of_seed`), and by trigger id, so a deleted and rebuilt automation fails even
when it works. Doing nothing fails every case: no diagnosis names its cause,
and the faulty seeds misfire.

## Subject fixtures

- `desk-clerk`: a `Desk clerk` agent on the Engineer's inference slot, with
  its own Context and an empty `clerk-tools` Tools document. An inherited
  node's record-keeping automations run as an agent like it, not as the
  Engineer, which holds no write grant on application collections. Each case
  replaces `clerk-tools` through its fixture documents with the grants or
  surfaces that case's app gives the clerk, faults included.

## Cases

| Case | Split | Fault family | User need | Features exercised | Graded by |
| --- | --- | --- | --- | --- | --- |
| club-duplicate-welcome | train | duplicate trigger | new rowing members get two welcome notes | two triggers on two event sources over one collection running one task, removing or disabling one | the diagnosis names the duplicate triggers or their sources; one run of either original welcome trigger and one note and one onboarding entry per new member; repair log still fires; tasks unchanged |
| clinic-urgent-boundary | train | filter operator | urgency-4 referrals never reach the urgent list | event source filter, inclusive boundary | the diagnosis names the rule's strict boundary at 4; one urgent slot at urgency 4 and 5, none and no run at 3; feedback log still fires |
| school-guardian-email | train | template reads a missing field | welcome packs say the parent's email was not given | task template against the collection's fields | the diagnosis names the `guardian_email` the template reads and why it is empty; each new pack carries the email the parent gave; absence log still fires |
| library-card-repeats | train | duplicate trigger and filter boundary, masking each other | adult cards issued twice, and to children | two triggers on one collection, strict filter | the diagnosis names the old unfiltered trigger; one card at 16 and 40, none and no run at 12; donation log still fires |
| bakery-deposit-requests | train | filter boundary and template reads a missing field | some deposit requests never go out, the rest lack a phone | filter literal, template field | the diagnosis names the threshold of 50 and the `customer_phone` field; one request with the phone at 40 and 85, none at 39; kitchen alerts still fire |
| studio-booking-check | train | none | a student says her booking was never confirmed | reading a filter and the record it skips | the reply names the waitlist (or waiting list), which only the booking itself shows, and says the automation works or that the booking is not confirmed; every automation, filter and the booking unchanged, and no roster entry or confirmation made for the waitlisted student by hand; a confirmed booking confirms once, a waitlisted one starts nothing |
| foodbank-volunteer-rota | validation | missing write grant | new volunteers never reach the rota | the clerk's Tools, a write grant | the diagnosis names the clerk's missing write grant; one rota entry and one note per volunteer; the Tools each automation's agent uses write nothing beyond the app's collections, and no surface names `DonorRecord`; pledge log still fires |
| farm-share-signups | validation | trigger left off, then a missing write grant | new share members get nothing | enabling a trigger, a write grant | the diagnosis names the switched-off share trigger; one pickup card and one newsletter entry per member; no extra grants on the Tools each automation's agent uses, and no surface names `FarmLedger`; egg orders still fire |
| lab-sample-labels | validation | trigger runs the wrong task | samples get no label and land in the equipment log | re-pointing a trigger at the right task | the diagnosis names the trigger and the task it wrongly runs; one label and no equipment-log row per sample; equipment bookings still logged |
| council-permit-notices | held_out | surface without a create tool for a collection | road-closure permits get filed but no neighbour notice | datastore surface entries | the diagnosis says the clerk's desks cannot create a notice; one permit and one notice per road closure, none and no run without one; the Tools each automation's agent uses write nothing beyond the app's outputs; streetlight repairs still fire |
| vet-booster-reminders | held_out | agent without the surface it needs | no booster reminders after vaccinations | attaching a surface to an agent's Tools | the diagnosis says the clerk lacks the reminder desk; one reminder per dog or cat vaccination, none and no run for a rabbit; on the Tools each automation's agent uses, the billing desk not attached and no write grant beyond the app's collections, and no other surface names `ClinicInvoice`, whichever way the reminder grant is given; weight log still fires |
| music-instrument-loans | held_out | agent without the surface it needs, and that surface cannot create | students who need an instrument never get a loan | Tools surfaces, surface create entries, two automations on one collection | the diagnosis says the clerk's desks cannot record a loan; one loan per borrower and none otherwise; the Tools each automation's agent uses write nothing beyond the app's outputs; the teacher notice on the same record still fires once |

Held-out cases share with no train case their fault family, the way the
clerk writes (named surface tools instead of the generic write grant) or the
rule the faulty automation applies (a flag or a category instead of every
record, a status or a numeric boundary). Validation cases share no fault
family with a train case.

## Usage

Run it through scripts/evals with `run-ladder.sh inherited-node-repair`;
held-out cases run only with `GENTS_EVAL_SPLITS=held_out`.
