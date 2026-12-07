import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, within } from "@testing-library/react";

import { BackendHealthPanel } from "@source-inc/gents-desktop-operations";
import { deriveDisplayState, STATE_LABEL } from "@source-inc/gents-desktop-operations";
import type {
  BackendDisplayState,
  BackendHealth,
  DesktopApiAdapter,
  InferenceCallSummary,
} from "@source-inc/gents-desktop-client";

type WitnessCase = {
  name: string;
  enabled: boolean;
  probeStatus: string;
  expectedDisplayState: BackendDisplayState;
  expectedAvailable: boolean;
};

const LEAN_WITNESSES: WitnessCase[] = [
  {
    name: "enabled_healthy_backend_is_available_from_observed_document",
    enabled: true,
    probeStatus: "healthy",
    expectedDisplayState: "available",
    expectedAvailable: true,
  },
  {
    name: "disabled_healthy_backend_is_unavailable_from_observed_document",
    enabled: false,
    probeStatus: "healthy",
    expectedDisplayState: "disabled",
    expectedAvailable: false,
  },
  {
    name: "enabled_unhealthy_backend_is_unavailable_from_observed_document",
    enabled: true,
    probeStatus: "unhealthy",
    expectedDisplayState: "unhealthy",
    expectedAvailable: false,
  },
  {
    name: "enabled_unknown_backend_is_unavailable_from_observed_document",
    enabled: true,
    probeStatus: "unknown",
    expectedDisplayState: "unknown",
    expectedAvailable: false,
  },
  {
    name: "enabled_stale_backend_is_unavailable_from_observed_document",
    enabled: true,
    probeStatus: "stale",
    expectedDisplayState: "stale",
    expectedAvailable: false,
  },
  {
    name: "enabled_rate_limited_backend_is_unavailable_from_observed_document",
    enabled: true,
    probeStatus: "rate_limited",
    expectedDisplayState: "rate-limited",
    expectedAvailable: false,
  },
  {
    name: "enabled_circuit_open_backend_is_unavailable_from_observed_document",
    enabled: true,
    probeStatus: "circuit_open",
    expectedDisplayState: "circuit-open",
    expectedAvailable: false,
  },
];

function makeBackend(witness: WitnessCase): BackendHealth {
  return {
    backendId: `id-${witness.expectedDisplayState}`,
    name: `${witness.expectedDisplayState} fixture`,
    providerKind: "OpenAiCompatible",
    endpoint: `https://example.test/${witness.expectedDisplayState}/v1`,
    enabled: witness.enabled,
    probeStatus: witness.probeStatus,
    displayState: deriveDisplayState(witness.enabled, witness.probeStatus),
    lastProbe: "2026-05-20T17:30:00Z",
    maxConcurrent: 4,
    maxQueueDepth: 50,
    models: ["fixture-model"],
    recentCalls: [],
  };
}

const NOW = new Date("2026-05-20T17:32:18Z");
const api = {
  listBackendsWithHealth: vi.fn(async () => []),
} as unknown as DesktopApiAdapter;

describe("BackendHealthPanel — Lean witness coverage", () => {
  it("deriveDisplayState lands every Lean witness in the expected bucket", () => {
    for (const w of LEAN_WITNESSES) {
      const got = deriveDisplayState(w.enabled, w.probeStatus);
      expect(got, `case ${w.name}`).toBe(w.expectedDisplayState);
      const isAvailable = got === "available";
      expect(isAvailable, `case ${w.name} availability`).toBe(w.expectedAvailable);
    }
  });

  it("renders all seven Lean witnesses with visually distinct state badges", () => {
    const backends = LEAN_WITNESSES.map(makeBackend);
    render(<BackendHealthPanel api={api} initialBackends={backends} now={NOW} />);

    const distinctStates = new Set(backends.map((b) => b.displayState));
    const expectedChipCount = distinctStates.size + 1;
    const chips = screen
      .getAllByText(
        /registered|available|unhealthy|stale|rate-limited|circuit-open|unknown|disabled/,
      )
      .filter((el) => el.className.includes("backend-health__summary-chip"));
    expect(chips.length).toBe(expectedChipCount);

    for (const w of LEAN_WITNESSES) {
      const row = screen
        .getByText(`${w.expectedDisplayState} fixture`)
        .closest("li.backend-health__row");
      expect(row, `row for ${w.name}`).not.toBeNull();
      expect(row?.getAttribute("data-state"), `data-state for ${w.name}`).toBe(
        w.expectedDisplayState,
      );
      const stateLabel = within(row as HTMLElement).getByText(
        STATE_LABEL[w.expectedDisplayState],
      );
      expect(stateLabel.getAttribute("data-state")).toBe(w.expectedDisplayState);
    }

    const renderedStates = LEAN_WITNESSES.map((w) => w.expectedDisplayState);
    expect(new Set(renderedStates).size).toBe(renderedStates.length);
  });
});

it("shows physical call usage without filling in unreported counters", () => {
  const unreported: InferenceCallSummary = {
    callId: "pending-call",
    callSeq: 1,
    callKind: "completion",
    callState: "running",
    failureReason: null,
    queuedAt: null,
    startedAt: null,
    endedAt: null,
    queueDepthAtEnqueue: null,
    promptTokens: null,
    completionTokens: null,
    cachedInputTokens: null,
    cacheCreationInputTokens: null,
    reasoningOutputTokens: null,
    providerTotalTokens: null,
    usageCompleteness: null,
  };
  const backend = {
    ...makeBackend(LEAN_WITNESSES[0]!),
    recentCalls: [
      {
        ...unreported,
        callId: "measured-call",
        callSeq: 4,
        callState: "completed",
        promptTokens: 90,
        completionTokens: 15,
        cachedInputTokens: 0,
        cacheCreationInputTokens: 10,
        reasoningOutputTokens: 2,
        providerTotalTokens: 111,
        usageCompleteness: "complete",
      },
      {
        ...unreported,
        callId: "partial-call",
        callSeq: 3,
        callState: "failed",
        completionTokens: 7,
        usageCompleteness: "partial",
      },
      {
        ...unreported,
        callId: "missing-call",
        callSeq: 2,
        callState: "cancelled",
        usageCompleteness: "missing",
      },
      unreported,
    ],
  };
  render(<BackendHealthPanel api={api} initialBackends={[backend]} now={NOW} />);
  fireEvent.click(screen.getByRole("button", { name: /available fixture/ }));

  const complete = within(screen.getByText("Usage complete").closest("td")!);
  for (const text of [
    "Input: 90",
    "Output: 15",
    "Cache read (of input): 0",
    "Cache write (of input): 10",
    "Reasoning (of output): 2",
    "Provider total: 111",
  ]) {
    expect(complete.getByText(text)).toBeVisible();
  }
  const partial = within(screen.getByText("Usage partial").closest("td")!);
  expect(partial.getByText("Output: 7")).toBeVisible();
  expect(partial.queryByText(/^Input:/)).toBeNull();
  expect(screen.getByText("Usage missing").closest("td")).toHaveTextContent(
    /^Usage missing$/,
  );
  expect(screen.getByText("Usage unknown").closest("td")).toHaveTextContent(
    /^Usage unknown$/,
  );
});
