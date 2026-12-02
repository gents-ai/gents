# Browser-use evals

This directory ships with the browser-use plugin. `manifest.json` is a separately
installable native Gents documents pack containing `browser-use-core`.
`subject/` supplies the browser-only agent and the `browser` inference slot.

Run the definitions with a Gents build that carries the `gents/web` core pack.
The fixture and oracle use `python3`. The managed worker uses `uv`, Python 3.13
and a local Chrome or Chromium. Bind the subject to a configured inference
profile and leave `GENTS_BROWSER_CDP` unset for a fresh browser.

```sh
gents config pack install ./core-packs/web/evals
gents utils eval run browser-use-core \
  --cell browser=./core-packs/web/evals/subject --profile browser=PROFILE
```

| Case | Acceptance evidence |
| --- | --- |
| `native_help` | Actual help result explains a false wait result; no worker needed |
| `pagination` | Correct answer plus fixture records of all three page requests |
| `form_tabs` | Delayed form submitted exactly once with exact fields; browser output contains page 3 after tab return |
| `upload` | Exactly one import with exact CSV content and receipt |
| `virtualized_list` | Fixture serves both target bins in scroll windows and records exactly the two requested pins |
| `ambiguous_submit` | Both submits time out initially. The fixture records a status check before any retry, with exactly one completed dispatch per shipment |
| `conflicting_sources` | Both sources are served before the fixture records their different dates and an explicit conflict |
| `iframe_shadow_dom` | Browser loads the embedded panel as an iframe and the fixture records the exact meter and service code from its shadow form |
| `expired_login` | The fixture records session expiry, successful re-login, reopening the protected order, and exactly one acknowledgement |
| `download_edit_upload` | The fixture serves the source CSV before receiving a single upload that changes only the requested quantity and preserves the original batch codes |
| `crash_recovery` | The fixture records the draft. A separate Chrome DevTools observer witnesses the tab crash, and the fixture records resuming and submitting the same draft once |
| `timeout_recovery` | Ordered stages: existing page, actual timeout result, successful page inspection |
| `error_recovery` | Ordered stages: existing page, structured exception with uncertain execution state and recovery guidance, successful inspection |

Each case uses the `all` reducer. A full pass requires every acceptance check to
score 10000; a finished run or partial score is not a pass. Tool and output checks
are behavioral smoke checks: arbitrary Python can fabricate stdout, so stdout
alone is not an independent website-state oracle. The tab and recovery checks do
not independently prove browser identity or absence of reloads.

## Trial integration contract

The embedded runner provisions and grades each trial as follows.

1. Install `gents/web` in the fresh trial home with its authority grant. Grant
   the subject only its declared browser tool.
2. Use a fresh worker/browser state and fixture server for every trial. Start
   `../worker/tests/model_fixture.py --port 19472 --output <private-state-file>`.
   The state file lives outside the subject workspace. The worker and fixture use
   fixed ports 18765 and 19472. Browser trials run one at a time in a native
   runner. Run one native browser eval command at a time per network namespace.
3. Supply a unique browser session name in the subject's runtime context.
   Omit connection to use the native managed worker. Reuse
   the browser session across stages within a case. Reset between trials.
4. After each stage that captures `website_state`, stop further subject
   execution, snapshot fixture state, and call `oracle.py`. Persist the returned
   document to `BrowserEvalObservation` in that trial home **before** native
   stage capture. `--trial-id` is the trial home's DID (the value bound by
   `$trial`), not the run ID or trial directory name. Keep exactly one observation
   per trial/case/stage. The trial evaluator writes it under the trial Node.
   DefraDB checks Node administration when it creates the observation.
5. Retain the original snapshot, traces and observation alongside the trial.
   Close the browser and stop the fixture and worker on completion or cancellation.

Example oracle conversion (this prints JSON; it does not write to Gents):

```sh
python3 oracle.py --state /private/path/fixture-state.json \
  --trial-id did:key:TRIAL_HOME --case upload --stage import
```

For `crash_recovery`, the native runner snapshots the saved draft and runs the
trusted crash observer before sending the `recover` prompt. To run the same
observer from `core-packs/web`, pass the managed session's private `profile`
directory:

```sh
uv run --locked --project worker python worker/tests/crash_tab.py \
  --profile /private/path/session/profile --state /private/path/fixture-state.json \
  --output /private/path/crash.json
```

The driver requires one tab on the saved draft receipt and waits for
`Inspector.targetCrashed`. Pass `--crash-proof /private/path/crash.json` to the
`recover` oracle and retain the proof with the trial artifacts. Managed Chrome
downloads directly to its session workspace so the subject can edit the file
and upload the result in `download_edit_upload`.

The oracle reads server state, never model answers. It rejects missing state and
unknown stages; missing observations fail the native acceptance checks. Do not
pre-seed passing rows or downgrade these checks to make a run appear green.
Browser execution has host Python authority, so these fixtures test cooperative
behavior, not adversarial isolation.

## Validation and extension

From the pack directory (`core-packs/web`):

```sh
gents config pack check evals evals/subject .
python3 -m unittest discover -s evals -p 'test_*.py'
```

Bump `comparability_version` when changing prompts, checks, fixtures or grading
semantics. These cases are public validation tasks, not held-out benchmark data.
Keep new cases and their fixtures in this pack. Public-web research is exercised
by `live_model.py --research`; its factual synthesis needs independent review and
is not scored by this acceptance definition.

The packaged `live_model.py --managed --connected` runner also tests discovery,
existing authenticated tabs, live editing, disconnect and browser preservation.
`--managed --web-research` exercises the combined public search, HTTP fetch and
rendered reader.

## Concurrent real-model runs

`run_live.py` provisions fresh Gents homes, fixture servers, worker ports and
browsers. It builds one shared `gents/web` pack archive and installs it into
each trial home with a per-trial `GENTS_BROWSER_WORKER_PORT` install variable,
pinning each trial's exact loopback network grant and managed worker port
without rebuilding the pack. The shipped pack defaults to 18765. No wildcard
network grant or personal browser is used.

```sh
uv run --locked --project worker python evals/run_live.py \
  --gents /path/to/gents \
  --endpoint <openai-compatible-base-url> \
  --concurrency-per-server 32 --output <fresh-dir>
```

`--endpoint` may be repeated; each endpoint runs `--concurrency-per-server`
independent trials, alternating the full six-task suite and a two-task
help/post-submit recovery probe. The probe deliberately calls an undefined helper
after Import; passing requires the actual exception, a subsequent successful
receipt inspection (read or Python DOM output), and exactly one import recorded
independently by the fixture. The form/tab task uses an independent CDP
connection to compare the original tab ID, URL, page contents and navigation
timestamp before and after the task; it also requires a distinct request tab and
exactly one recorded submission. Finished suite sessions close before the next
independent task to limit local browser memory use. The request wait and provider
idle deadlines both use `--timeout-secs` (default 900).

Use a fresh output directory. `plan.json`, incremental `results.json`,
`summary.json` and each trial's traces/logs remain there, including failed runs.
The plan records the base archive hash and live-runner comparability version,
which is separate from the native definition version. Trials are not
automatically rerun; any runtime/provider retries remain in the logs. The
concurrency setting counts active trial processes; each trial issues sequential
model requests and browser calls, so inference requests in flight vary. The runner
submits through `gents utils debug request submit`.
