## Limits of this evidence

- Harness bounces show only that the app's render and scroll code *can* bounce under these conditions. Absence of bounces here does not clear the real app.
- This is Playwright's WebKit, headless, with synthetic wheel input. It is not the app's WKWebView, and its timing differs from the real app on a Mac.
- The confirming test for any positive finding is the same scenario in the real app, run by hand (`test:ui:native:local`). A screen recording of a real bouncing session is the best evidence.
- Inferred, not measured: owner mode beyond follow/not-follow, the held row, exact revealed length outside plain prose, component render counts.
- The emitter (Tauri events) is not modelled; the bursts and pauses are a seeded guess. The "tokens merged by coalescing" count shows how far the cut points were merged away.
- Build column: `dev` is the Vite dev server (React development build). H4 (stalls) is only indicative on dev; see the verdict text.

## Self-checks

- PASS 5-analyser-unit
- PASS 1-control-P1-rm-off
- PASS 1-control-P1-rm-on
- PASS 1-control-P2-rm-off
- PASS 1-control-P2-rm-on
- PASS 1-control-P3-rm-off
- PASS 1-control-P3-rm-on
- PASS 1b-prose-P1-rm-off
- PASS 1b-prose-P1-rm-on
- PASS 1b-prose-P2-rm-off
- PASS 1b-prose-P2-rm-on
- PASS 1b-prose-P3-rm-off
- PASS 1b-prose-P3-rm-on
- PASS 2-seeded-hold-rm-off
- PASS 2-seeded-hold-rm-on
- PASS 3-reduced-motion-off
- PASS 3-reduced-motion-on
- PASS 4-real-read-path
- PASS 6-overhead-P1-rects
- PASS 6-overhead-P1-norects
- PASS 6-overhead-P2-rects
- PASS 6-overhead-P2-norects
- PASS 6-overhead-P3-rects
- PASS 6-overhead-P3-norects


## Summary by cell

| Position | RM | Browser | Build | Runs | Bounces@200 (per run) | Bounces@1,000 | Reversals | Median size (px) | Max size | Frames/bounce | H1 | H3 | H4 | Unexplained | Tokens merged | Input in window | Anchor re-picks |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| P1 | off | webkit | dev | 1 | 0 | 0 | 1 | - | - | - | 0 | 0 | 0 | 0 | 221 | 0 | 2 |
| P1 | on | webkit | dev | 1 | 0 | 0 | 1 | - | - | - | 0 | 0 | 0 | 0 | 221 | 0 | 2 |
| P2 | on | webkit | dev | 1 | 0 | 0 | 0 | - | - | - | 0 | 0 | 0 | 0 | 221 | 0 | 0 |
| P3 | off | webkit | dev | 1 | 0 | 0 | 0 | - | - | - | 0 | 0 | 0 | 0 | 220 | 0 | 0 |

## Contrasts

- H1 P1 anchor bounces with liveShrink (rm off): 0.000
- H2 P2 minus P3 bounces@200 per run (rm off): 0.000
- H3 read-mode owner-write bounces per run (rm off): 0.000
- H4 long-frame rate in bounce windows minus overall, per second (rm off, build dev): 0.000
- H1 P1 anchor bounces with liveShrink (rm on): 0.000
- H2 P2 minus P3 bounces@200 per run (rm on): 0.000
- H3 read-mode owner-write bounces per run (rm on): 0.000
- H4 long-frame rate in bounce windows minus overall, per second (rm on, build dev): 0.000
- control: prose-only bounces@1000 per run (1b, rm on: the gate): 0.000
- finding: prose-only runs with a live-row shrink, rm off (1b): 0 of 0

## Findings recorded by the gate (not failures)

- 1b-prose-P1-rm-off: reveal retraction: the live row shrinks while the reveal retracts a half-typed word
- 1b-prose-P2-rm-off: no retraction in this run
- 1b-prose-P3-rm-off: no retraction in this run
- VACUOUS 1b-prose-P3-rm-off: the live row was in view in 0 frame(s); this pass proves nothing
- VACUOUS 1b-prose-P3-rm-on: the live row was in view in 0 frame(s); this pass proves nothing

## Overhead (self-check 6): long frames with rect reads on vs off

- P1: rects on -, rects off -: a run is missing
- P2: rects on -, rects off -: a run is missing
- P3: rects on -, rects off -: a run is missing

## Verdicts (advisory; the table and logs are the evidence)

- H1 (structure shrinks the anchor): ruled out here (no liveShrink bounces)
- H2 (live row in view matters): not supported (no positive contrast)
- H3 (owner write / browser carry): not testable here: P2/P3 had no bounces to attribute, so no read-mode verdict
- H4 (stalls): dev build only: indicative, no verdict about the release app; contrast 0.000
- H5 (live-to-saved swap): a=0 swap bounces; b (if it happens)=0; c=0

No invalid runs.

For H1 also list every live-row height decrease with its first differing characters: see each run's `liveShrinks` in its analysis file.
