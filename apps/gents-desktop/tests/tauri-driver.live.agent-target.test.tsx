import { waitFor } from "@testing-library/react";
import { expect, it } from "vitest";

import { expectLatestSendResult, withLiveDesktop } from "./tauri-driver-live/harness";
import {
  describeLive,
  expectCompletedSession,
  logTurn,
} from "./tauri-driver-live/helpers";

const AGENT_TARGET_PROMPT =
  'Use the configured local agent target. Call agent with argv ["new", "<that agent>"] and options.prompt asking it to read workspace/AGENTS.md and return the phrase live-agent-smoke with one short finding. Then reply with one sentence saying it has started.';
const FOLLOW_UP_PROMPT =
  "Without calling tools, reply with one short sentence containing live-agent-followup.";

describeLive("Tauri app live agent sessions", () => {
  it("starts a session with a configured target and projects its provenance", async () => {
    await withLiveDesktop(async ({ runner, driver, deployment }) => {
      const defaultAgent = deployment.agents.find(
        (agent) => agent.agentDid === deployment.node.defaultAgentDid,
      );
      const context = deployment.contexts.find(
        (candidate) => candidate.context_id === defaultAgent?.contextId,
      );
      const defaultTools = deployment.tools.find(
        (tools) => tools.tools_id === context?.tools_id,
      );
      const targetId = defaultTools?.agents?.target_ids?.[0];
      const agentTarget = deployment.agentTargets.find(
        (target) => target.target_id === targetId,
      );
      expect(agentTarget, "live fixture did not expose an agent target").toBeDefined();
      const targetAgentDid = agentTarget?.agent_did;
      expect(defaultTools?.agents?.enabled).toBe(true);

      await driver.ready();
      await driver.openChat();
      logTurn(`agent target driver ready target=${targetAgentDid}`);

      await driver.typeComposer(AGENT_TARGET_PROMPT);
      await driver.pressEnter();
      await waitFor(() => {
        expect(runner.sendResults).toHaveLength(1);
      });
      const submitted = expectLatestSendResult(runner, "agent target turn");
      const session = await runner.waitForRequestCompletion(submitted);
      if (session.turnState !== "completed") {
        const diagnostics = await runner.fetchRequestDiagnostics(
          submitted.sessionId,
          submitted.requestId,
        );
        throw new Error(
          `agent target turn failed diagnostics=${JSON.stringify(diagnostics)}`,
        );
      }
      expectCompletedSession("agent target turn", session);
      expect(
        hasAssistantResponse(session.timelineItems),
        `agent target turn rendered no assistant response: ${JSON.stringify(
          session.timelineItems.slice(-8),
        )}`,
      ).toBe(true);

      const toolNames = session.timelineItems.flatMap((item) =>
        item.kind === "toolGroup" ? item.tools.map((tool) => tool.toolName) : [],
      );
      expect(
        toolNames.some((name) => /^agent$/i.test(name)),
        `expected agent in tool names: ${JSON.stringify(toolNames)}`,
      ).toBe(true);

      const child = await waitFor(
        async () => {
          const fleet = await runner.adapter.fetchDesktopSnapshot();
          const parentSummary = fleet.client?.deployments
            .flatMap((node) => node.sessions)
            .find(
              (candidate) =>
                candidate.nodeDid === runner.nodeDid &&
                candidate.sessionId === submitted.sessionId,
            );
          expect(
            parentSummary,
            "the submitted session must have an exact scope",
          ).toBeDefined();
          expect(
            parentSummary?.requesterDid,
            "the desktop sender signs its session",
          ).toBeTruthy();
          const provenance = await runner.adapter.sessionProvenance({
            sessionId: submitted.sessionId,
            nodeDid: runner.nodeDid,
            requesterDid: parentSummary!.requesterDid,
          });
          expect(provenance.started.length).toBeGreaterThan(0);
          const child = provenance.started[0]!;
          expect(child.sessionId).not.toBe(submitted.sessionId);

          const childSummary = fleet.client?.deployments
            .flatMap((node) => node.sessions)
            .find(
              (candidate) =>
                candidate.nodeDid === child.nodeDid &&
                candidate.sessionId === child.sessionId &&
                candidate.requesterDid === child.requesterDid,
            );
          expect(childSummary?.agentDid).toBe(targetAgentDid);
          expect(
            childSummary?.turnState,
            `expected the started session to complete; started=${JSON.stringify(provenance.started)}`,
          ).toBe("completed");

          const childProvenance = await runner.adapter.sessionProvenance({
            sessionId: child.sessionId,
            nodeDid: child.nodeDid,
            requesterDid: child.requesterDid,
          });
          expect(childProvenance.startedBy?.sessionId).toBe(submitted.sessionId);

          const childProfile = deployment.inferenceProfiles.find(
            (profile) =>
              profile.profile_id ===
              deployment.agents.find(
                (agent) => agent.agentDid === childSummary?.agentDid,
              )?.inferenceProfileId,
          );
          expect(
            childProfile,
            "the target agent should reference a resolvable inference profile",
          ).toBeDefined();
          return child;
        },
        { timeout: 120_000 },
      );

      const childSnapshot = await runner.adapter.fetchSessionSnapshot(
        child.sessionId,
        child.nodeDid,
      );
      expect(childSnapshot?.sessionId).toBe(child.sessionId);
      expect(childSnapshot?.agentDid).toBe(targetAgentDid);
      expect(
        hasAssistantResponse(childSnapshot?.timelineItems ?? []),
        "the user should be able to read the spawned session transcript",
      ).toBe(true);
      const childTitle = "User updated spawned session";
      await runner.adapter.renameSession({
        nodeDid: child.nodeDid,
        sessionId: child.sessionId,
        title: childTitle,
      });
      await waitFor(async () => {
        const renamed = await runner.adapter.fetchSessionSnapshot(
          child.sessionId,
          child.nodeDid,
        );
        expect(renamed?.title).toBe(childTitle);
      });

      try {
        await waitFor(
          () => {
            expect(driver.composer()).toBeInTheDocument();
            expect(driver.cancelButton()).toBeNull();
            expect(driver.sendButton()).toBeInTheDocument();
          },
          { timeout: 30_000 },
        );
      } catch (error) {
        const diagnostics = await runner.fetchRequestDiagnostics(
          submitted.sessionId,
          submitted.requestId,
        );
        throw new Error(
          `agent target composer did not recover after terminal observation; diagnostics=${JSON.stringify(diagnostics)}: ${String(error)}`,
        );
      }
      await driver.typeComposer(FOLLOW_UP_PROMPT);
      await waitFor(() => {
        expect(driver.sendButton()).toBeEnabled();
      });
      await driver.pressEnter();
      await waitFor(() => {
        expect(runner.sendResults).toHaveLength(2);
      });
      const followUp = expectLatestSendResult(runner, "agent target follow-up");
      expect(followUp.sessionId).toBe(submitted.sessionId);
      expect(followUp.requestId).not.toBe(submitted.requestId);
      logTurn(
        `follow-up submitted sessionId=${followUp.sessionId} requestId=${followUp.requestId}`,
      );

      const followUpSession = await runner.waitForRequestCompletion(followUp);
      expectCompletedSession("agent target follow-up", followUpSession);
      expect(followUpSession.latestRequestId).toBe(followUp.requestId);
      expect(
        hasAssistantResponse(followUpSession.timelineItems),
        `agent target follow-up rendered no assistant response: ${JSON.stringify(
          followUpSession.timelineItems.slice(-8),
        )}`,
      ).toBe(true);
      expect(followUpSession.pendingTurn).toBeNull();

      const followUpToolGroupsAfterParent = followUpSession.timelineItems.filter(
        (item) => item.kind === "toolGroup",
      ).length;
      const parentToolGroups = session.timelineItems.filter(
        (item) => item.kind === "toolGroup",
      ).length;
      expect(
        followUpToolGroupsAfterParent,
        `follow-up was instructed to use no tools but added ${followUpToolGroupsAfterParent - parentToolGroups} tool group(s)`,
      ).toBe(parentToolGroups);

      const followUpReply = collectAssistantText(followUpSession.timelineItems);
      expect(
        /live-agent-followup/i.test(followUpReply),
        `follow-up reply did not echo the sentinel "live-agent-followup"; reply=${followUpReply.slice(0, 400)}`,
      ).toBe(true);
    });
  }, 600_000);
});

function collectAssistantText(
  timelineItems: Array<{
    kind: string;
    content?: unknown;
    reasoning?: unknown;
  }>,
) {
  return timelineItems
    .filter((item) => item.kind === "assistantMessage" || item.kind === "liveAssistant")
    .map((item) =>
      [normalizeTimelineText(item.content), normalizeTimelineText(item.reasoning)]
        .filter((text) => text.length > 0)
        .join(" "),
    )
    .join("\n");
}

function hasAssistantResponse(
  timelineItems: Array<{ kind: string; content?: unknown; reasoning?: unknown }>,
) {
  return timelineItems.some((item) => {
    if (item.kind !== "assistantMessage" && item.kind !== "liveAssistant") {
      return false;
    }
    const content = normalizeTimelineText(item.content);
    const reasoning = normalizeTimelineText(item.reasoning);
    return content.length > 0 || reasoning.length > 0;
  });
}

function normalizeTimelineText(content: unknown) {
  if (typeof content === "string") {
    return content.trim();
  }
  if (content == null) {
    return "";
  }
  return JSON.stringify(content).trim();
}
