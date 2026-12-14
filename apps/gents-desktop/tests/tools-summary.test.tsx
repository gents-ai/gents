import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { ToolsEditor } from "../src/ui/screens/agent/ToolsPanel";
import { toolsSentence } from "../src/ui/screens/agent/ToolsSummary";
import { renderIn, testApp } from "./app-fixture";
import { deployment } from "./config-panel-wiring/fixtures";

const tools = deployment.tools[0]!;
const originalPointerEvent = window.PointerEvent;
beforeAll(() => {
  window.PointerEvent = MouseEvent as typeof PointerEvent;
});
afterAll(() => {
  window.PointerEvent = originalPointerEvent;
});

describe("a tools page", () => {
  it("says what the tools allow in a sentence", () => {
    expect(
      toolsSentence(
        { ...tools, host: { bash: { mode: "Unrestricted", network_mode: "enabled" } } },
        { files: "ReadWrite", bash: "Unrestricted", root: "/work/app" },
      ),
    ).toBe(
      "Can read and edit files in /work/app, run any command and reach the network.",
    );
    expect(
      toolsSentence(tools, { files: "ReadOnly", bash: "ReadOnly", root: "" }),
    ).toBe("Can read files in its workspace, run read-only commands, with no network.");
    expect(toolsSentence(tools, { files: "Off", bash: "Off", root: "" })).toBe(
      "Can't touch files or run commands.",
    );
    expect(toolsSentence(tools, { files: "ReadOnly", bash: "Off", root: "" })).toBe(
      "Can read files in its workspace, but run no commands.",
    );
  });

  it("reports that an unbounded loopback configuration cannot run commands", () => {
    expect(
      toolsSentence(
        {
          ...tools,
          host: { bash: { mode: "Unrestricted", network_mode: "loopback" } },
        },
        { files: "ReadWrite", bash: "Unrestricted", root: "/work/app" },
      ),
    ).toContain("Bash is blocked");
  });

  it("names the localhost limit", () => {
    expect(
      toolsSentence(
        {
          ...tools,
          host: {
            bash: {
              mode: "Unrestricted",
              execution_mode: "workspace_write",
              network_mode: "loopback",
            },
          },
        },
        { files: "ReadWrite", bash: "Unrestricted", root: "/work/app" },
      ),
    ).toContain("localhost access only");
  });

  it("opens on the sentence and who uses the tools, the form below", () => {
    renderIn(
      testApp({ deployments: [deployment] }),
      <ToolsEditor deployment={deployment} tools={tools} />,
    );
    expect(screen.getByRole("heading", { name: "Tools A" })).toBeVisible();
    expect(screen.getByText(/^Can read files in its workspace/)).toBeVisible();
    expect(screen.getByText(/^1 agent: Default$/)).toBeVisible();
    expect(screen.getByText("Files and commands")).toBeVisible();
  });

  it("updates the loopback summary immediately when the draft execution mode changes", async () => {
    const user = userEvent.setup();
    const loopbackTools = {
      ...tools,
      host: {
        files: { mode: "ReadWrite" as const },
        bash: {
          mode: "Unrestricted" as const,
          execution_mode: "read_only" as const,
          network_mode: "loopback" as const,
        },
      },
    };
    expect(
      toolsSentence(loopbackTools, {
        files: "ReadWrite",
        bash: "Unrestricted",
        root: "/work/app",
        executionMode: "workspace_write",
        networkMode: "loopback",
      }),
    ).toContain("localhost access only");

    renderIn(
      testApp({ deployments: [deployment] }),
      <ToolsEditor deployment={deployment} tools={loopbackTools} />,
    );
    expect(screen.getByText(/Bash is blocked/)).toBeVisible();

    await user.click(
      screen.getByRole("combobox", { name: "Bash execution restrictions" }),
    );
    await user.click(await screen.findByRole("option", { name: "Workspace write" }));

    expect(screen.queryByText(/Bash is blocked/)).toBeNull();
    expect(screen.getByText(/with localhost access only\./)).toBeVisible();
  });
});
