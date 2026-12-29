import { cleanup, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";

import { writeDraft } from "../src/hooks/draftStore";
import { WorkflowsPanel } from "../src/ui/screens/agent/WorkflowsPanel";
import { node, renderIn, testApp } from "./app-fixture";

afterEach(cleanup);

describe("a page with nothing on it yet", () => {
  it("offers a message to try, written into a new chat and not sent", async () => {
    const sendChatMessage = vi.fn();
    const app = testApp({
      api: {
        listDynamicWorkflows: vi
          .fn()
          .mockResolvedValue({ workflows: [], installed: [] }),
        listJobs: vi.fn().mockResolvedValue([]),
        sendChatMessage,
      },
    });
    renderIn(app, <WorkflowsPanel deployment={node()} />);
    const tries = await screen.findByRole("list", { name: "Messages to try" });
    const first = tries.querySelector("button")!;
    await userEvent.click(first);
    await waitFor(() =>
      expect(Object.values(app.drafts.getState().drafts)).toEqual([first.textContent]),
    );
    expect(sendChatMessage).not.toHaveBeenCalled();
    /* after what is already written, once */
    const key = Object.keys(app.drafts.getState().drafts)[0]!;
    writeDraft(app.drafts, key, "Not sent yet");
    await userEvent.click(first);
    await userEvent.click(first);
    await waitFor(() =>
      expect(app.drafts.getState().drafts[key]).toBe(
        `Not sent yet\n\n${first.textContent}`,
      ),
    );
  });
});
