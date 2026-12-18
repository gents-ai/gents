import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  DesktopApiAdapter,
  EvalBatchLaunchBridgeRequest,
  EvalCancelBridgeRequest,
  EvalCatalogResponse,
  EvalCaseDetailResponse,
  EvalLaunchBridgeRequest,
  EvalRunDetailResponse,
  EvalTrialDetailResponse,
} from "@source-inc/gents-desktop-client";

import { createDesktopApp } from "../src/hooks/desktopApp";
import { createUxContext, installUxHost } from "@/contrib/plugin";
import { buildUxHost } from "@/hooks/useUxHost";
import { dockView } from "@/app/dock-scope";
import { listSurfaces } from "@/app/surfaces";
import { workspace } from "@/app/workspace";
import {
  MAX_EVAL_TRIAL_FANOUT,
  evalTrialTabId,
  openEvalTrialTab,
  openEvalTrialTabs,
  resetEvalTrialTabs,
} from "@/screens/eval/evalTrialTabs";
import {
  buildStageSteps,
  extractRunMetaForTrial,
  projectEvalTrialTimeline,
} from "@/screens/eval/evalTranscriptAdapter";

const SAMPLE_CATALOG: EvalCatalogResponse = {
  node_did: "did:key:node1",
  definitions: [],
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
    ...overrides,
  } as unknown as DesktopApiAdapter;
  const app = createDesktopApp({ api });
  app.stores.selection.setState({ nodeDid: "did:key:node1" });
  return { app, api };
}

afterEach(() => {
  delete (navigator as { userActivation?: unknown }).userActivation;
  vi.restoreAllMocks();
  resetEvalTrialTabs();
  workspace.reset();
});

describe("ctx.eval capability, user gesture, and native OAuth confirmation", () => {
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

  it("requires a user gesture for launch, launchBatch, and cancel", async () => {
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

  it("clamps launch magnitude bounds and always targets the host node", async () => {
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
      trials_per_case: 999,
      concurrency: 999,
    });
    expect(api.evalLaunch).toHaveBeenCalledWith(
      expect.objectContaining({
        nodeDid: "did:key:node1",
        payload: expect.objectContaining({
          node_did: "did:key:node1",
          trials_per_case: 20,
          concurrency: 16,
          allow_node_oauth: false,
          allow_host_bash: false,
        }),
      }),
    );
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
          allow_node_oauth: false,
          allow_host_bash: false,
        }),
      }),
    );
  });

  it("prompts natively before spending node_oauth and blocks when declined", async () => {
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
      }),
    ).rejects.toThrow(/not confirmed/i);
    expect(confirmSpy).toHaveBeenCalledTimes(1);
    expect(confirmSpy.mock.calls[0]?.[0]).toContain("Claude Subscription");
    expect(confirmSpy.mock.calls[0]?.[0]).toContain("anthropic");
    expect(confirmSpy.mock.calls[0]?.[0]).toContain("1 cell");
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
});

describe("native Desktop eval trial tabs", () => {
  it("opens ephemeral tabs, caps fan-out, hides from panel picker, and cleans up on close", () => {
    const trials = Array.from({ length: MAX_EVAL_TRIAL_FANOUT + 3 }, (_, idx) => ({
      runId: "run-99",
      trialId: `trial-${idx + 1}`,
      caseId: `case_${idx + 1}`,
    }));
    const opened = openEvalTrialTabs("did:key:node1", trials, "app");
    expect(opened).toHaveLength(MAX_EVAL_TRIAL_FANOUT);

    const dock = workspace.dock("app");
    expect(dock.open).toBe(true);
    expect(dock.active).toBe(evalTrialTabId("run-99", "trial-1"));
    expect(dock.tabs).toEqual(opened);

    const view = dockView(dock, "plugin", listSurfaces("dock"), "dock");
    expect(view.tabs).toHaveLength(MAX_EVAL_TRIAL_FANOUT);
    expect(view.available.some((s) => s.id.startsWith("eval-trial:"))).toBe(false);

    // Opening another tab while already at the total cap is rejected.
    expect(() =>
      openEvalTrialTab(
        "did:key:node1",
        { runId: "run-99", trialId: "trial-over-cap", caseId: "case_over" },
        "app",
      ),
    ).toThrow(/cannot open more than 8/i);

    // Closing a tab unregisters its ephemeral surface.
    const firstId = opened[0]!;
    workspace.closeTab("app", firstId);
    expect(listSurfaces("dock").some((s) => s.id === firstId)).toBe(false);

    // Opening a single tab works now that a slot is free, and ignores untrusted title.
    const single = openEvalTrialTab(
      "did:key:node1",
      {
        runId: "run-99",
        trialId: "trial-single",
        caseId: "case_single",
        title: "Spoofed System Alert",
      },
      "app",
    );
    expect(workspace.dock("app").active).toBe(single);
    const surface = listSurfaces("dock").find((s) => s.id === single);
    expect(surface?.title).not.toContain("Spoofed");
    expect(surface?.title).toContain("case_single");

    // Colon-containing IDs do not collide.
    expect(evalTrialTabId("a:b", "c")).not.toBe(evalTrialTabId("a", "b:c"));
  });
});

