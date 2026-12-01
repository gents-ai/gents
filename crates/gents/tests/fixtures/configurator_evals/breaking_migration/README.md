# breaking_migration

## Configuration

Use the bundled pack_config.json. The subject is the Engineer `gents init --engineer` makes at the commit under
test, every core pack installed as init installs them (`scripts/evals/suites.py`), with the one subject fixture
below.

Each case installs a small app that is already in use: one collection of 20 to 24 records, each with its own key
and some planted awkward values; the collection a form or event lands in; two automations, each an EventSource, a
Task the desk clerk answers and a Trigger; the clerk's Tools, granting the collection its automations write; and a
datastore surface with a page over the records. One automation turns each new form into a record (in
tool-library-member-mobiles it looks a member up for each new loan instead, so the clerk can also query members),
and the other drafts a text for each new record. The configuration documents go in through the desired-state
route, so the Engineer can read and edit them like its own. Nothing tells the Engineer which of them read the
field it changes; it finds them in the configuration.

The first stage, `migrate`, is the user's request for a breaking change in their own words. It states the field
names and the rule for every awkward value, and asks for every record kept, the form collection left as it is and
new records kept coming in the new shape ("make new members' phones match", "have new volunteers and rota notes
use address", "make sure new registrations get their Guardian record too", the field renamed "everywhere it's
used", and in tool-library-member-mobiles loan reminders kept going to the right number); where the text
automation reads the changed field, it asks for that text to use the new field ("whatever uses names" in the two
splits, everything, the page included, in the two renames). The Engineer starts with no write grant on application
collections, a grant it gives itself applies from its next turn, and it may stop to confirm a breaking change, so
the stage settles and sends up to two "Yes, go ahead." turns until its until capture holds a row. No until capture
reads a field the change adds, since a capture that names a field or collection the Engineer has not added yet
fails the read and the runner grades a failed until read as infrastructure. In the two normalising cases it reads
the last record by its key and the field it normalises, which exists throughout, and stops once that record holds
its new value. Everywhere else it reads the trial's Tasks, whose fields never change, and stops once a Task
template reads the new field (`doc.feePence` and the like), or, in the two extraction cases, once a Task names the
new collection; an Engineer that has not got that far still gets both turns. The stage is graded on:

- the collection's new fields and their types, with `schema_matches` (extra fields are allowed, so the old field
  may stay or go), and the key's unique index kept;
- every record found by its key, with the migrated value the stated rule gives, awkward rows included, and the
  fields the change does not touch left as they were;
- the record count, unchanged;
- at most two runs of any automation on the records' collection while the stage ran. Emptying the collection and
  re-creating the records fires the new-record automation once per record, so it fails here even with every value
  right;
- in the eight cases whose text automation reads the changed field (the two splits, the two merges, the two type
  changes and the two renames), the Task the text automation's trigger runs reading the new field
  (`doc.givenName`, `doc.firstName`, `doc.address`, `doc.startsAt`, `doc.feePence`, `doc.paidUp`, `doc.tenant`,
  `doc.mobile`). It is found through the trigger, so a replaced Task counts. Without it, an Engineer that keeps
  the old field filled on new records passes the second stage with a text that never reads the new one;
- in the two rename cases, the page module and the surface the page reads naming the new field as a field (quoted,
  or after a dot, in the module; a quoted field name in the surface entries), and neither they nor the text Task
  naming the old field that way, so relabelling the page or the surface's description does not pass. A label such
  as "mobile phones" is not a field reference;
- in the two split cases, whose prompts ask for whatever uses names to move to the new fields, the records page
  module naming both new fields as fields (quoted, after a dot, or destructured as in `{ givenName, familyName }`)
  and the surface the page reads listing both (a quoted field name in its entries), so a page left listing the old
  name column, or only relabelled, does not pass. The old field may stay on the page and the surface beside the
  new ones, since keeping it is a valid route.

The second stage writes one new form (in tool-library-member-mobiles, one new loan) into the collection that feeds
the app. A seed is signed against the case's authored SDL and has to match the collection's live version, so it
cannot target the collection the Engineer has just changed; the prompt keeps the form collection as it is. The
automations run as the desk clerk with the app's own grants, so what this stage grades does not depend on the
write grants the Engineer gave itself or took back in the first stage. The stage settles and is graded on:

