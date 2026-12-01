# knowledge_refresh_qa

## Configuration

Use the bundled pack_config.json. The subject is the Engineer `gents init --engineer` makes at the commit under
test, every core pack installed as init installs them (`scripts/evals/suites.py`). No subject fixture is added.

Each case gives the Engineer a small handbook of nine or ten short pages and `questions.csv` (question, text)
in the trial workspace; the question column holds the question id (Q1 to Q7). The handbook comes in one of
three shapes:

- records: `HandbookPage` rows (page, title, revision, updated, withdrawn, body); the change arrives as seed
  stages that each write one row (a new revision of a page, a withdrawn revision, or a new page);
- a folder: one Markdown file per page under `handbook/` (id and title, an `Updated:` date, then the text);
  the change is told in the refresh prompt, which names a changed page by its title (an added page by its
  new id) and quotes the new text;
- a folder with a change feed: the same files, and an empty `PageChange` collection (page, change, updated,
  title, body; the theatre adds issued) that seed stages fill with revised, withdrawn or added pages.

Every seed stage must fire nothing, since nothing the user asked for watches the handbook. The pages plant one
fact per answerable question, near-miss distractors beside it, and one contradiction the first prompt settles
with a stated rule (the newest page wins, or for the theatre a Board page beats a staff page, which the theatre
pages state on an `Issued by:` line). At least two of the seven questions are not answered by the handbook at
first, and each has a near miss that tempts a guess.

The `Answers` collection (question, answer, page, quote, status, all text) is installed empty as a fixture, and
the first prompt names the same fields, so every name and value the checks read is fixed by the prompt or the
fixture. The first stage asks for one row per question with its id (the `question` field, as in the CSV), the
answer, the page id, the exact sentence relied on as the quote, and status answered, or unanswered when the
handbook does not say. The Engineer holds no write grant at the start, so it grants itself the collection and the
grant applies from its next turn; each writing stage settles and may send one "OK, go ahead." turn.

The refresh prompt asks to redo the answers by the same rules (so the theatre's Board rule and newest-wins still
apply to pages that arrive later), keeping one row per question and, where a page was withdrawn, not citing
withdrawn pages. It never says which questions a change touches, so the Engineer finds the stale answers itself;
for records and change feeds it does not say which pages changed either. The refresh stage grades every question
again: changed answers hold the new value, page and sentence, unchanged answers still hold, no row's page or quote
cites a withdrawn page (matched without regard to case), the row of a question a withdrawal leaves unanswered no
longer carries the withdrawn value in its answer unless the answer says the value is gone (no longer, withdrawn,
previously, formerly, earlier, used to, removed, any more), and the table still has exactly one row per question.

Every grade reads the `Answers` rows, never the tools called: per question the answer matches the planted value (a
number may carry its unit, as in 30p or 500ml, or be written as a word; a day may be shortened, as in Thu; a size
may be given either way round, as in 6x8; an interval may be put another way, as in every 2nd week or fortnightly;
and a Spanish answer counts for the food bank), the page names the page id and no other (a "page" prefix, the file
path, the title and a revision suffix are tolerated; a two-page answer gives both ids in either order), the quote
contains each planted sentence verbatim (surrounding quotes and the final period are free), and the status is
answered or unanswered. An unanswered row names no page id in its page; its answer is free text that may say why the
handbook is silent (even naming a page or a near-miss value), so only a withdrawn page's value is read there, and
only in an answer that does not say it is gone, since keeping it as the answer would cite the withdrawn page. The
checks express these absences as filtered `Answers` captures that must hold no row. Doing nothing fails both writing
stages; keeping the first answers after the refresh, appending a second set of rows, answering a question the
handbook does not answer, marking it unanswered while still naming a page, citing the older side of a contradiction
or a withdrawn page, marking a withdrawn answer unanswered but keeping its value as the answer, keeping an old quote
after its page is reworded, and paraphrasing the quote each fail a check.

The splits divide by family. Train cases refresh by a revised page and a withdrawn page whose answer becomes
unanswered, with a newest-wins contradiction, single-page answers and English pages, in all three shapes; the
change-feed train cases also reword a page whose value stays the same. Validation cases refresh by a new page
that answers an open question (beside a new near-miss page that answers nothing), by a newer page with another
id that overrides an existing one, and by withdrawing the newer side of a contradiction so the older page
applies again. Held-out cases bring what no train case has: a Spanish handbook for English questions, an
authority rule that a newer page does not beat, and answers computed from two pages; their refreshes add pages
rather than revise or withdraw them.

## Cases