describe("evalTranscriptAdapter projections", () => {
  it("projects completed retained transcripts with user, reasoning, tool calls, and assistant turns", () => {
    const trialDetail: EvalTrialDetailResponse = {
      run_id: "run-1",
      trial_id: "t-1",
      cell_id: "cell-a",
      case_id: "case_1",
      trial_index: 0,
      attempt: 1,
      outcome_kind: "pass",
      score_bp: 10000,
      verdicts: [
        {
          verdict_id: "v1",
          stage_id: "s1",
          check: "contains_answer",
          tier: "acceptance",
          weight: 1,
          kind: "pass",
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
                  messages: [
                    { role: "system", content: "You are helpful." },
                    { role: "user", content: "Find the config file." },
                    {
                      role: "assistant",
                      content: [
                        { type: "thinking", thinking: "Let me list files." },
                        {
                          type: "tool_use",
                          id: "call_1",
                          name: "list_files",
                          input: { path: "." },
                        },
                      ],
                    },
                    {
                      role: "user",
                      content: [
                        {
                          type: "tool_result",
                          tool_use_id: "call_1",
                          content: "config.toml",
                        },
                      ],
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
    const toolGroup = items[2]!;
    if (toolGroup.kind !== "toolGroup") throw new Error("expected toolGroup");
    expect(toolGroup.tools[0]?.toolName).toBe("list_files");
    expect(toolGroup.tools[0]?.presentation.kind).toBe("generic");
    if (toolGroup.tools[0]?.presentation.kind === "generic") {
      expect(toolGroup.tools[0].presentation.output).toBe("config.toml");
    }
    const finalMsg = items[3]!;
    if (finalMsg.kind !== "assistantMessage")
      throw new Error("expected assistantMessage");
    expect(finalMsg.content).toBe("Found config.toml.");
    expect(finalMsg.reasoning).toBe("Done.");
  });

  it("deduplicates conversation history across multi-stage shared sessions", () => {
    const trialDetail: EvalTrialDetailResponse = {
      run_id: "run-1",
      trial_id: "t-multi",
      cell_id: "cell-a",
      case_id: "case_multi",
      trial_index: 0,
      attempt: 1,
      outcome_kind: "pass",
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

    expect(items.map((i) => i.kind)).toEqual([
      "userMessage",
      "assistantMessage",
      "userMessage",
      "assistantMessage",
    ]);
    const contents = items.map((i) =>
      i.kind === "userMessage" || i.kind === "assistantMessage" ? i.content : null,
    );
    expect(contents).toEqual([
      "Stage 1 prompt",
      "Stage 1 answer",
      "Stage 2 prompt",
      "Stage 2 answer",
    ]);
  });

  it("extracts live SSE progress by exact trial_id and projects running stage steps", () => {
    const runDetail: EvalRunDetailResponse = {
      run_id: "run-2",
      node_did: "did:key:node1",
      status: "running",
      active: true,
      view: { report: { definition_id: "suite_x", cells: [] } },
      progress: {
        slots: {
          "t-live": {
            cell_id: "cell-a",
            case_id: "case_1",
            trial_index: 0,
            attempt: 1,
            stage_id: "stage_2",
            live: {
              elapsed_secs: 12,
              model_turns: 2,
              tool_calls: 3,
              tools: { read_file: { calls: 3, failed: 0 } },
              last_tool: { tool_name: "read_file", state: "completed", result: "ok" },
            },
          },
          "t-live-2": {
            cell_id: "cell-a",
            case_id: "case_1",
            trial_index: 1,
            attempt: 1,
            stage_id: "stage_1",
            live: {
              elapsed_secs: 2,
              model_turns: 1,
              tool_calls: 0,
              tools: {},
              last_tool: null,
            },
          },
        },
      },
      error: null,
    };
    const caseDetail: EvalCaseDetailResponse = {
      definition_id: "suite_x",
      definition_title: "Suite X",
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
    expect(meta.definitionId).toBe("suite_x");
    expect(meta.liveSlot?.stage_id).toBe("stage_2");
    expect(
      extractRunMetaForTrial(runDetail, {
        trialId: "t-l",
        caseId: "case_1",
        cellId: "cell-a",
      }).liveSlot,
    ).toBeNull();

    const steps = buildStageSteps(
      caseDetail,
      [],
      meta.liveSlot?.stage_id ?? null,
      true,
    );
    expect(steps.map((s) => [s.stageId, s.status])).toEqual([
      ["stage_1", "passed"],
      ["stage_2", "running"],
    ]);

    const items = projectEvalTrialTimeline({
      trialDetail: null,
      caseDetail,
      liveSlot: meta.liveSlot,
      isRunning: true,
    });
    expect(items.map((i) => i.kind)).toEqual([
      "userMessage",
      "userMessage",
      "toolGroup",
      "liveAssistant",
    ]);
  });
});
