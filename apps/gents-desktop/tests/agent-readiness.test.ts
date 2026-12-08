import { describe, expect, it } from "vitest";

import type {
  AgentReadinessStatusView,
  AgentUnavailableReasonView,
  DeploymentView,
  AgentReadinessUnknownReasonView,
} from "@source-inc/gents-desktop-client";
import {
  nodeReadinessCanConfigureInference,
  nodeReadinessDetail,
  projectDeploymentOperationalState,
  selectedAgentDidForDeployment,
  selectedNodeReadinessDecision,
} from "@source-inc/gents-desktop-client";
import { projectChatShell } from "@source-inc/gents-desktop-chat";

function deployment(
  status: AgentReadinessStatusView,
  options: {
    chatSafe?: boolean;
    runtimeConnection?: DeploymentView["runtimeConnection"];
    nodeDefault?: string | null;
    sourceReason?: AgentReadinessUnknownReasonView;
  } = {},
): DeploymentView {
  return {
    nodeDid: "did:key:z6MkRemote",

    runtimeConnection: options.runtimeConnection ?? "connected",
    chatSafe: options.chatSafe ?? true,
    node: {
      nodeDid: "did:key:z6MkRemote",
      defaultAgentDid:
        options.nodeDefault === undefined ? "default" : options.nodeDefault,
    },
    nodeReadiness: {
      source: options.sourceReason
        ? { state: "unknown", reason: options.sourceReason }
        : { state: "current" },
      activeGeneration: 4,
      routerGeneration: 4,
      updatedAt: "2026-08-28T00:00:00Z",
      agents: [status],
    },
    agents: [
      {
        agentDid: "default",
        displayName: "Default",
        enabled: false,
        isDefault: true,
      },
    ],
    inferenceBackends: [],
  } as unknown as DeploymentView;
}

function unavailable(reason: AgentUnavailableReasonView): DeploymentView {
  return deployment({ state: "unavailable", agentDid: "default", reason });
}

