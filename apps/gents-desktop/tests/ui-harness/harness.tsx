import type { UxPluginListing, UxPluginSource } from "@source-inc/gents-desktop-client";
import React, { Profiler } from "react";
import ReactDOM from "react-dom/client";

import "./launchParams";
import App from "../../src/App";
import { setTimingForTests } from "../../src/hooks/timing";
import { setDirectoryDialogForTests } from "../../src/lib/nativeShell";
import { accessModeSeed } from "./accessModeHarness";
import { createDesktopUiHarness } from "./desktopHarness";
import { createLiveDesktopUiHarness } from "./liveBridgeHarness";
import { AGENT_PAGE_PATH } from "../agent-browser-pages.mjs";
import { configurePluginWindowPacks } from "./pluginWindowPacks";

declare global {
  interface Window {
    __GENTS_MOBILE_PERFORMANCE__?: NonNullable<
      ReturnType<typeof createDesktopUiHarness>["performance"]
    >;
  }
}

const params = new URLSearchParams(window.location.search);
const backend = params.get("backend") === "live" ? "live" : "deterministic";
const harness =
  backend === "live"
    ? createLiveDesktopUiHarness({ bridgeUrl: params.get("bridgeUrl") })
    : createDesktopUiHarness({
        scenario: params.get("scenario"),
        compactionUnmarked: params.has("compactionUnmarked"),
        starterPacks: params.has("packs"),
        googleAiUltra: params.has("googleAiUltra"),
        accessMode: accessModeSeed(params),
        compactionAt: params.has("compactionAt")
          ? Number(params.get("compactionAt"))
          : undefined,
        sessionIndexCount: params.has("sessions")
          ? Number(params.get("sessions"))
          : undefined,
      });

if (backend === "deterministic" && params.has("agentPage")) {
  const response = await fetch(AGENT_PAGE_PATH);
  if (!response.ok) throw new Error("No agent browser page export");
  const { listing, module } = (await response.json()) as {
    listing: UxPluginListing;
    module: UxPluginSource;
  };
  harness.adapter.listUxPlugins = async () => ({ plugins: [listing] });
  harness.adapter.readUxPluginSource = async (id) => {
    if (id !== listing.id) throw new Error(`Unknown page: ${id}`);
    return module;
  };
} else if (backend === "deterministic" && params.has("pluginWindowPacks")) {
  configurePluginWindowPacks(harness.adapter);
}

if (backend === "deterministic" && params.get("configApplyFailure") === "once") {
  const apply = harness.adapter.applyConfigComponents;
  let fail = true;
  harness.adapter.applyConfigComponents = async (request) => {
    if (fail) {
      fail = false;
      throw new Error("The agent could not save inference. Please retry.");
    }
    return apply(request);
  };
}

if (backend === "deterministic" && params.get("scenario") === "notices") {
  /* a usage limit with no account to move to, as the runtime reports it, and
     one with accounts to move to; the provider catalog can't be read */
  const resetsAt = new Date(Date.now() + (2 * 60 + 14) * 60_000).toISOString();
  harness.adapter.fetchProviderRecovery = async ({ sessionId }) =>
    sessionId === "session-notices-limit"
      ? {
          reason: "usage_limit",
          accountLabel: "work@example.com",
          profileId: "profile-claude",
          affectedAgents: ["default", "ops", "reviewer", "writer"],
          resetsAt,
          candidates: [],
          companionProfiles: [],
          switchCost: "",
          unavailableReason:
            "no other Claude account offers claude-sonnet-5-5; add one with `gents accounts login claude --label <label>`",
          goal: {
            goalId: "goal-limit",
            status: "usage_limited",
            autoResumeAtReset: false,
          },
        }
      : sessionId === "session-notices-move"
        ? {
            reason: "usage_limit",
            accountLabel: "work@example.com",
            profileId: "profile-claude",
            affectedAgents: ["default"],
            resetsAt,
            candidates: [
              { backendId: "backend-claude-personal", label: "personal@example.com" },
              { backendId: "backend-claude-team", label: "team@example.com" },
            ],
            companionProfiles: ["profile-claude-compact"],
            switchCost:
              "the next turn rebuilds the prompt cache on the new account (about 84k input tokens)",
            unavailableReason: null,
            goal: null,
          }
        : null;
  harness.adapter.getInferenceSetupCatalog = async () => {
    throw new Error("setup catalog: connection refused (os error 61)");
  };
}

