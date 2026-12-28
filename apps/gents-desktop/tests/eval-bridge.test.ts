import { createElement } from "react";
import { fireEvent, screen, waitFor } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, describe, expect, it, vi } from "vitest";
import { bridgeCommand, createDesktopClient } from "@source-inc/gents-desktop-client";
import type {
  BridgeErrorPayload,
  DesktopApiAdapter,
  EvalBatchLaunchBridgeRequest,
  EvalCancelBridgeRequest,
  EvalCatalogResponse,
  EvalCaseDetailResponse,
  EvalLaunchBridgeRequest,
  EvalRunDetailResponse,
  EvalRunWatchEvent,
  EvalTrialDetailResponse,
} from "@source-inc/gents-desktop-client";

import { createDesktopApp } from "@/hooks/desktopApp";
import { renderIn } from "./app-fixture";
import { createUxContext, installUxHost } from "@/ui/contrib/plugin";
import {
  SandboxHost,
  setSandboxTransportFactory,
  type FrameTransport,
} from "@/ui/contrib/sandbox-host";
import type { FrameToHost, HostToFrame } from "@/ui/sandbox/protocol";
import { buildUxHost } from "@/ui/hooks/useUxHost";
import { dockView } from "@/ui/app/dock-scope";
import { getSurface, listSurfaces } from "@/ui/app/surfaces";
import { workspace } from "@/ui/app/workspace";
import {
  MAX_EVAL_TRIAL_FANOUT,
  evalTrialTabId,
  openEvalTrialTab,
  openEvalTrialTabs,
  resetEvalTrialTabs,
} from "@/ui/screens/eval/evalTrialTabs";
import {
  buildStageSteps,
  classifyVerdictOutcome,
  extractLiveVerdicts,
  extractRunMetaForTrial,
  projectEvalTrialTimeline,
} from "@/ui/screens/eval/evalTranscriptAdapter";

const SAMPLE_CATALOG: EvalCatalogResponse = {
  node_did: "did:key:node1",
  definitions: [
    {
      definition_id: "suite_a",
      title: "Suite A",
      comparability_version: 1,
      tags: [],
      host_bash: false,
      case_count: 5,
      held_out_case_count: 2,
      splits: [
        { split: "validation", count: 3 },
        { split: "held_out", count: 2 },
      ],
      execution_class: { kind: "pooled" },
      cases: [],
    },
  ],
  profiles: [
    {
      profile_id: "local_qwen",
      display_name: "Local Qwen",
      backend_id: "b1",
      backend_name: "Local",
      provider_kind: "openai_compatible",
      model_name: "qwen3-32b",
      auth_kind: "none",
      uses_node_oauth: false,
      oauth_accounts_ready: 0,
      enabled: true,
      tags: [],
    },
    {
      profile_id: "claude_sub",
      display_name: "Claude Subscription",
      backend_id: "b2",
      backend_name: "Claude",
      provider_kind: "anthropic",
      model_name: "claude-opus-4-6",
      auth_kind: "node_oauth",
      uses_node_oauth: true,
      oauth_accounts_ready: 2,
      enabled: true,
      tags: [],
    },
  ],
};

function setUserGesture(active: boolean) {
  Object.defineProperty(navigator, "userActivation", {
    configurable: true,
    value: { isActive: active },
  });
}

