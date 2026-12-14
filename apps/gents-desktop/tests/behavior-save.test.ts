import { describe, expect, it, vi } from "vitest";
import type { AgentContext, AgentView } from "@source-inc/gents-desktop-client";

import type { NodeView } from "../src/hooks/fleetStore";
import type { Draft } from "../src/ui/screens/agent/behaviorDraft";
import { writeAgentDraft } from "../src/ui/screens/agent/behaviorSave";

const context: AgentContext = {
  context_id: "ctx-shared",
  node_did: "did:key:node",
  display_name: "Shared context",
  description: "Kept as stored",
  system_prompt: "Before",
  tools_id: "tools-a",
  compaction_id: null,
  skill_ids: ["skill-a"],
  tags: ["team"],
};

const deployment = {
  nodeDid: "did:key:node",
  contexts: [context],
} as unknown as NodeView;

const agent = {
  agentDid: "did:key:draft-agent",
  enabled: false,
  createdAt: "2026-11-09T00:00:00Z",
} as unknown as AgentView;

const draft: Draft = {
  displayName: "Reviewer",
  description: "",
  tags: [],
  contextChoice: context.context_id,
  contextName: "",
  copiedFrom: "",
  systemPrompt: "After",
  toolsId: "tools-a",
  compactionId: "",
  skillIds: [],
  inferenceProfileId: "profile-a",
  requestWorkers: "",
  waitCap: "",
};

describe("writeAgentDraft", () => {
  it("creates a draft agent and its edited context in one atomic save", async () => {
    const changeConfig = vi.fn().mockResolvedValue({});

    await writeAgentDraft({
      changeConfig,
      identity: async () => ({
        agent_did: agent.agentDid,
        creation_nonce: "nonce",
      }),
      deployment,
      agent,
      next: draft,
      asCopy: false,
      draftMode: { onSaved: vi.fn(), onCancel: vi.fn() },
      newContextId: () => "unused",
    });

    expect(changeConfig).toHaveBeenCalledOnce();
    expect(changeConfig.mock.calls[0]?.[1].document).not.toHaveProperty("enabled");
    expect(changeConfig).toHaveBeenCalledWith("saveAgentConfig", {
      document: expect.objectContaining({
        agent_did: agent.agentDid,
        creation_nonce: "nonce",
        context_id: context.context_id,
      }),
      contextPatch: {
        contextId: context.context_id,
        changes: { system_prompt: "After", skill_ids: null },
      },
    });
  });

  it("saves the request worker count of an existing agent through the patch path", async () => {
    const changeConfig = vi.fn().mockResolvedValue({});

    await writeAgentDraft({
      changeConfig,
      identity: async () => ({ agent_did: agent.agentDid, creation_nonce: "nonce" }),
      deployment,
      agent,
      next: { ...draft, requestWorkers: "24" },
      asCopy: false,
      draftMode: undefined,
      newContextId: () => "unused",
    });

    expect(changeConfig).toHaveBeenCalledWith("patchConfigComponents", {
      nodeDid: deployment.nodeDid,
      patches: expect.arrayContaining([
        expect.objectContaining({
          collection: "Agent",
          changes: expect.objectContaining({ request_workers: 24 }),
        }),
      ]),
    });
  });

  it("saves the wait cap of an existing agent through the patch path", async () => {
    const changeConfig = vi.fn().mockResolvedValue({});

    await writeAgentDraft({
      changeConfig,
      identity: async () => ({ agent_did: agent.agentDid, creation_nonce: "nonce" }),
      deployment,
      agent,
      next: { ...draft, waitCap: "2" },
      asCopy: false,
      draftMode: undefined,
      newContextId: () => "unused",
    });

    expect(changeConfig).toHaveBeenCalledWith("patchConfigComponents", {
      nodeDid: deployment.nodeDid,
      patches: expect.arrayContaining([
        expect.objectContaining({
          collection: "Agent",
          changes: expect.objectContaining({ wait_cap: 2 }),
        }),
      ]),
    });
  });
});