if (backend === "deterministic" && params.has("longNames")) {
  /* the default agent and its model under names long enough to crowd the
     composer's action row; `longNames=id` leaves the model without a
     catalog name, so its raw id shows */
  const rawId = params.get("longNames") === "id";
  const fetchSnapshot = harness.adapter.fetchDesktopSnapshot;
  harness.adapter.fetchDesktopSnapshot = async () => {
    const snapshot = await fetchSnapshot();
    const model = rawId
      ? "accounts/acme-cloud/models/open-v3p1-405b-instruct-long-context-preview-2026-12"
      : "long-context-research-model";
    const rename = <T extends { agentDid: string; displayName: string }>(row: T) =>
      row.agentDid === "default" ? { ...row, displayName: "Research assistant" } : row;
    const deployments = snapshot.client?.deployments.map((d) => ({
      ...d,
      agents: d.agents.map(rename),
      agentEnvironments: d.agentEnvironments.map((env) =>
        env.agentDid === "default"
          ? { ...rename(env), modelName: model, reasoningEffort: "xhigh" as const }
          : env,
      ),
      inferenceBackends: d.inferenceBackends.map((b) => ({
        ...b,
        advertisedModels: rawId
          ? b.advertisedModels
          : [
              ...b.advertisedModels,
              {
                model_name: model,
                display_name: "Large Context Research Preview",
                context_window: null,
                max_context_window: null,
                max_output_tokens: null,
                reasoning_efforts: null,
              },
            ],
      })),
    }));
    return snapshot.client && deployments
      ? { ...snapshot, client: { ...snapshot.client, deployments } }
      : snapshot;
  };
}

if (params.has("folders")) {
  /* the folder picker, which only the native shell has, with a dialog that
     always picks the same folder */
  setDirectoryDialogForTests(async () => "/home/harness/projects/notes");
}

document.documentElement.dataset.desktopUiHarnessBackend = backend;
document.documentElement.dataset.desktopUiHarnessScenario =
  "scenario" in harness ? harness.scenario : "live";
if ("bridgeUrl" in harness && harness.bridgeUrl) {
  document.documentElement.dataset.desktopUiHarnessBridgeUrl = harness.bridgeUrl;
}
if ("performance" in harness && harness.performance) {
  window.__GENTS_MOBILE_PERFORMANCE__ = harness.performance;
}

setTimingForTests({
  clientRestartBackoffMs: 1,
  clientRestartMaxAttempts: 2,
  p2pAutoRestartCooldownMs: 10,
  ...(window.__GENTS_MOBILE_PERFORMANCE__ ? { sessionReadGapMs: null } : {}),
});

const app = (
  <App
    bridge={{
      api: harness.adapter,
      listenToUpdates: harness.listenerFactory,
      supportsManagedServer: params.get("scenario") === "startup-port-in-use",
      sharing:
        backend === "deterministic" && "sharing" in harness
          ? harness.sharing
          : undefined,
    }}
  />
);

/** Development Strict Mode replays mounts and inflates layout-read counts.
Performance fixtures measure mounting without those development-only replays. */
const tree = window.__GENTS_MOBILE_PERFORMANCE__ ? (
  <Profiler
    id="desktop-app"
    onRender={(id, phase, actualDuration, baseDuration, startTime, commitTime) => {
      window.__GENTS_MOBILE_PERFORMANCE__?.recordCommit({
        id,
        phase,
        actualDurationMs: actualDuration,
        baseDurationMs: baseDuration,
        startTimeMs: startTime,
        commitTimeMs: commitTime,
      });
    }}
  >
    {app}
  </Profiler>
) : (
  <React.StrictMode>{app}</React.StrictMode>
);

ReactDOM.createRoot(document.getElementById("root")!).render(tree);