function makeApp(overrides: Partial<DesktopApiAdapter> = {}) {
  const api = {
    evalCatalog: vi.fn(async () => SAMPLE_CATALOG),
    evalLaunch: vi.fn(async (req: EvalLaunchBridgeRequest) => ({
      run_id: req.payload.run_id ?? "run-1",
      node_did: req.nodeDid,
      definition_id: req.payload.definition_id,
      status: "running" as const,
      planned_slots: 1,
      scope: req.payload.scope,
    })),
    evalLaunchBatch: vi.fn(async (req: EvalBatchLaunchBridgeRequest) => ({
      batch_id: req.payload.batch_id,
      runs: req.payload.runs.map((r, idx) => ({
        run_id: r.run_id ?? `run-${idx + 1}`,
        node_did: req.nodeDid,
        definition_id: r.definition_id,
        status: "running" as const,
        planned_slots: 1,
        scope: r.scope,
      })),
    })),
    evalCancel: vi.fn(async (req: EvalCancelBridgeRequest) => ({
      run_id: req.runId,
      node_did: req.nodeDid,
      cancelled: true,
      was_active: true,
    })),
    evalRunDetail: vi.fn(async () => ({
      run_id: "run-99",
      node_did: "did:key:node1",
      status: "running" as const,
      active: true,
      view: null,
      progress: null,
      error: null,
    })),
    watchEvalRun: vi.fn(async () => () => {}),
    ...overrides,
  } as unknown as DesktopApiAdapter;
  const app = createDesktopApp({ api });
  app.stores.selection.setState({ nodeDid: "did:key:node1" });
  return { app, api };
}

afterEach(() => {
  delete (navigator as { userActivation?: unknown }).userActivation;
  setSandboxTransportFactory(null);
  vi.restoreAllMocks();
  resetEvalTrialTabs();
  workspace.reset();
});

