import assert from "node:assert/strict";
import {
  capturedContextLabel,
  createDesktopClient,
  hasSavedRemote,
  mergeSessionTipSnapshot,
  projectFirstRunPhase,
} from "@source-inc/gents-desktop-client";
import { createMemoryTransport } from "@source-inc/gents-desktop-client/testing";
import { readFileSync, statSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const modules = [
  "@source-inc/gents-desktop-client",
  "@source-inc/gents-desktop-client/testing",
  "@source-inc/gents-desktop-ui",
  "@source-inc/gents-desktop-chat",
  "@source-inc/gents-desktop-fleet",
  "@source-inc/gents-desktop-fleet/local-runtime",
  "@source-inc/gents-desktop-operations",
];

for (const moduleName of modules) {
  await import(moduleName);
}

const route = { sessionId: "shared", nodeDid: "remote", requestId: "request" };
const capture = {
  kind: "selection",
  source: "editor",
  uri: "vscode-remote://ssh-remote+host/work/src/a%20b.ts",
  range: { start: { line: 2, character: 0 }, end: { line: 3, character: 4 } },
  content: "unsaved",
  unsaved: true,
  version: 2,
};
const transport = createMemoryTransport({
  handlers: {
    desktop_client_start: () => ({
      bootstrap: {
        initConfigStatus: "absent",
        savedRuntimes: [{ nodeDid: route.nodeDid, local: false }],
      },
      client: null,
    }),
    desktop_session_snapshot: (args) => {
      assert.deepEqual(args, route);
      return {
        sessionId: route.sessionId,
        nodeDid: route.nodeDid,
        timelineItems: [
          {
            kind: "userMessage",
            itemKey: "message",
            sequence: 1,
            reconstruction: { state: "ready" },
            capturedContext: [capture],
          },
        ],
        timelinePage: {
          hasOlder: false,
          hasNewer: false,
          pageItems: 1,
          oldestItemKey: "message",
        },
      };
    },
  },
});
const client = createDesktopClient(transport);
const startup = await client.clientStart();
assert.equal(
  projectFirstRunPhase(
    "unknown",
    true,
    startup.bootstrap.initConfigStatus,
    true,
    false,
    false,
    hasSavedRemote(startup),
  ),
  "done",
);
const tip = await client.sessionSnapshot(route);
const held = {
  ...tip,
  timelineItems: tip.timelineItems.map((row) => ({
    ...row,
    capturedContext: [],
  })),
};
const [input] = mergeSessionTipSnapshot(held, tip).timelineItems;
assert.deepEqual(input.capturedContext, [capture]);
assert.equal(capturedContextLabel(input.capturedContext[0]), "a b.ts:3-4");

const styles = [
  "@source-inc/gents-desktop-tokens/semantic.css",
  "@source-inc/gents-desktop-ui/styles.css",
  "@source-inc/gents-desktop-chat/styles.css",
  "@source-inc/gents-desktop-fleet/styles.css",
  "@source-inc/gents-desktop-fleet/local-runtime.css",
  "@source-inc/gents-desktop-operations/styles.css",
];

const checkedCss = new Set();

function verifyCssFile(path) {
  const absolute = resolve(path);
  if (checkedCss.has(absolute)) return;
  checkedCss.add(absolute);

  const stat = statSync(absolute);
  if (!stat.isFile()) {
    throw new Error(`CSS export is not a file: ${absolute}`);
  }

  const source = readFileSync(absolute, "utf8");
  for (const match of source.matchAll(
    /@import\s+(?:url\(\s*)?["']([^"']+)["']\s*\)?/g,
  )) {
    const imported = match[1];
    if (
      imported.startsWith("http:") ||
      imported.startsWith("https:") ||
      imported.startsWith("data:")
    ) {
      continue;
    }
    verifyCssFile(resolve(dirname(absolute), imported));
  }
}

for (const style of styles) {
  const resolved = import.meta.resolve(style);
  if (!resolved.startsWith("file:")) {
    throw new Error(`Expected local CSS export for ${style}, got ${resolved}`);
  }
  verifyCssFile(fileURLToPath(resolved));
}

console.log(
  `Executed ${modules.length} package entrypoints and verified ${checkedCss.size} CSS files.`,
);
