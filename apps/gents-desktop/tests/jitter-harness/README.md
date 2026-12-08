# Session-view jitter harness

Measures how much the desktop session view moves on its own while a reply
streams, settles and rests, so that jitter fixes can be checked with numbers
rather than by eye.

## What it measures

- **Recorder** (`probe.ts`): injected into the page, it records every animation
  frame: row positions, the scroll position and maximum, the app's own scroll
  writes and what the browser read back, and the reply's live length.
- **Analyser** (`analyze.ts`, pure, no browser): turns a recording into counts
  per run, in CSS pixels and in device pixels:
  - whole-list moves that no input or growth explains;
  - content shifts of rows that should stay still;
  - motion while idle;
  - scroll writes the browser did not keep (write read-backs), and repeat writes
    to a foot it already refused;
  - row-height flips and shimmer;
  - the end-of-reply hand-over (does the Thinking line or the reply text drop
    when the live row is replaced by the saved one).
    Checks (a)-(h) and variants a-e are defined at the top of `analyze.ts` and
    `reply-identity.ts`.
- **Noise floors** (`floors.ts`): each group of cells has an idle control (S2:
  nothing streams, no input). Its measured motion is the floor the other cells
  in the group are judged against.
- **Summariser** (`summarize.mjs`): turns a results folder into tables.

Scenarios (cell ids start with them): S1 a streaming reply, S2 the idle control,
S3 wheel scrolling during a stream, S4 typing during a stream, S5 scrolled back
while a reply streams. The cell plan is in `cell-plan.ts`.

## How to run it

The pure parts (analyser, floors, cell plan, summariser, fixtures) run with the
normal unit suite and need no browser:

```sh
cd apps/gents-desktop
npx vitest run tests/jitter-harness
```

The browser runs use Playwright against the dev build. The stream and rest
specs are long measurement runs, not regression tests, so the normal Playwright
suite skips them: they only run when `JITTER_RUN=1` is set, which `run.sh` and
`run-matrix.sh` do for you. From `apps/gents-desktop`:

```sh
bash tests/jitter-harness/run.sh --list               # the cells; starts nothing
bash tests/jitter-harness/run.sh --subset headline    # the headline cells
bash tests/jitter-harness/run.sh --subset all         # the small matrix
bash tests/jitter-harness/run.sh --cells <id,id,...>  # named cells
node tests/jitter-harness/summarize.mjs <results folder>
```

`run.sh` runs its self-checks first (they are listed in its header), then each
group's idle control, then the other cells with that group's floors. Results go
to `test-results/jitter-cells/<stamp>`. `run-matrix.sh` is the older
single-matrix runner (`test-results/jitter-matrix/<stamp>`).

The rest-scenario spec (`tests/playwright/transcript-session-jitter-rest.spec.ts`)
measures the end-of-reply hand-over at rest and can be run on its own with
`JITTER_RUN=1 npx playwright test tests/playwright/transcript-session-jitter-rest.spec.ts`.

### Opt-in exploratory spec

`tests/playwright/transcript-session-jitter.spec.ts` is an exploratory
reproducer. It is skipped unless `JITTER_SPIKE=1` is set.

## Environment variables

| Variable                                                                                                                               | Meaning                                                                                                      |
| -------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------ |
| `JITTER_MATRIX`                                                                                                                        | `small` (default) or `full`                                                                                  |
| `JITTER_SUBSET`                                                                                                                        | `all` (default) or `headline` (set by `run.sh --subset`)                                                     |
| `JITTER_CELLS`                                                                                                                         | comma-separated cell ids (set by `run.sh --cells`)                                                           |
| `JITTER_SEEDS`, `JITTER_REPEATS`                                                                                                       | stream seeds per cell (default 4) and repeats per seed (default 3)                                           |
| `JITTER_ZOOM`, `JITTER_ARM`, `JITTER_SCREEN`, `JITTER_SCREEN_SCALE`, `JITTER_VIEWPORT`, `JITTER_SCENARIO`, `JITTER_RM`, `JITTER_CHUNK` | build one custom cell instead of the plan (`JITTER_ARM` is `dsf` by default; `JITTER_VIEWPORT` is `WxH`)     |
| `JITTER_FOLLOW_FLOOR`, `JITTER_PAIR_NOISE_FLOOR`, `JITTER_FLOOR_SOURCE`                                                                | the noise floors a cell is judged against (set by `run.sh` from the idle control)                            |
| `JITTER_PAIR_SAMPLES`                                                                                                                  | `1` records extra paired samples for variant b                                                               |
| `JITTER_ALLOW_UNFAITHFUL`, `JITTER_UNFAITHFUL_GROUPS`                                                                                  | run cells whose emulation self-check failed; those cells are marked in their output                          |
| `JITTER_BROWSERS`                                                                                                                      | `all` adds the other desktop browsers (`run-matrix.sh`)                                                      |
| `JITTER_OUT`, `JITTER_COMMIT`, `JITTER_BUILD`                                                                                          | results folder, commit recorded in the output, `dev` build                                                   |
| `JITTER_REST_OUT`, `JITTER_REST_RM`                                                                                                    | results folder and reduced motion (`on`) for the rest-scenario spec                                          |
| `JITTER_RUN`                                                                                                                           | `1` runs the stream and rest specs (set by `run.sh` and `run-matrix.sh`); unset, the normal suite skips them |
| `JITTER_SPIKE`                                                                                                                         | `1` runs the exploratory spec                                                                                |
| `JITTER_HEADED`, `JITTER_TURN`                                                                                                         | refused by `run.sh`                                                                                          |

## Zoom emulation, and why the CSS-zoom arm is off

The app's page zoom is native WebKit page zoom. The harness emulates it in
Chromium with a device scale factor equal to the zoom (the `dsf` arm), with a
self-check that the emulation lands writes on the expected device-pixel grid.

There is also a CSS-zoom arm (`documentElement.style.zoom`). It is **not
faithful for this app; the real app uses native page zoom**. It is off by
default: no matrix or subset contains it. It is only built when selected by
name (`JITTER_ARM=css` with `JITTER_ZOOM`), and every such cell carries that
label in its output.

Neither arm reproduces WebKit's rounding of a scroll foot at 125% exactly. That
behaviour was checked in a real WKWebView with native page zoom, which is a
separate local tool and not part of this folder.
