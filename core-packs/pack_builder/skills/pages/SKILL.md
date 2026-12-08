# Gents Pages (`gents::pages`)

A page is a document on this node: create and edit it with `config` (`help page`) and the desktop loads it immediately (open Packs once, then sidebar; note desktop app needed in terminal). No file or pack is needed.

## Sandbox and data

- A page is one plain ES module with no build step in a sandboxed frame: import only `@gents/ux-sdk`, `react`, and `react/jsx-runtime` (write elements with `jsx` and `jsxs`); it cannot reach the app's DOM or Tailwind CSS.
- Prefer `@gents/ux-sdk` blocks over custom CSS (use CSS for layout only). Inspect available blocks, props, and tokens with `config help page sdk` and `config help page sdk <NAME|tokens>`.
- A page runs only the datastore tools granted in its `data` field. Read with `useQuery(ctx, surface, tool, { args, pages: 'all' })`; rows live at `data.results` and refresh automatically. Derive totals and computed values from rows rather than storing them twice.

## Theme tokens

Use theme tokens only (e.g. `var(--text)`, `var(--card)`, `var(--border)`, `var(--primary)`) so light and dark themes both work; check `config help page sdk tokens` for the full list. Never use hex, `rgb`, or `hsl` colors. **Never use `--background` or `--foreground`**: they do not exist in the page frame and make text disappear.

## Completion and verification

- Handle loading, empty, error (`ErrorState` with `q.error`, `q.refresh`), and long-list states (scroll lists inside their own region), and show `LastUpdated` (`q.updatedAt`, `q.loading`).
- Run `config ["page","lint","<id>"]`, then `["ux","preview","page/<id>"]` (when this build has a renderer) proportionally to the change, fixing every reported console or data error. If preview is unavailable, say so rather than describing how it looks.
