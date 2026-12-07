import { describe, expect, it } from "vitest";

import {
  projectRuntimeConnectionStatus,
  type DeploymentOperationalState,
  type OperationalStatus,
} from "@source-inc/gents-desktop-client";
import {
  projectSessionLoadingStatus,
  projectStartupLoadingStatus,
} from "../src/lib/loadingStatus";

describe("startup loading projection", () => {
  it("reports only lifecycle-owned startup work", () => {
    expect(projectStartupLoadingStatus("checking-managed-server", true)).toMatchObject({
      currentLabel: "Starting your local node",
      managedServerState: "active",
      connectionState: "pending",
      clientState: "pending",
    });
    expect(projectStartupLoadingStatus("loading-configuration")).toMatchObject({
      currentLabel: "Reading saved connections",
      connectionState: "active",
      clientState: "pending",
    });
    expect(projectStartupLoadingStatus("managed-server-error", true)).toMatchObject({
      failed: true,
      managedServerState: "error",
      connectionState: "pending",
    });
    expect(projectStartupLoadingStatus("starting-client")).toMatchObject({
      currentLabel: "Starting the secure client",
      connectionState: "complete",
      clientState: "active",
    });
  });
});

describe("selected-session loading projection", () => {
  const failedLoad = (admissionBlocker: OperationalStatus) =>
    projectSessionLoadingStatus({
      selectedSessionId: "session-1",
      selectedNodeDid: "did:key:node",
      session: null,
      sessionLoad: {
        phase: "failed",
        sessionId: "session-1",
        nodeDid: "did:key:node",
        found: null,
        error: "Access denied",
        reread: false,
      },
      operationalState: { admissionBlocker } as unknown as DeploymentOperationalState,
    });

  it("keeps the retry for a failed load beside a blocked runtime that is not a refusal", () => {
    const unavailable: OperationalStatus = {
      ...projectRuntimeConnectionStatus("refused"),
      reason: "agent_disabled",
      label: "This agent is unavailable",
    };
    expect(failedLoad(unavailable)).toMatchObject({
      title: "Couldn’t load this session",
      detail: "Access denied",
      action: "retryLocal",
    });
  });

  it("shows a refused node's status for a failed load, with no retry", () => {
    const refused = projectRuntimeConnectionStatus("refused");
    const status = failedLoad(refused);
    expect(status).toEqual({
      layer: "runtime",
      phase: "blocked",
      title: "Runtime refused this app",
      detail: refused.detail,
      action: null,
    });
  });

  it("says the session is still read while its newest rows are drawn, even beside a refusal", () => {
    expect(
      projectSessionLoadingStatus({
        selectedSessionId: "session-1",
        selectedNodeDid: "did:key:node",
        session: null,
        sessionLoad: {
          phase: "preview",
          sessionId: "session-1",
          nodeDid: "did:key:node",
          found: null,
          error: null,
          reread: true,
        },
        operationalState: {
          admissionBlocker: projectRuntimeConnectionStatus("refused"),
        } as unknown as DeploymentOperationalState,
      }),
    ).toEqual({
      layer: "localDatabase",
      phase: "loading",
      title: "Loading session",
      detail: "Showing the newest messages while the rest is read.",
      action: null,
    });
  });
});
