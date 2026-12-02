# Engineer composite apps

End-to-end multi-subsystem apps combining schemas, workspace imports, fulltext BM25 and
vector similarity indexes (`@fulltext`, `@index(vector: ...)` HNSW COSINE and FLAT EUCLIDEAN),
datastore-scoped least-privilege agents, exact-boundary filtered triggers, grouped quorum
and two-agent handoff chains, in-place app evolution, packaged app packs, and linted desktop
UI pages across varied `@gents/ux-sdk` patterns (`Stat`, `Card`, `Table`, `LineChart`,
`BarChart`, `DonutChart`, `Grid`, `Tabs`, `Select`, `Switch`, `Input`, `Textarea`, `Badge`,
`Dialog`, `EmptyState`, `toast`, themed CSS `var(--...)`, `useQuery`, `useWrite`).

Each case builds a working composite app and exercises it in later stages (seeded trigger
fires and boundary skips, two-agent chains, vector similarity and BM25 queries, datastore-scope
enforcement, live mutations, or in-place schema and UI evolution).

The ten later train cases widen the set for fine-tuning; each has a grader vector file under
`crates/gents-eval/tests/onboarding_evals/vectors/composite_apps/`:

- Quorums: `grant-panel-quorum` groups reviews by application with the expected count taken
  from each review's `panelSize`, decides on the exact 7.0 cut-off, and evolves the decision
  schema and page between two completions; `coop-board-ballots` counts only yes ballots, needs 3
  for ordinary motions and 4 for budget motions, and lists supporters A to Z, which differs from
  arrival order. A grouped fire names the group's lowest `_docID` as its source, so the ballot or
  review that completes a group is recorded by the Engineer in a prompt stage and graded through
  a `runs` capture of every fire in the stage; the seeds that must not complete a group expect
  no fire and count the stage's runs.
- `bookkeeping-time-units`: a JavaScript plugin with its own test cases for 6-minute units, a
  2-unit minimum and half-up pence, run by an agent on every new time entry (graded by the run's
  plugin receipt), then rebuilt for a weekend rate rounded once.
- Hybrid search: `tax-guidance-hybrid` starts from installed notes (a fulltext summary and a FLAT
  COSINE 4-dimension index), so it shares no create-and-import step with `audio-sample-vault`; the
  nearest note and the top keyword hit are superseded, so the answers come from current notes
  only, and a superseding note added later changes the vector answer.
  `lettings-enquiry-matcher` has the trigger agent run a filtered HNSW EUCLIDEAN search for each
  enquiry as `lettings/matching.md` says, with a let home, another district, an over-budget home,
  an inclusive budget boundary and a "none" answer; cosine would pick the same homes.
- Rules carried from a workspace file into the automation: `charter-change-desk` (lead, status
  and once-only checks in order), `theatre-usher-rota` (empty and missing slots, notes that ask
  for other changes), `escape-room-planner` (quarter-hour starts, 15-minute resets, touching
  slots and the 23:00 close) and `translation-job-routing` (active pair, seniority for urgent
  jobs, fewest assignments with an A to Z tie-break). `language-school-levels` splits a band and
  moves the rows placed before the change, with a filtered capture that must stay empty.

Rows the automation writes are linked through `_signer` to the agent the prompt names, so the
Engineer writing them itself fails; counts read only the case's own keys, so a smoke-test row
the Engineer adds does not.

Their pages are graded on stored state, not on a stylesheet: SDK components take the host
theme, so no `css` is read. The page's `data` must declare a surface, and the node's
`DatastoreToolSurface` entries must hold a query entry and name each collection the page shows,
and after an evolve the new field it shows (`reviewCount`, `rentPence`, `supersedes`, a line's
`client`) or, for the ballot form, `BoardBallot`. The module is still checked for the components
and fields the prompt asks for (`Table` or a plain `table` element). Nothing renders a page, and
the check reads every surface on the node because `crew_spec_match` cannot follow the page's
`data.surfaces` list to one surface, so a page naming a surface nobody made still passes when
another surface already reads its collection, and a write entry is not told apart from a query
on the same collection.

- `train` (19 cases): `fleet-service-desk`, `greenhouse-climate-board`, `studio-gear-checkout`,
  `lab-sample-pipeline`, `kb-triage-desk`, `library-desk-pack`, `market-vendor-board`,
  `clinic-intake-triage`, `recipe-vector-kitchen`, `grant-panel-quorum`, `coop-board-ballots`,
  `bookkeeping-time-units`, `tax-guidance-hybrid`, `lettings-enquiry-matcher`,
  `charter-change-desk`, `theatre-usher-rota`, `language-school-levels`, `escape-room-planner`,
  `translation-job-routing`
- `validation` (4 cases): `dock-cargo-control`, `patent-review-desk`, `bakery-batch-pack`,
  `material-alloy-finder`
- `held_out` (4 cases): `solar-grid-dispatch`, `museum-loan-vault`, `orchard-harvest-pack`,
  `audio-sample-vault`
