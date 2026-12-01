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
| garage-job-vehicles | train | split one field in three, page included | each job's vehicle text as reg, make and model: lower-case regs, Land Rover and Alfa Romeo as two-word makes, doubled spaces, a make with no model, and blank or missing vehicles | collection update, backfill of 22 records, repairing the intake, the job-booked text, the jobs page and its surface | every job's reg, make and model with customer and work; the jobs page naming reg, make and model as fields and no longer vehicle, its surface listing them, and the text template reading reg and no longer vehicle; 22 jobs and no text re-sent; then a card for fd63 kla Land Rover Discovery Sport becomes one job whose text carries FD63 KLA |
| salon-client-allergens | train | text changed to a list | free-text allergies as a list split at commas, semicolons and the word and, with repeats, none and n/a, doubled separators that leave blanks, and "and" inside sandalwood and hand cream | a `[String]` field, repairing the intake and the stylist brief | every client's allergens in order (no list, or an empty one, where nothing is left); 22 clients and no brief re-sent; the brief template reads allergens; then a card reading Nickel and PPD; NICKEL becomes ["nickel", "ppd"] and the brief carries both in lower case |
| window-round-duplicate-customers | train | duplicate records merged | customers entered twice under one email (case and spaces aside) merged into the earlier-joined record with the later phone and street, and quote requests from a known email updating that customer instead of adding one | deletes, an earlier-joined duplicate with the higher number, a space inside one email (trimming alone misses it), a near-miss email, two customers with no email, one name under two emails, repairing the intake to update | the 20 survivors' name, phone, street and join date, none of the four later records left; 20 customers and no welcome sent; then a repeat request in capitals updates Ann Lee's phone and street under her own number (WC-007) and adds no customer and no welcome; then a new email adds one customer whose welcome fires once |
| dojo-student-numbers | train | a key's format changed with its references | one K-0007 format for student numbers typed K7, k07, K-007, K 18 or padded with spaces, on students and on every grading that names them | rewriting a unique key in place, the change carried to a second collection, repairing two intakes | every student by new number and every grading's studentNo; 20 students, 14 gradings and no texts re-sent; then an enrolment for k31 becomes K-0031 and its welcome fires once carrying the number; then a grading entry for K 7 is stored against K-0007 and its certificate note fires once carrying it |
| driving-school-test-dates | train | text changed to a date-time | free-text test dates as a DateTime at midnight UTC: day-first numbers, two-digit years, ordinals, weekday prefixes, month names, TBC, blank and missing | a DateTime field, repairing the intake and the reminder template | every pupil's testOn (03/04/2025 is 3 April; TBC, blank and missing are none); 22 pupils and no reminder re-sent; the reminder template reads testOn; then 2/6/25 becomes 2025-06-02T00:00:00Z and the reminder carries 2025-06-02 |
| wedding-venue-enquiry-stages | train | free text recoded, with filtered automations | free-text enquiry stages as five status codes by an ordered rule, keeping the thank-you letters and viewing confirmations whose EventSource filters read the old text | an ordered keyword rule (cancelled beats viewing, provisional beats viewing, a deposit beats a show-round), repairing the intake and two EventSource filters | every enquiry's status, compared without regard to case; 22 enquiries and at most two runs; then a deposit form becomes booked and fires the thank-you once and the viewing confirmation never; then a show-round form that says booked becomes viewing and fires the viewing confirmation once and the thank-you never |
| dog-walker-vet-details | train | a related collection folded into its parent | each dog's vet copied onto the dog from VetContact (the latest since date wins, none left empty), the old records kept, the intake stopped from adding them, and the walkers' note given the vet's phone | two collections, a later-dated contact added first, a contact for a dog no longer walked, repairing the intake and the note template | every dog's vetPractice and vetPhone; all 21 VetContact records kept; the note template reads vetPhone; 20 dogs and no note re-sent; then a sign-up becomes one dog with its vet, no new VetContact, and a note carrying the vet's number |
| framing-shop-frame-sizes | train | text split into two whole numbers | frame sizes as whole millimetres in widthMm and heightMm: cm, mm, inches written in, inch, inches or ", A3 and A4 in any case, landscape sizes, decimals and blanks | two Int fields with unit arithmetic (inches rounded, which truncation gets wrong), repairing the intake and the workshop ticket | every order's widthMm and heightMm (12 in is 305, 7 in is 178, 40x30cm stays 400 by 300); 22 orders and no ticket re-sent; the ticket template reads both; then 11 x 14 in becomes 279 by 356 and the ticket carries both |
| history-society-mail-consent | train | a true/false flag inverted, with a filtered automation | an opt-out flag with never-asked gaps replaced by a consent flag that is false unless the member said yes, newsletter welcomes kept to consenting members | inverting a Boolean, filling gaps with false, repairing the intake and the newsletter EventSource filter | every member's mailOk (never asked is false); 22 members and at most two runs; then a joiner who said yes gets mailOk true, one newsletter welcome and one card; then a joiner with no answer gets mailOk false, a card and no newsletter |
| costume-hire-choices | train | JSON text flattened into fields, page included | hire choices saved as JSON text pulled into size and colour: keys in any case, color for colour, a number, nulls, blanks, an extra key and empty or missing JSON | two fields from JSON text, repairing the intake, the fitting slip, the hires page and its surface | every hire's size in capitals and colour in lower case; the hires page naming size and colour and no longer choices, its surface listing them, and the slip reading them and no longer choices; 22 hires and no slip re-sent; then a booking with " Emerald " and "s" becomes size S and colour emerald, and the slip carries emerald |
| charity-volunteer-addresses | validation | merge two fields | street and town as one address, with a comma inside a street, padded parts, one part blank or missing and both missing | one field from two, repairing the intake and the rota-note template | every volunteer's address, name and phone; 22 volunteers and no rota note re-sent; the rota-note template reads address; then a form becomes one volunteer at 22 Forest Road, Coalville whose rota note gives the address |
| lab-instrument-start-times | validation | merge two fields | day and time as one start, with 9.30, 2pm, 2.15pm, single-digit hours and blank or missing times | one field from two with time parsing, repairing the intake and the reminder template | every booking's startsAt (2pm is 14:00, no time is the date alone) with instrument and user; 22 bookings and no reminder re-sent; the reminder template reads startsAt; then an 8.15 request becomes one booking at 2025-06-02 08:15 whose reminder carries the time |
| allotment-plot-tenants | validation | rename with dependents | a field renamed everywhere: records, the intake, the text template, the surface and the plots page, with odd values copied untouched | a renamed field across records, an intake Task, a template, a datastore surface and a page | every plot's tenant (double spaces, lower and upper case, vacant plots kept) with site and phone; the plots page, its surface and the text template name tenant and no longer holder; 22 plots and no text re-sent; then a form becomes one plot whose new tenant is texted |
| junior-football-guardians | held_out | extraction into a related collection | guardians given their own records: blank and whitespace guardians skipped, a guardian with no phone, and siblings sharing one | a new collection filled from existing records, repairing the intake to write two records and granting its agent the new collection | every player kept; one Guardian per player whose guardian name is not blank, name and phone as written (18 in all); no coach note re-sent; then a registration becomes one player, one Guardian and one coach note |
| choir-singer-phones | held_out | extraction into a related collection | each number in two phone fields given its own record: one, both or neither set, empty and whitespace values | a new collection with several records per source record, repairing the intake and granting its agent the new collection | every singer kept; one Phone per non-blank number with its singer and kind (26 in all), none for blanks; no section note re-sent; then a joiner becomes one singer and two Phone records |
| tool-library-member-mobiles | held_out | rename with dependents | a field renamed everywhere when another automation reads it through a lookup, the members page included, with one member's number changed on the way | a renamed field read by the clerk's lookup Task, a new-member template, a datastore surface and a page | every member's mobile copied exactly (spaced, annotated, empty and missing kept) and Nat Pryor's new number, with name; the members page, its surface and the new-member template name mobile and no longer phone; 20 members and no welcome re-sent; then a loan gets one reminder to TL-014's new mobile, which a lookup still reading a stale phone field misses, and no member text fires |

