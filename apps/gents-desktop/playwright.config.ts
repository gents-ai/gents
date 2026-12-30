import { defineConfig, devices } from "@playwright/test";
import { readdirSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import { OWN_VIEWPORT } from "./tests/playwright/ownViewport";
import {
  WEBKIT_DESKTOP_SPEC_PATTERN,
  shardIgnorePatternForEnv,
} from "./tests/playwright/shards";

const appDir = dirname(fileURLToPath(import.meta.url));
const viteBin = join(
  dirname(createRequire(import.meta.url).resolve("vite/package.json")),
  "bin/vite.js",
);

function newestMtimeMs(target: string): number {
  const stat = statSync(target);
  if (!stat.isDirectory()) {
    return stat.mtimeMs;
  }
  let newest = stat.mtimeMs;
  for (const entry of readdirSync(target, { withFileTypes: true })) {
    const mtime = newestMtimeMs(join(target, entry.name));
    if (mtime > newest) {
      newest = mtime;
    }
  }
  return newest;
}

function sandboxRuntimeIsCurrent(): boolean {
  if (process.env.DESKTOP_UI_REBUILD_SANDBOX === "1") {
    return false;
  }
  const outputs = [
    join(appDir, "public/ux-sandbox/runtime.js"),
    join(appDir, "public/ux-sandbox/runtime.css"),
  ];
  let oldestOutput = Infinity;
  for (const output of outputs) {
    try {
      const mtime = statSync(output).mtimeMs;
      if (mtime < oldestOutput) {
        oldestOutput = mtime;
      }
    } catch {
      return false;
    }
  }
  const inputs = [
    join(appDir, "vite.sandbox.config.ts"),
    join(appDir, "src/ui/sandbox"),
    join(appDir, "src/ui/sdk"),
  ];
  return inputs.every((input) => newestMtimeMs(input) <= oldestOutput);
}

const port = Number(process.env.DESKTOP_UI_E2E_PORT ?? 1421);
/* CI splits the journeys across runners: "1/6" runs the first weighted spec shard */
const shardIgnore = shardIgnorePatternForEnv(
  join(appDir, "tests/playwright"),
  process.env.DESKTOP_UI_E2E_SHARD,
);
const laptopIgnore =
  /(?:^|[\\/])(?:desktop-first-run|chat-delivery|goal-delivery|active-node|remote-config-readonly)\.spec\.ts$/;
const baseURL = process.env.DESKTOP_UI_E2E_BASE_URL ?? `http://127.0.0.1:${port}`;
const serveCommand = `node ${viteBin} --host 127.0.0.1 --port ${port} --strictPort --clearScreen false --mode browser-test`;
const webServerCommand = sandboxRuntimeIsCurrent()
  ? serveCommand
  : `node ${viteBin} build -c vite.sandbox.config.ts --logLevel warn && ${serveCommand}`;

export default defineConfig({
  testDir: "./tests/playwright",
  outputDir: "./test-results/playwright",
  fullyParallel: true,
  forbidOnly: Boolean(process.env.CI),
  retries: process.env.CI ? 1 : 0,
  /* the journeys are CPU-bound: on a four-core hosted runner two workers
     took 24-26 min against 52 at one, and four workers were no faster */
  workers: process.env.CI ? 2 : undefined,
  reporter: process.env.CI
    ? [["list"], ["html", { outputFolder: "playwright-report", open: "never" }]]
    : "list",
  expect: {
    timeout: 10_000,
  },
  use: {
    baseURL,
    actionTimeout: 10_000,
    navigationTimeout: 30_000,
    screenshot: "only-on-failure",
    trace: process.env.CI ? "on-first-retry" : "retain-on-failure",
    video: process.env.CI ? "on-first-retry" : "retain-on-failure",
  },
  webServer: {
    /* the plugin frames inline a prebuilt runtime; reuse a current build when
       `npm run build` already produced it, otherwise build it before serving */
    command: webServerCommand,
    url: `${baseURL}/tests/ui-harness/harness.html`,
    reuseExistingServer: false,
    timeout: 30_000,
  },
  projects: [
    {
      /* the desktop app draws in WebKit, which has no scroll anchoring and
         handles wheels its own way. Keep webkit-desktop first so its single
         worker runs beside a Chromium worker from t=0 instead of forming a
         single-worker tail at the end of a shard */
      name: "webkit-desktop",
      testMatch: WEBKIT_DESKTOP_SPEC_PATTERN,
      ...(shardIgnore ? { testIgnore: shardIgnore } : {}),
      /* one WebKit page at a time. Playwright's Linux WebKit (WPE) crashes in
         its compositor thread (a segfault in libWPEWebKit, the page closes)
         when two WebKit processes share four cores: turn-changes.spec.ts:180
         alone crashed in 11 of 150 runs that way and 0 of 90 with one. Its
         wheel- and frame-paced journeys also slow past their budget when a
         second WebKit draws beside them. A Chromium worker still runs
         alongside it */
      workers: 1,
      use: {
        ...devices["Desktop Safari"],
        viewport: { width: 1280, height: 900 },
      },
    },
    {
      name: "chromium-desktop",
      ...(shardIgnore ? { testIgnore: shardIgnore } : {}),
      use: {
        ...devices["Desktop Chrome"],
        viewport: { width: 1440, height: 900 },
      },
    },
    {
      name: "chromium-laptop",
      /* a test that sets its own window size is the same test here as on
         chromium-desktop (tests/playwright/ownViewport.ts); pure form/logic
         journeys already run at both desktop and narrow widths */
      grepInvert: new RegExp(OWN_VIEWPORT),
      testIgnore: shardIgnore ? [laptopIgnore, shardIgnore] : laptopIgnore,
      use: {
        ...devices["Desktop Chrome"],
        viewport: { width: 1280, height: 800 },
      },
    },
    {
      name: "chromium-narrow",
      grepInvert: new RegExp(OWN_VIEWPORT),
      ...(shardIgnore ? { testIgnore: shardIgnore } : {}),
      use: {
        ...devices["Desktop Chrome"],
        viewport: { width: 390, height: 844 },
      },
    },
  ],
});