describe("selectedNodeReadinessDecision", () => {
  it.each([
    "backend_not_configured",
    "backend_disabled",
    "backend_temporarily_unavailable",
    "credentials_required",
    "subscription_not_entitled",
    "inference_profile_invalid",
  ] satisfies AgentUnavailableReasonView[])(
    "offers inference configuration for %s",
    (reason) => {
      expect(
        nodeReadinessCanConfigureInference(
          selectedNodeReadinessDecision(unavailable(reason), null),
        ),
      ).toBe(true);
    },
  );

  it("does not mislabel missing readiness or non-inference failures", () => {
    const missing = deployment(
      { state: "ready", agentDid: "default" },
      { sourceReason: "readiness_missing" },
    );
    expect(
      nodeReadinessCanConfigureInference(selectedNodeReadinessDecision(missing, null)),
    ).toBe(false);
    expect(
      nodeReadinessCanConfigureInference(
        selectedNodeReadinessDecision(unavailable("tool_surface_unavailable"), null),
      ),
    ).toBe(false);
    expect(projectDeploymentOperationalState(missing).agent.action).toBeNull();
    expect(
      projectDeploymentOperationalState(unavailable("agent_disabled")).agent.action,
    ).toBeNull();
  });

  it("offers account recovery without calling rejected sign-in a temporary outage", () => {
    const signedOut = projectDeploymentOperationalState({
      ...unavailable("credentials_required"),
      local: true,
    }).agent;
    expect(signedOut.label).toBe("Sign in to continue");
    expect(signedOut.detail).toContain("sign in or select another account");
    expect(signedOut.action).toBe("configureInference");
    const ineligible = projectDeploymentOperationalState({
      ...unavailable("subscription_not_entitled"),
      local: true,
    }).agent;
    expect(ineligible.label).toBe("Subscription access unavailable");
    expect(ineligible.detail).toContain("configure an API key");
    expect(ineligible.detail).toContain(
      "signing in again will not change account eligibility",
    );
    expect(ineligible.action).toBe("configureInference");
    expect(
      projectDeploymentOperationalState(unavailable("backend_temporarily_unavailable"))
        .agent.detail,
    ).toContain("temporarily unavailable");
  });

  it("uses runtime readiness as the sole agent authority", () => {
    const remote = deployment({ state: "ready", agentDid: "default" });
    expect(remote.inferenceBackends).toEqual([]);
    expect(remote.agents[0]?.enabled).toBe(false);
    expect(selectedNodeReadinessDecision(remote, null)).toEqual({
      kind: "ready",
      agentDid: "default",
      agentLabel: "Default",
    });
  });

  it.each([
    "agent_disabled",
    "runtime_configuration_invalid",
    "backend_not_configured",
    "backend_disabled",
    "backend_temporarily_unavailable",
    "credentials_required",
    "subscription_not_entitled",
    "inference_profile_invalid",
    "tool_configuration_invalid",
    "tool_surface_unavailable",
    "workspace_root_reader_missing",
    "executor_start_failed",
  ] satisfies AgentUnavailableReasonView[])(
    "blocks the typed unavailable reason %s",
    (reason) => {
      expect(selectedNodeReadinessDecision(unavailable(reason), null)).toEqual({
        kind: "unavailable",
        agentDid: "default",
        agentLabel: "Default",
        reason,
      });
    },
  );

  it.each([
    "readiness_missing",
    "readiness_malformed",
    "readiness_version_unsupported",
    "process_not_ready",
    "router_generation_stale",
    "agent_not_assigned",
    "router_failed",
  ] satisfies AgentReadinessUnknownReasonView[])(
    "fails closed for the typed unknown reason %s",
    (reason) => {
      const unknown = deployment(
        { state: "ready", agentDid: "default" },
        { sourceReason: reason },
      );
      expect(selectedNodeReadinessDecision(unknown, null)).toEqual({
        kind: "unknown",
        agentDid: "default",
        reason,
      });
    },
  );

  it("tells the user a failed router needs a restart", () => {
    const failed = deployment(
      { state: "ready", agentDid: "default" },
      { sourceReason: "router_failed" },
    );
    const decision = selectedNodeReadinessDecision(failed, null);
    expect(decision).toEqual({
      kind: "unknown",
      agentDid: "default",
      reason: "router_failed",
    });
    if (decision.kind === "ready") throw new Error("a failed router is not ready");
    expect(nodeReadinessDetail(decision)).toBe(
      "The node runtime's request router failed. Restart this node to accept work again.",
    );
  });

  it("keeps current readiness ready regardless of observation age", () => {
    const lagged = deployment({ state: "ready", agentDid: "default" });
    lagged.nodeReadiness.updatedAt = "2000-01-01T00:00:00Z";
    expect(selectedNodeReadinessDecision(lagged, null)).toEqual({
      kind: "ready",
      agentDid: "default",
      agentLabel: "Default",
    });
  });

  it("keeps an explicit unassigned selection unknown", () => {
    const current = deployment({ state: "ready", agentDid: "default" });
    expect(selectedNodeReadinessDecision(current, "unassigned")).toEqual({
      kind: "unknown",
      agentDid: "unassigned",
      reason: "agent_not_assigned",
    });
  });

  it("falls back to the gossiped agent when the node document is absent", () => {
    const noNodeDefault = deployment(
      { state: "ready", agentDid: "default" },
      { nodeDefault: null },
    );
    expect(selectedNodeReadinessDecision(noNodeDefault, null)).toEqual({
      kind: "ready",
      agentDid: "default",
      agentLabel: "Default",
    });
  });

  it("replaces an agent-scoped selection that the next deployment does not assign", () => {
    const nextNode = deployment({ state: "ready", agentDid: "default" });
    expect(selectedAgentDidForDeployment(nextNode, "previous-agent")).toBe("default");
    expect(selectedAgentDidForDeployment(nextNode, "default")).toBe("default");
  });

  it.each([
    ["missing", { sourceReason: "readiness_missing" }, "agentUnavailable"],
    ["stale", { sourceReason: "router_generation_stale" }, "agentUnavailable"],
    ["disabled", {}, "agentUnavailable"],
    ["pairing-pending", { chatSafe: false }, null],
    ["runtime-connecting", { runtimeConnection: "connecting" }, null],
    ["runtime-disconnected", { runtimeConnection: "disconnected" }, null],
    ["runtime-refused", { runtimeConnection: "refused" }, "runtimeNotConnected"],
    ["ready", {}, null],
  ] as const)(
    "gates the empty-backend remote topology when readiness is %s",
    (_name, options, blockedReason) => {
      const status: AgentReadinessStatusView =
        _name === "disabled"
          ? {
              state: "unavailable",
              agentDid: "default",
              reason: "agent_disabled",
            }
          : { state: "ready", agentDid: "default" };
      const remote = deployment(status, options);
      expect(remote.inferenceBackends).toEqual([]);
      const projection = projectChatShell({
        clientAvailable: true,
        selectedNodeDid: remote.nodeDid,
        selectedSessionId: null,
        sending: false,
        session: null,
        selectedSessionSummary: null,
        localWorkflow: { kind: "ready" },
        operationalState: projectDeploymentOperationalState(remote),
      });

      if (blockedReason === null) {
        expect(projection.nonEmptyContentSendStatus).toEqual({ kind: "ready" });
      } else {
        expect(projection.nonEmptyContentSendStatus).toMatchObject({
          kind: "disabled",
          reason: blockedReason,
        });
      }
    },
  );
});