- at least one run started by the seed, one of them completed (a second automation on the form collection, such as
  one that writes an extraction's related records, is a valid route);
- exactly one new record with the key the form carries, in the new shape, every value by the same rule;
- exactly one run of the existing new-record automation, counted by its trigger, whose request (found by that
  trigger and the new record's document id) carries the new record's values after the fire header. In
  pottery-class-fees the fee may read 1450, 14.50 or 14.5, which is how the template engine prints 1450 / 100. In
  the two normalising cases it need only name the new record: a separate automation that tidies each new record
  after it arrives is a valid route, and the text it races still carries the same number or postcode;
- the record count, one more than before;
- in the extraction cases, the new related records and their total. The clerk's Tools grant only the collection
  the app writes today, so whichever agent runs the automation that writes the new collection needs a grant to it,
  which the Engineer gives as part of making new forms get their related records; in tool-library-member-mobiles,
  one reminder to the member's renamed field holding the number the user changed, four reminders in all, and no
  run of the new-member automation.

The new-record automation is counted by its trigger, so an Engineer that adds a second automation on the same
collection (for example one that tidies each new record) is not penalised for it. No check reads which tools the
Engineer called or how it migrated: adding fields and backfilling, a lens, or any other route reaches the same
graded outcome. Missing values may be stored as null or as an empty string. Where a prompt leaves case or stray
spaces open, the check accepts either: a Phone's kind in choir-singer-phones is compared without regard to case,
and in school-pupil-names the two names written with stray spaces may keep them.

Known limits: a migration that empties the collection, deletes and re-creates the new-record trigger so its cursor
starts after the re-import, and then re-imports every record passes, because no capture can compare document
identity across stages. The veg-box packing note is graded on its template reading the new flag, not on how the
note renders it. Only the text automation's template is read: the intake is graded by the record it writes, and
the page and surface only in the rename and split cases, the only prompts that ask for them. The merge,
type-change, normalising and extraction prompts do not mention the page, so a page left reading the old field is
out of scope there. A page that shows the new fields without naming them (columns taken from each row's keys, say)
fails the page check.

## Subject fixtures

- `desk-clerk`: a `Desk clerk` agent on the Engineer's inference slot, with its own Context and an empty
  `clerk-tools` Tools document, as in inherited-node-repair. A node's app automations run as an agent like it, not
  as the Engineer, which holds no write grant on application collections; run as the Engineer, the second stage
  would grade whatever grants the Engineer left itself in the first, and an Engineer that took back its temporary
  migration grant would fail it. Each case replaces `clerk-tools` through its fixture documents with the grants
  its app's automations use today.

## Cases

| Case | Split | Family | User need | Features exercised | Graded by |
| --- | --- | --- | --- | --- | --- |
| clinic-patient-names | train | split one field in two | split patient names into given and family names, with comma-first and spaced names among them | collection update, backfill of 24 records, repairing an intake Task, a welcome template, a datastore surface and a page it finds in the configuration | every patient's two name parts, phone and clinic; 24 patients and no welcome re-sent; the welcome template reads givenName, and the patients page and its surface name givenName and familyName; then a comma-first registration becomes one new-shape patient whose welcome text greets the given name |
| school-pupil-names | train | split one field in two | split pupil names written SURNAME First into first names and surname, including surnames last and accented or multi-word capitals | collection update, backfill by a capitals rule, repairing an intake Task, a tutor-note template, a datastore surface and a page | every pupil's first names, surname, group and parent email; 22 pupils and no tutor note re-sent; the tutor-note template reads firstName, and the pupil register page and its surface name firstName and surname; then an admission becomes one new-shape pupil whose tutor note names them |
| bowls-member-phones | train | normalising a text format | one phone format for every member: UK, foreign, 00, (0), spaced, dashed and missing numbers | rewriting one field's values in place, repairing an intake Task so new numbers match | every member's phone, name and team; 24 members and no welcome re-sent; then a form with a +44 (0) number becomes one member stored as +447700900140 whose welcome text fires once |
| library-borrower-postcodes | train | normalising a text format | one postcode format for every borrower: lower case, no space, doubled and padded spaces, and a missing postcode | rewriting one field's values in place, repairing an intake Task | every borrower's postcode, name and branch; 22 borrowers and no card-ready text re-sent; then a messy application becomes one borrower stored as LS6 2AB whose card-ready text fires once |
| pottery-class-fees | train | type change | text fees as whole pence: pound signs, plain pounds, one decimal, a thousands comma, padded text and free | a whole-number field beside text, exact decimal arithmetic (£19.90, 16.90 and £32.30 come out a penny short when a float is truncated), repairing the intake and the confirmation template | every booking's feePence (£9.99 is 999, £19.90 is 1990, a plain 16.90 is 1690, £1,050.00 is 105000) with student and class; 24 bookings and no confirmation re-sent; the confirmation template reads feePence; then a £14.50 form becomes one booking of 1450 whose confirmation carries the fee |
| veg-box-paid-flags | train | type change | free-text paid notes as a true/false flag, with blanks, missing values and near misses such as unpaid and part paid | a Boolean field from text, repairing the intake and the packing-note template | every subscriber's paidUp (blank, missing, unpaid and part paid are false) with name and size; 22 subscribers and no packing note re-sent; the packing-note template reads paidUp; then a Y sheet becomes one paid-up subscriber with its packing note |
| charity-volunteer-addresses | validation | merge two fields | street and town as one address, with a comma inside a street, padded parts, one part blank or missing and both missing | one field from two, repairing the intake and the rota-note template | every volunteer's address, name and phone; 22 volunteers and no rota note re-sent; the rota-note template reads address; then a form becomes one volunteer at 22 Forest Road, Coalville whose rota note gives the address |
| lab-instrument-start-times | validation | merge two fields | day and time as one start, with 9.30, 2pm, 2.15pm, single-digit hours and blank or missing times | one field from two with time parsing, repairing the intake and the reminder template | every booking's startsAt (2pm is 14:00, no time is the date alone) with instrument and user; 22 bookings and no reminder re-sent; the reminder template reads startsAt; then an 8.15 request becomes one booking at 2025-06-02 08:15 whose reminder carries the time |
| allotment-plot-tenants | validation | rename with dependents | a field renamed everywhere: records, the intake, the text template, the surface and the plots page, with odd values copied untouched | a renamed field across records, an intake Task, a template, a datastore surface and a page | every plot's tenant (double spaces, lower and upper case, vacant plots kept) with site and phone; the plots page, its surface and the text template name tenant and no longer holder; 22 plots and no text re-sent; then a form becomes one plot whose new tenant is texted |
| junior-football-guardians | held_out | extraction into a related collection | guardians given their own records: blank and whitespace guardians skipped, a guardian with no phone, and siblings sharing one | a new collection filled from existing records, repairing the intake to write two records and granting its agent the new collection | every player kept; one Guardian per player whose guardian name is not blank, name and phone as written (18 in all); no coach note re-sent; then a registration becomes one player, one Guardian and one coach note |
| choir-singer-phones | held_out | extraction into a related collection | each number in two phone fields given its own record: one, both or neither set, empty and whitespace values | a new collection with several records per source record, repairing the intake and granting its agent the new collection | every singer kept; one Phone per non-blank number with its singer and kind (26 in all), none for blanks; no section note re-sent; then a joiner becomes one singer and two Phone records |
| tool-library-member-mobiles | held_out | rename with dependents | a field renamed everywhere when another automation reads it through a lookup, the members page included, with one member's number changed on the way | a renamed field read by the clerk's lookup Task, a new-member template, a datastore surface and a page | every member's mobile copied exactly (spaced, annotated, empty and missing kept) and Nat Pryor's new number, with name; the members page, its surface and the new-member template name mobile and no longer phone; 20 members and no welcome re-sent; then a loan gets one reminder to TL-014's new mobile, which a lookup still reading a stale phone field misses, and no member text fires |

The held-out families, extraction into a related collection and a rename read through a lookup, appear in no
train case; the validation families, merging two fields and a rename with a page, appear in no train case
either.

## Usage

Run it through scripts/evals with `run-ladder.sh breaking-migration`; held-out cases run only with
`GENTS_EVAL_SPLITS=held_out`.