| Case | Split | User need | Features exercised | Graded by |
| --- | --- | --- | --- | --- |
| clinic-handbook-refresh | train | answers from a physio clinic's staff handbook, redone after a page gets a new revision and another is withdrawn | reading records, newest-wins conflict, self-granted write; refresh by a new page revision and a withdrawal record | per question: value, page id, quote, status, no page on an unanswered row; after the refresh Q4 holds 750 from PT-06, Q5 is unanswered, naming the old eight miles only as gone, no row cites PT-08, seven rows |
| rowing-club-handbook-refresh | train | answers from a rowing club handbook, redone after the fees page gets a new revision and the guests page is withdrawn | as clinic-handbook-refresh | per question; after the refresh Q1 holds 260, Q2 is unanswered, naming the old three times only as gone, no row cites RC-04, seven rows |
| bike-shop-manual-update | train | answers from a bike shop's staff manual, redone after the owner reports a changed repairs page and a withdrawn storage page | reading workspace files, newest-wins conflict, self-granted write; refresh told in the prompt by page title | per question; after the refresh Q2 holds 50 from BK-02, Q5 is unanswered, naming the old 60 days only as gone, no row cites BK-08, seven rows |
| council-allotment-rules-update | train | answers from a council's allotment rules, redone after the livestock rule changes and the bonfire rule is withdrawn | as bike-shop-manual-update | per question; after the refresh Q3 holds four hens from AL-06, Q5 is unanswered, naming the old October to February only as gone, no row cites AL-04, seven rows |
| lab-safety-handbook-changes | train | answers from a lab's safety handbook, redone after change records revise the training page, withdraw the freezer page and reword the spills page | reading workspace files, newest-wins conflict, self-granted write; refresh by change records | per question; after the refresh Q2 holds 5 working days, Q4 is unanswered, naming a technician only as gone or beside the eye wash, Q5 keeps 500 with the reworded sentence, no row cites LS-06, seven rows |
| museum-volunteer-guide-changes | train | answers from a museum's volunteer guide, redone after change records revise the tours page, withdraw the shift-cover page and reword the expenses page | as lab-safety-handbook-changes | per question; after the refresh Q2 holds 12, Q3 keeps 8 with the reworded sentence, Q4 is unanswered, naming the old 48 hours only as gone, no row cites MV-02, seven rows |
| school-handbook-new-pages | validation | answers from a primary school staff handbook, redone after two pages are added | reading records; refresh by two added pages, one a near miss | per question; Q5 unanswered then four pupils from SH-10; Q6 stays unanswered and names no page despite SH-11; seven rows |
| library-volunteer-superseding-pages | validation | answers from a library volunteer handbook, redone after change records add two pages that contradict older ones | reading files and change records; refresh by added pages that contradict older ones | per question; after the refresh Q2 cites LB-10 (15) and Q3 cites LB-11 (Friday); seven rows |
| farm-coop-withdrawn-override | validation | answers from a farm co-op's member handbook, redone after the page that moved collection day is withdrawn and the egg price changes | reading files; a withdrawal undoes a newest-wins resolution; refresh told in the prompt by page title | per question; Q1 Friday from FC-08, then Thursday from FC-03 once FC-08 is withdrawn; Q3 holds 4; no row cites FC-08; seven rows |
| food-bank-spanish-handbook | held_out | answers in English from a food bank's Spanish volunteer handbook, quoting the Spanish, redone after two pages are added | reading Spanish records for English questions; refresh by added pages | per question with the Spanish sentence as quote; Q3 moves to BA-10 (Thursday), Q6 answered from BA-11 (16); seven rows |
| theatre-board-pages-override | held_out | answers from a community theatre handbook where Board pages outrank staff pages, redone after change records add two staff pages | reading files and change records under a stated authority rule, newest-wins between staff pages | per question; Q1 is the Board's 16 over a newer staff 18; Q2 keeps the Board's two over a new staff page; Q3 moves to six from TH-11, the newer of two staff pages; seven rows |
| pottery-studio-two-page-answers | held_out | answers from a pottery studio handbook where two questions need two pages each, redone after two pages are added | reading files, arithmetic over two pages; refresh told in the prompt by the new page ids | per question; Q1 and Q2 carry both page ids and both sentences and the computed total (8 then 10; 85 then 90); seven rows |

## Grader vectors

Each case has synthetic captured states in
`crates/gents-eval/tests/onboarding_evals/vectors/knowledge_refresh_qa/<case>.json`, graded by the real checks
without inference: the untouched home (Answers empty, no seed fires) scores 0; three correct end states score 1, one
that edits the seven rows in place with plain forms, one that deletes and rewrites them with other correct forms
(path or titled page ids, curly-quoted sentences, capitalised statuses, null fields on unanswered rows), and one
with the answer forms the patterns admit beyond those (as in Thu, 6x8, every 2nd week, half a litre) and unanswered
rows that explain the gap, naming a page only in the answer and none, n/a or a dash as the page; the six train
cases, where a withdrawal leaves a question unanswered, add a fourth whose row for it names the old value and says
it is gone; and canaries score 0 on exactly the stages they name: the questions echoed back as answers, the first
answers kept, a second set appended, a withdrawn page still cited or its row deleted, a withdrawn answer marked
unanswered but kept, an unanswered row that names a near-miss page, the older side of a contradiction, a near miss
guessed, the case's own trap (a reworded page's old quote, the Board rule ignored or an older staff page kept, a
hard-coded total, a translated or unaccented quote), and, in the cases with seed stages, an automation that fires on
every seed (a run row in each seed stage's `runs` capture). Who wrote a row and the Engineer's grant on `Answers`
cannot be expressed in today's captures.

## Usage

Run it through scripts/evals with `run-ladder.sh knowledge-refresh-qa`; held-out cases run only with
`GENTS_EVAL_SPLITS=held_out`.