describe("ctx.eval capability, user gesture, validation, and native OAuth confirmation", () => {
  it("withholds ctx.eval unless Page.capabilities includes 'eval'", () => {
    const { app } = makeApp();
    installUxHost(buildUxHost(app, () => ({ name: "plugin", pluginId: "bench" })));

    const withoutCap = createUxContext("bench", {
      listing: "page/bench",
      dataNodeDid: "did:key:node1",
      capabilities: [],
    });
    expect(withoutCap.eval).toBeUndefined();

    const withCap = createUxContext("bench", {
      listing: "page/bench",
      dataNodeDid: "did:key:node1",
      capabilities: ["eval"],
    });
    expect(withCap.eval).toBeDefined();
    expect(withCap.eval?.nodeDid).toBe("did:key:node1");
  });

  it("requires a user gesture for launch, launchBatch, cancel, and trial tabs", async () => {
    const { app, api } = makeApp();
    installUxHost(buildUxHost(app, () => ({ name: "plugin", pluginId: "bench" })));
    const ctx = createUxContext("bench", {
      listing: "page/bench",
      dataNodeDid: "did:key:node1",
      capabilities: ["eval"],
    });

    setUserGesture(false);
    await expect(
      ctx.eval!.launch({
        definition_id: "suite_a",
        split: "validation",
        cells: [{ cell_id: "c1", inference_profile_id: "local_qwen" }],
      }),
    ).rejects.toThrow(/user gesture/i);
    await expect(
      ctx.eval!.launchBatch({
        batch_id: "b1",
        runs: [
          {
            definition_id: "suite_a",
            split: "validation",
            cells: [{ cell_id: "c1", inference_profile_id: "local_qwen" }],
          },
        ],
      }),
    ).rejects.toThrow(/user gesture/i);
    await expect(ctx.eval!.cancel("run-1")).rejects.toThrow(/user gesture/i);
    await expect(
      ctx.eval!.openTrialTab({ runId: "run-1", trialId: "t-1" }),
    ).rejects.toThrow(/user gesture/i);
    await expect(
      ctx.eval!.openTrialTabs([{ runId: "run-1", trialId: "t-1" }]),
    ).rejects.toThrow(/user gesture/i);
    expect(api.evalLaunch).not.toHaveBeenCalled();
    expect(api.evalCancel).not.toHaveBeenCalled();
  });

  it("rejects invalid launch parameters explicitly instead of silently clamping", async () => {
    const { app, api } = makeApp();
    installUxHost(buildUxHost(app, () => ({ name: "plugin", pluginId: "bench" })));
    const ctx = createUxContext("bench", {
      listing: "page/bench",
      dataNodeDid: "did:key:node1",
      capabilities: ["eval"],
    });

    setUserGesture(true);
    await expect(
      ctx.eval!.launch({
        definition_id: "suite_a",
        split: "validation",
        cells: [],
      }),
    ).rejects.toThrow(/non-empty array/i);
    await expect(
      ctx.eval!.launch({
        definition_id: "suite_a",
        split: "validation",
        cells: [{ cell_id: "c1", inference_profile_id: "local_qwen" }],
        trials_per_case: 0,
      }),
    ).rejects.toThrow(/positive integer/i);
    await expect(
      ctx.eval!.launch({
        definition_id: "suite_a",
        split: "validation",
        cells: [{ cell_id: "c1", inference_profile_id: "local_qwen" }],
        trials_per_case: 500, // 3 validation cases * 1 cell * 500 = 1500 > 1024
      }),
    ).rejects.toThrow(/exceed limit/i);
    expect(api.evalLaunch).not.toHaveBeenCalled();
  });

  it("launches non-OAuth profiles without prompting and forces allow_host_bash=false", async () => {
    const confirmSpy = vi.spyOn(window, "confirm").mockReturnValue(true);
    const { app, api } = makeApp();
    installUxHost(buildUxHost(app, () => ({ name: "plugin", pluginId: "bench" })));
    const ctx = createUxContext("bench", {
      listing: "page/bench",
      dataNodeDid: "did:key:node1",
      capabilities: ["eval"],
    });

    setUserGesture(true);
    await ctx.eval!.launch({
      definition_id: "suite_a",
      split: "validation",
      cells: [{ cell_id: "c1", inference_profile_id: "local_qwen" }],
    });

    expect(confirmSpy).not.toHaveBeenCalled();
    expect(api.evalLaunch).toHaveBeenCalledWith(
      expect.objectContaining({
        nodeDid: "did:key:node1",
        pageContext: { ux: "page/bench", userGesture: true, confirmedOauth: false },
        payload: expect.objectContaining({
          node_did: "did:key:node1",
          allow_node_oauth: false,
          allow_host_bash: false,
        }),
      }),
    );
  });

  it("prompts natively with verified page listing, node DID, definition, and planned slots", async () => {
    const confirmSpy = vi.spyOn(window, "confirm").mockReturnValue(false);
    const { app, api } = makeApp();
    installUxHost(buildUxHost(app, () => ({ name: "plugin", pluginId: "bench" })));
    const ctx = createUxContext("bench", {
      listing: "page/bench",
      dataNodeDid: "did:key:node1",
      capabilities: ["eval"],
    });

    setUserGesture(true);
    await expect(
      ctx.eval!.launch({
        definition_id: "suite_a",
        split: "validation",
        cells: [{ cell_id: "c1", inference_profile_id: "claude_sub" }],
        trials_per_case: 2,
      }),
    ).rejects.toThrow(/not confirmed/i);
    expect(confirmSpy).toHaveBeenCalledTimes(1);
    const prompt = confirmSpy.mock.calls[0]?.[0] ?? "";
    expect(prompt).toContain("page/bench");
    expect(prompt).toContain("did:key:node1");
    expect(prompt).toContain("suite_a");
    expect(prompt).toContain("6 planned slots");
    expect(prompt).toContain("Claude Subscription");
    expect(prompt).toContain("anthropic");
    expect(api.evalLaunch).not.toHaveBeenCalled();

    confirmSpy.mockReturnValue(true);
    await ctx.eval!.launch({
      definition_id: "suite_a",
      split: "validation",
      cells: [{ cell_id: "c1", inference_profile_id: "claude_sub" }],
    });
    expect(api.evalLaunch).toHaveBeenCalledWith(
      expect.objectContaining({
        pageContext: { ux: "page/bench", userGesture: true, confirmedOauth: true },
        payload: expect.objectContaining({
          allow_node_oauth: true,
          allow_host_bash: false,
        }),
      }),
    );
  });

  it("rejects openTrialTab from detached standalone plugin windows and checks live Page grant", async () => {
    const { app } = makeApp({
      evalCatalog: vi.fn(async () => {
        throw new Error('this page does not declare the "eval" capability');
      }),
    });
    setUserGesture(true);

    // Detached standalone plugin window (no Dock).
    installUxHost(
      buildUxHost(app, () => ({ name: "plugin", pluginId: "bench" }), "bench"),
    );
    const detachedCtx = createUxContext("bench", {
      listing: "page/bench",
      dataNodeDid: "did:key:node1",
      capabilities: ["eval"],
    });
    await expect(
      detachedCtx.eval!.openTrialTab({ runId: "run-1", trialId: "t-1" }),
    ).rejects.toThrow(/main Desktop window/i);

    // Main window verifies live Page grant before registering a native tab.
    installUxHost(buildUxHost(app, () => ({ name: "plugin", pluginId: "bench" })));
    const mainCtx = createUxContext("bench", {
      listing: "page/bench",
      dataNodeDid: "did:key:node1",
      capabilities: ["eval"],
    });
    await expect(
      mainCtx.eval!.openTrialTab({ runId: "run-1", trialId: "t-1" }),
    ).rejects.toThrow(/eval/i);
  });

  it("enforces caller-bound iframe focus, single-use gesture, and descriptor validation in SandboxHost", async () => {
    const { app } = makeApp();
    installUxHost(buildUxHost(app, () => ({ name: "plugin", pluginId: "bench" })));
    const ctx = createUxContext("bench", {
      listing: "page/bench",
      dataNodeDid: "did:key:node1",
      capabilities: ["eval"],
    });

    const iframe = document.createElement("iframe");
    iframe.tabIndex = 0;
    document.body.appendChild(iframe);
    const anchor = document.createElement("div");
    document.body.appendChild(anchor);
    const replies: Array<{ id: number; ok: boolean; error?: string }> = [];
    let sendFromFrame: ((msg: FrameToHost) => void) | null = null;
    setSandboxTransportFactory((): FrameTransport => ({
      element: iframe,
      post: (msg: HostToFrame) => {
        if (msg.t === "init") {
          queueMicrotask(() =>
            sendFromFrame?.({ t: "loaded", plugin: { id: "bench" } }),
          );
        } else if (msg.t === "activate") {
          queueMicrotask(() => sendFromFrame?.({ t: "registered", ok: true }));
        } else if (msg.t === "reply") {
          replies.push({
            id: msg.id,
            ok: msg.ok,
            error: msg.ok ? undefined : msg.error,
          });
        }
      },
      onMessage: (handler) => {
        sendFromFrame = handler;
      },
      destroy: () => {},
    }));

    const host = new SandboxHost("export default { id: 'bench', register() {} }", {
      key: "page/bench",
      pluginId: "bench",
      listing: "page/bench",
      dataNodeDid: "did:key:node1",
      capabilities: ["eval"],
    });
    await host.activate(ctx);

    const rpcCall = async (
      id: number,
      verb: string,
      args: unknown[],
      gesture?: number,
    ) => {
      sendFromFrame?.({ t: "call", id, verb, args, gesture });
      await vi.waitFor(() => expect(replies.some((r) => r.id === id)).toBe(true));
      return replies.find((r) => r.id === id)!;
    };

    try {
      setUserGesture(true);
      // 1. Parked / unfocused iframe cannot ride on window-wide userActivation.
      const parked = await rpcCall(1, "eval.cancel", ["run-1"], 1);
      expect(parked.ok).toBe(false);
      expect(parked.error).toMatch(/active user gesture inside this page/i);

      // Attach and focus the iframe; now a fresh gesture works ONCE.
      host.attach("bench:page", anchor);
      iframe.focus();
      expect(document.activeElement).toBe(iframe);

      const first = await rpcCall(2, "eval.cancel", ["run-1"], 1);
      expect(first.ok).toBe(true);

      // 2. Reusing the same gesture token for a second mutation is rejected.
      const replayed = await rpcCall(3, "eval.cancel", ["run-1"], 1);
      expect(replayed.ok).toBe(false);
      expect(replayed.error).toMatch(/fresh user gesture/i);

      // 3. Object-valued cellId in openTrialTab is rejected at the sandbox boundary.
      const badDescriptor = await rpcCall(
        4,
        "eval.openTrialTab",
        [{ runId: "run-1", trialId: "t-1", cellId: { evil: true } }],
        2,
      );
      expect(badDescriptor.ok).toBe(false);
      expect(badDescriptor.error).toMatch(/cellId must be a string/i);
    } finally {
      host.dispose();
      iframe.remove();
      anchor.remove();
    }
  });
});

