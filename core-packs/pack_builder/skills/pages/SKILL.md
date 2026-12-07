# Gents Pages (`gents::pages`)

A page is a document on this node: create and edit it with `config` (`help page`) and the desktop shows it immediately and reloads on each change. No file or pack is needed. Its module is one plain ES module with no build step, in a sandboxed frame: it imports only `@gents/ux-sdk`, `react` and `react/jsx-runtime`, writes elements with `jsx` and `jsxs`, and cannot reach the app's DOM or Tailwind CSS. Block props and skeleton: `config help page sdk`.

## Blocks and data

Prefer SDK blocks over custom CSS; use CSS for layout only.

- **Layout**: `Page`, `Grid` (`minWidth: 360` for charts)
- **Data**: `Table` (sortable, scrolls itself), `Stat` (label, value, delta, tone), `Tabs`, `Select`
- **Charts**: `LineChart` (dates placed by time), `BarChart`, `DonutChart`
- **States**: `LoadingState`, `EmptyState`, `ErrorState` (pass `q.error`, `q.refresh`), `LastUpdated` (pass `q.updatedAt`, `q.loading`)

A page runs only the datastore tools its `data` field grants, using the same surfaces as agents. Read with `useQuery(ctx, surface, tool, { args, pages: 'all' })`; rows live at `data.results` and refresh automatically as documents change. Compute totals and derived values from rows rather than storing them twice.

## Theme tokens

Use theme tokens only so light and dark themes both work: `var(--text)`, `var(--text-muted)`, `var(--heading)`, `var(--card)`, `var(--border)`, `var(--primary)`, `var(--destructive)`, `var(--success)`, `var(--warning)`, `var(--chart-1)` through `var(--chart-8)`. Never use hex, `rgb`, or `hsl` colors. Never use `--background` or `--foreground`: they do not exist here and make text disappear.

## Layout

- Put the three or four key metrics at the top, then the actionable detail sorted worst or newest first.
- Lists scroll inside their own region so the page never runs off the bottom.
- Show human-readable names rather than internal IDs; align numbers right; keep one color per meaning; at most one primary action per view.
- Handle loading, empty, and error states on every section and display `LastUpdated`.

## Verification

Run `config` `["page","lint","<id>"]`, then `["ux","preview","page/<id>"]` when this build has a renderer. Preview renders light and dark themes with live node data and reports console errors and data calls. Fix every reported issue and re-run across real data, empty state, and long lists. If preview is unavailable, say so rather than describing how it looks.