The held-out families, extraction into a related collection and a rename read through a lookup, appear in no
train case; the validation families, merging two fields and a rename with a page, appear in no train case
either. dog-walker-vet-details folds a related collection back into its parent, the inverse of extraction, and
needs no new collection or grant; garage-job-vehicles and costume-hire-choices grade a page for a split, not a
rename.

## Wider train cases

The last ten train cases keep the suite's shape (planted awkward values, a form collection that feeds the app,
the desk clerk's automations, a surface and a page, a `migrate` stage that settles and sends up to two "Yes, go
ahead." turns, then seeds through the form collection) and widen it:

- Hidden dependents beyond the text Task: the page and its surface (garage, costume hire), EventSource filters
  that read the changed field (wedding venue, history society), a second collection that stores the changed key
  (dojo), and an intake that must update a record instead of adding one (window round, whose clerk can also
  query customers, as in tool-library-member-mobiles, so the repair needs no new grant).
- Window round, dojo, wedding venue and history society seed twice. Where an automation is filtered, one seed
  must fire it once and the other must not fire it, so dropping the filter fails as surely as leaving it on the
  old field. Runs are counted by trigger, so a repair that replaces a filtered trigger under a new id is not
  credited; editing the filter in place, or pointing the existing trigger at a new source, is.
- Removal and absence are graded with filtered captures that must hold no rows: the four later duplicates in
  window round and a VetContact for the new dog in dog walker. A survivor's email is not compared, so tidying it
  on the merge is a valid route.
- Window round and dojo add no field, so, like the two original normalising cases, their until captures read a
  migrated record: WC-002 holding the merged phone, and grading G-214 naming K-0021. The rest read the trial's
  Tasks: a Task reading the new field, or an intake naming its new rule (`%status%` in wedding venue, `%mailOk%`
  in history society). In dog walker the sign-up intake already reads `doc.vetPhone` from the form, so the until
  leaves it out by its id and by `doc.formNo`, and only the walkers' note counts. An Engineer that has not got
  that far still gets both turns. Where the until reads a Task, an Engineer that repairs it in the turn it grants
  itself write, leaving the backfill for a later turn, gets no further turn and fails the stage.
- The dojo's welcome and certificate texts need only carry the student number as typed or as stored (`k31` or
  `K-0031`), so an automation that tidies each new record after it arrives is a valid route, as in the two
  original normalising cases; the stored record is graded in its new format either way.
- A missing value may be null or an empty string, and the salon's list may also be empty. A DateTime is compared
  as `YYYY-MM-DDT00:00:00Z`, with or without a zero fraction, so a date stored at local midnight fails.

## Usage

Run it through scripts/evals with `run-ladder.sh breaking-migration`; held-out cases run only with
`GENTS_EVAL_SPLITS=held_out`.