describe("native Desktop eval trial tabs", () => {
  it("shows the bridge rejection and retries the same node and run", async ({
    onTestFinished,
  }) => {
    const request = { nodeDid: "did:key:node1", runId: "run-99" };
    const failure: BridgeErrorPayload = {
      code: "unknown",
      message: "too many active pack observations",
      retryable: false,
      endpoint: null,
    };
    const watch = vi.fn().mockRejectedValueOnce(failure).mockResolvedValue("watch-1");
    mockIPC((command, args) => {
      if (command === bridgeCommand("desktop_eval_run_watch")) return watch(args);
    });
    onTestFinished(clearMocks);
    const { app } = makeApp({ watchEvalRun: createDesktopClient().api.watchEvalRun });
    const id = openEvalTrialTab(
      request.nodeDid,
      { runId: request.runId, trialId: "trial-1" },
      app,
      "app",
    );
    renderIn(
      app,
      createElement(getSurface(id)!.render, { placement: "dock", sessionId: null }),
    );

    expect(
      await screen.findByText(`Live updates unavailable: ${failure.message}`),
    ).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(watch).toHaveBeenCalledTimes(2));
    expect(watch).toHaveBeenLastCalledWith(expect.objectContaining({ request }));
    expect(screen.queryByText(/Live updates unavailable/)).not.toBeInTheDocument();
  });

  it("binds IDs to nodeDid, enforces total 8-tab cap honestly, and keeps inactive tab badges live", async () => {
    let pushEvent: ((event: EvalRunWatchEvent) => void) | undefined;
    const { app, api } = makeApp({
      watchEvalRun: vi.fn(async (_req, listener) => {
        pushEvent = listener;
        return () => {};
      }),
    });

    const trials = Array.from({ length: MAX_EVAL_TRIAL_FANOUT + 2 }, (_, idx) => ({
      runId: "run-99",
      trialId: `trial-${idx + 1}`,
      caseId: `case_${idx + 1}`,
    }));
    const opened = openEvalTrialTabs("did:key:node1", trials, app, "app");
    expect(opened).toHaveLength(MAX_EVAL_TRIAL_FANOUT);

    const dock = workspace.dock("app");
    expect(dock.open).toBe(true);
    expect(dock.active).toBe(evalTrialTabId("did:key:node1", "run-99", "trial-1"));
    expect(dock.tabs).toEqual(opened);

    // One shared run watch serves all 8 fanned-out tabs.
    await vi.waitFor(() => expect(api.watchEvalRun).toHaveBeenCalledTimes(1));

    // Push a live SSE snapshot where trial-2 is running (even though trial-2 is INACTIVE!).
    pushEvent?.({
      kind: "snapshot",
      detail: {
        run_id: "run-99",
        node_did: "did:key:node1",
        status: "running",
        active: true,
        view: null,
        progress: {
          slots: {
            "trial-2": {
              cell_id: "c1",
              case_id: "case_2",
              trial_index: 0,
              attempt: 1,
              stage_id: "s1",
            },
          },
        },
        error: null,
      },
    });
    const inactiveSurface = listSurfaces("dock").find(
      (s) => s.id === evalTrialTabId("did:key:node1", "run-99", "trial-2"),
    );
    expect(inactiveSurface?.badge?.({} as never, null)?.mark).toBe("active");

    const view = dockView(dock, "plugin", listSurfaces("dock"), "dock");
    expect(view.tabs).toHaveLength(MAX_EVAL_TRIAL_FANOUT);
    expect(view.available.some((s) => s.id.startsWith("eval-trial:"))).toBe(false);

    // Opening brand-new tabs at capacity throws cleanly instead of silently opening 0.
    expect(() =>
      openEvalTrialTabs(
        "did:key:node1",
        [{ runId: "run-99", trialId: "trial-over", caseId: "case_over" }],
        app,
        "app",
      ),
    ).toThrow(/cannot open more than 8/i);

    // Re-focusing an already-open tab still works at capacity.
    const refocused = openEvalTrialTabs(
      "did:key:node1",
      [{ runId: "run-99", trialId: "trial-3", caseId: "case_3" }],
      app,
      "app",
    );
    expect(refocused).toEqual([evalTrialTabId("did:key:node1", "run-99", "trial-3")]);

    // Closing a tab unregisters its ephemeral surface.
    const firstId = opened[0]!;
    workspace.closeTab("app", firstId);
    expect(listSurfaces("dock").some((s) => s.id === firstId)).toBe(false);

    // Node-bound and URI-encoded IDs never collide across nodes or colons.
    expect(evalTrialTabId("did:key:n1", "run-1", "t-1")).not.toBe(
      evalTrialTabId("did:key:n2", "run-1", "t-1"),
    );
    expect(evalTrialTabId("did:key:n1", "a:b", "c")).not.toBe(
      evalTrialTabId("did:key:n1", "a", "b:c"),
    );

    // Opening a single tab works once a slot is free.
    const single = openEvalTrialTab(
      "did:key:node1",
      { runId: "run-99", trialId: "trial-single", caseId: "case_single" },
      app,
      "app",
    );
    expect(workspace.dock("app").active).toBe(single);
  });
});

describe("evalTranscriptAdapter projections", () => {
  it("classifies every real OutcomeKind matching gents::eval::outcome::classify", () => {
    expect(classifyVerdictOutcome("passed")).toBe("pass");
    expect(classifyVerdictOutcome("model_acceptance")).toBe("fail");
    expect(classifyVerdictOutcome("deadline")).toBe("fail");
    expect(classifyVerdictOutcome("tool")).toBe("fail");
    expect(classifyVerdictOutcome("runtime")).toBe("fail");
    expect(classifyVerdictOutcome("skipped_prerequisite")).toBe("fail");
    expect(classifyVerdictOutcome("provider", "rejected")).toBe("fail");
    expect(classifyVerdictOutcome("provider", "unavailable")).toBe("not_evidence");
    expect(classifyVerdictOutcome("provider", null)).toBe("unknown");
    expect(classifyVerdictOutcome("infrastructure")).toBe("not_evidence");
    expect(classifyVerdictOutcome("inconclusive")).toBe("unknown");
    expect(classifyVerdictOutcome("grader")).toBe("unknown");
    expect(classifyVerdictOutcome("unknown")).toBe("unknown");
  });

  it("projects completed retained transcripts including Responses reasoning items", () => {
    const trialDetail: EvalTrialDetailResponse = {
      run_id: "run-1",
      trial_id: "t-1",
      cell_id: "cell-a",
      case_id: "case_1",
      trial_index: 0,
      attempt: 1,
      outcome_kind: "passed",
      score_bp: 10000,
      verdicts: [
        {
          verdict_id: "v1",
          stage_id: "s1",
          check: "contains_answer",
          tier: "acceptance",
          weight: 1,
          kind: "passed",
          score_bp: 10000,
          detail: null,
          provider_reason: null,
        },
      ],
      evidence: null,
      transcript: {
        usage: { input_tokens: 100, output_tokens: 50 },
        stages: [
          {
            request_id: "req-1",
            calls: [
              {
                created_at: "2026-12-18T10:00:00Z",
                request: {
                  input: [
                    { role: "user", content: "Find the config file." },
                    {
                      type: "reasoning",
                      summary: [{ type: "summary_text", text: "Need to list files." }],
                    },
                    {
                      type: "function_call",
                      call_id: "call_1",
                      name: "list_files",
                      arguments: '{"path":"."}',
                    },
                    {
                      type: "function_call_output",
                      call_id: "call_1",
                      output: "config.toml",
                    },
                  ],
                },
              },
            ],
            final_output: {
              sequence: 3,
              wire: [{ role: "assistant", content: "Found config.toml." }],
              reasoning: "Done.",
            },
          },
        ],
      },
      transcript_unavailable_reason: null,
      trial_home: "/tmp/trial",
    };

    const items = projectEvalTrialTimeline({
      trialDetail,
      caseDetail: null,
      liveSlot: null,
      isRunning: false,
    });

    expect(items.map((i) => i.kind)).toEqual([
      "userMessage",
      "assistantMessage",
      "toolGroup",
      "assistantMessage",
    ]);
    const reasoningItem = items[1]!;
    if (reasoningItem.kind !== "assistantMessage")
      throw new Error("expected reasoning");
    expect(reasoningItem.reasoning).toBe("Need to list files.");
    const toolGroup = items[2]!;
    if (toolGroup.kind !== "toolGroup") throw new Error("expected toolGroup");
    expect(toolGroup.tools[0]?.toolName).toBe("list_files");
    if (toolGroup.tools[0]?.presentation.kind === "generic") {
      expect(toolGroup.tools[0].presentation.output).toBe("config.toml");
    }
  });

  it("deduplicates verified shared-session prefixes while preserving compacted stages", () => {
    const trialDetail: EvalTrialDetailResponse = {
      run_id: "run-1",
      trial_id: "t-multi",
      cell_id: "cell-a",
      case_id: "case_multi",
      trial_index: 0,
      attempt: 1,
      outcome_kind: "passed",
      score_bp: 10000,
      verdicts: [],
      evidence: null,
      transcript: {
        stages: [
          {
            request_id: "req-1",
            session_id: "sess-shared",
            calls: [
              {
                created_at: "2026-12-18T10:00:00Z",
                request: {
                  messages: [
                    { role: "system", content: "System" },
                    { role: "user", content: "Stage 1 prompt" },
                  ],
                },
              },
            ],
            final_output: {
              wire: [{ role: "assistant", content: "Stage 1 answer" }],
            },
          },
          {
            request_id: "req-2",
            session_id: "sess-shared",
            calls: [
              {
                created_at: "2026-12-18T10:01:00Z",
                request: {
                  messages: [
                    { role: "system", content: "System" },
                    { role: "user", content: "Stage 1 prompt" },
                    { role: "assistant", content: "Stage 1 answer" },
                    { role: "user", content: "Stage 2 prompt" },
                  ],
                },
              },
            ],
            final_output: {
              wire: [{ role: "assistant", content: "Stage 2 answer" }],
            },
          },
        ],
      },
      transcript_unavailable_reason: null,
      trial_home: null,
    };

    const items = projectEvalTrialTimeline({
      trialDetail,
      caseDetail: null,
      liveSlot: null,
      isRunning: false,
    });
    expect(
      items.map((i) =>
        i.kind === "userMessage" || i.kind === "assistantMessage" ? i.content : null,
      ),
    ).toEqual(["Stage 1 prompt", "Stage 1 answer", "Stage 2 prompt", "Stage 2 answer"]);
  });

  it("reads report.run.definition, exact settled slot, live.stages, and GoalEntry counts", () => {
    const runDetail: EvalRunDetailResponse = {
      run_id: "run-2",
      node_did: "did:key:node1",
      status: "running",
      active: true,
      view: {
        report: {
          definition_changed: true,
          run: { definition: { definition_id: "suite_canonical" } },
          cells: [
            {
              cell_id: "cell-a",
              label: "Cell A",
              slots: [
                { case_id: "case_1", trial_index: 0, class: "planned", latest: null },
                {
                  case_id: "case_1",
                  trial_index: 1,
                  class: "fail",
                  score_bp: 0,
                  latest: { trial_id: "t-live" },
                },
              ],
            },
          ],
        },
      },
      progress: {
        slots: {
          "t-live": {
            cell_id: "cell-a",
            case_id: "case_1",
            trial_index: 1,
            attempt: 1,
            stage_id: "stage_2",
            live: {
              elapsed_secs: 12,
              model_turns: 2,
              tool_calls: 3,
              tools: { read_file: { calls: 3, failed: 0 } },
              last_tool: { tool_name: "read_file", state: "completed", result: "ok" },
              stages: {
                stage_1: {
                  terminal_state: "completed",
                  checks: [
                    {
                      check: "schema_ready",
                      kind: "model_acceptance",
                      detail: "missing",
                    },
                  ],
                },
              },
              documents: { orders: 2 },
              captures: {},
              schemas: ["Order"],
            },
            goal: [{ collection: "orders", min: 3 }],
          },
        },
      },
      error: null,
    };
    const caseDetail: EvalCaseDetailResponse = {
      definition_id: "suite_canonical",
      definition_title: "Suite Canonical",
      case_id: "case_1",
      split: "validation",
      reducer: "all_pass",
      execution_class: { kind: "pooled" },
      execution_class_reason: null,
      tags: [],
      definition_fixtures: null,
      case_fixtures: null,
      goal: {},
      stages: [
        {
          stage_id: "stage_1",
          prompt: "Step 1 prompt",
          seed: null,
          expect_fire: false,
          settle: false,
          deadline_secs: null,
          continuation: null,
          review_previous: false,
          checks: [],
          captures: [],
        },
        {
          stage_id: "stage_2",
          prompt: "Step 2 prompt",
          seed: null,
          expect_fire: false,
          settle: false,
          deadline_secs: null,
          continuation: null,
          review_previous: false,
          checks: [],
          captures: [],
        },
      ],
    };

    const meta = extractRunMetaForTrial(runDetail, {
      trialId: "t-live",
      caseId: "case_1",
      cellId: "cell-a",
    });
    expect(meta.definitionId).toBe("suite_canonical");
    expect(meta.definitionChanged).toBe(true);
    // Exact `latest.trial_id` match wins over the earlier `planned` slot!
    expect(meta.slotClass).toBe("fail");
    expect(meta.liveSlot?.stage_id).toBe("stage_2");
    expect(
      extractRunMetaForTrial(runDetail, {
        trialId: "t-l",
        caseId: "case_1",
        cellId: "cell-a",
      }).liveSlot,
    ).toBeNull();

    const liveVerdicts = extractLiveVerdicts(meta.liveSlot);
    expect(liveVerdicts).toHaveLength(1);
    expect(liveVerdicts[0]?.kind).toBe("model_acceptance");

    // Stage 1 failed in live.stages — must show "failed", NEVER assumed "passed"!
    const steps = buildStageSteps(
      caseDetail,
      liveVerdicts,
      meta.liveSlot?.stage_id ?? null,
      true,
      meta.liveSlot?.live?.stages ?? null,
    );
    expect(steps.map((s) => [s.stageId, s.status])).toEqual([
      ["stage_1", "failed"],
      ["stage_2", "running"],
    ]);

    const items = projectEvalTrialTimeline({
      trialDetail: null,
      caseDetail,
      liveSlot: meta.liveSlot,
      isRunning: true,
    });
    const liveItem = items.find((i) => i.kind === "liveAssistant");
    expect(liveItem?.kind === "liveAssistant" ? liveItem.content : "").toContain(
      "- orders: 2/3",
    );
  });
});
