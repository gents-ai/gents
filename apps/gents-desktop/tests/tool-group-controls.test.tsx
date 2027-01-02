import { Profiler } from "react";
import { fireEvent, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeAll, afterAll, describe, expect, it, vi } from "vitest";
import { renderIn, testApp } from "./app-fixture";
import { ToolsPanel } from "@/ui/screens/agent/ToolsPanel";
import { ContextsPanel } from "@/ui/screens/agent/ContextsPanel";
import { deployment } from "./config-panel-wiring/fixtures";
const originalPointerEvent = window.PointerEvent;
beforeAll(() => {
  window.PointerEvent = MouseEvent as typeof PointerEvent;
});
afterAll(() => {
  window.PointerEvent = originalPointerEvent;
});

function harness() {
  const api = {
    saveToolsConfig: vi.fn().mockResolvedValue({}),
    applyConfigComponents: vi.fn().mockResolvedValue({}),
    patchConfigComponents: vi.fn().mockResolvedValue({}),
    testToolService: vi.fn().mockResolvedValue({ tools: [], error: null }),
  };
  const app = testApp({ api });
  return { api, app };
}

describe("canonical tool selections", () => {
  it("keeps invalid timeout text visible and blocks unrelated saves until corrected", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    const timeout = screen.getByRole("textbox", {
      name: "Bash timeout seconds",
    });
    fireEvent.change(screen.getByRole("textbox", { name: "Display name" }), {
      target: { value: "Tools edited" },
    });
    const save = screen.getByRole("button", { name: "Save" });
    for (const invalid of ["0", "-1", "1.5", "abc", "9007199254740992"]) {
      fireEvent.change(timeout, { target: { value: invalid } });
      expect(timeout).toHaveValue(invalid);
      expect(screen.getByRole("alert")).toHaveTextContent("positive whole number");
      await user.click(save);
      expect(api.saveToolsConfig).not.toHaveBeenCalled();
    }
    fireEvent.change(timeout, { target: { value: "15" } });
    await user.click(save);
    expect(api.saveToolsConfig.mock.calls[0][0].document.host.bash.timeout_secs).toBe(
      15,
    );
  });

  it("persists file tool limits", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    fireEvent.change(screen.getByRole("textbox", { name: "File read byte limit" }), {
      target: { value: "5000" },
    });
    fireEvent.change(screen.getByRole("textbox", { name: "File search match limit" }), {
      target: { value: "50" },
    });
    await user.click(screen.getByRole("button", { name: "Save" }));
    const files = api.saveToolsConfig.mock.calls[0][0].document.host.files;
    expect(files.max_read_chars).toBe(5000);
    expect(files.max_matches).toBe(50);
  });

  it("persists the per-stream bash output byte limit", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    expect(
      screen.getByText(/shared tool-result limit can further shorten/i),
    ).toBeInTheDocument();
    fireEvent.change(
      screen.getByRole("textbox", { name: "Bash output bytes shown per stream" }),
      {
        target: { value: "24000" },
      },
    );
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(
      api.saveToolsConfig.mock.calls[0][0].document.host.bash.max_output_chars,
    ).toBe(24000);
  });

  it("rejects bash output byte limits above the runtime ceiling", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    const limit = screen.getByRole("textbox", {
      name: "Bash output bytes shown per stream",
    });
    fireEvent.change(limit, { target: { value: "1000001" } });
    expect(screen.getByRole("alert")).toHaveTextContent("at most 1,000,000");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveToolsConfig).not.toHaveBeenCalled();
    fireEvent.change(limit, { target: { value: "1000000" } });
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(
      api.saveToolsConfig.mock.calls[0][0].document.host.bash.max_output_chars,
    ).toBe(1_000_000);
  });

  it("persists the workspace instruction byte limit", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    fireEvent.change(
      screen.getByRole("textbox", { name: "Workspace instruction byte limit" }),
      { target: { value: "65536" } },
    );
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(
      api.saveToolsConfig.mock.calls[0][0].document.host.max_instruction_chars,
    ).toBe(65536);
  });

  it("saves a background call limit no higher than the host ceiling", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    const limit = screen.getByRole("textbox", { name: "Background calls per request" });
    fireEvent.change(limit, { target: { value: "9" } });
    expect(screen.getByRole("alert")).toHaveTextContent("at most 8");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveToolsConfig).not.toHaveBeenCalled();
    fireEvent.change(limit, { target: { value: "3" } });
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(
      api.saveToolsConfig.mock.calls[0][0].document.host.max_background_tool_calls,
    ).toBe(3);
  });

  it("rejects file tool limits above their server ceilings before saving", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    const matches = screen.getByRole("textbox", { name: "File search match limit" });
    fireEvent.change(matches, { target: { value: "5001" } });
    expect(screen.getByRole("alert")).toHaveTextContent("at most 5,000");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveToolsConfig).not.toHaveBeenCalled();
    fireEvent.change(matches, { target: { value: "5000" } });
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveToolsConfig.mock.calls[0][0].document.host.files.max_matches).toBe(
      5000,
    );
  });

  it("names the row when canonical JSON sets a file limit above its ceiling", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    fireEvent.change(screen.getByRole("textbox", { name: "Canonical JSON" }), {
      target: { value: JSON.stringify({ host: { files: { max_matches: 6000 } } }) },
    });
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "File search match limit must be at most 5,000",
    );
    expect(api.saveToolsConfig).not.toHaveBeenCalled();
  });

  it("shows a limit set in canonical JSON in the frame the JSON changes", () => {
    const { app } = harness();
    const frames: (string | undefined)[] = [];
    const limit = () =>
      screen.queryByRole("textbox", { name: "File search match limit" });
    const shown = () => (limit() as HTMLInputElement | null)?.value;
    renderIn(
      app,
      <Profiler id="tools" onRender={() => frames.push(shown())}>
        <ToolsPanel deployment={deployment} item="tools-a" />
      </Profiler>,
    );
    frames.length = 0;
    fireEvent.change(screen.getByRole("textbox", { name: "Canonical JSON" }), {
      target: { value: JSON.stringify({ host: { files: { max_matches: 50 } } }) },
    });
    expect([...new Set(frames)]).toEqual(["50"]);
  });

  it("cancels invalid guided limits without changing canonical settings", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    const field = () => screen.getByRole("textbox", { name: "Bash timeout seconds" });
    const original = (field() as HTMLInputElement).value;
    fireEvent.change(field(), { target: { value: "nope" } });
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    expect(field()).toHaveValue(original);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(api.saveToolsConfig).not.toHaveBeenCalled();
  });

  it("keeps independent opt-ins off and persists only an explicitly selected permission", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    expect(screen.getByRole("switch", { name: "Install packs" })).not.toBeChecked();
    await user.click(screen.getByRole("switch", { name: "Read and update goals" }));
    expect(api.saveToolsConfig).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Save" }));
    const tools = api.saveToolsConfig.mock.calls[0][0].document;
    expect(tools.built_ins).toEqual({ enable_goal_tools: true });
    expect(tools.self_config).toBeNull();
    expect(tools.host.files.mode).toBe("ReadOnly");
  });

  it("creates and selects a local agent target atomically without granting spawn implicitly", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    renderIn(
      app,
      <ToolsPanel deployment={{ ...deployment, agentTargets: [] }} item="tools-a" />,
    );
    await user.click(
      screen.getByRole("combobox", { name: "Add a local delegation target" }),
    );
    await user.click(await screen.findByRole("option", { name: "Ops" }));
    await user.click(screen.getByRole("checkbox", { name: /Ops/ }));
    expect(api.applyConfigComponents).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(api.applyConfigComponents).toHaveBeenCalledTimes(1));
    const pack = api.applyConfigComponents.mock.calls[0][0].document;
    expect(pack.agent_targets[0]).toMatchObject({
      node_did: deployment.nodeDid,
      target_node_did: deployment.nodeDid,
      agent_did: "ops",
      name: "Ops",
    });
    expect(pack.tools[0].agents).toEqual({
      target_ids: [pack.agent_targets[0].target_id],
    });
    expect(api.saveToolsConfig).not.toHaveBeenCalled();
  });

  it("selects remote services without granting discovered tools and rejects wildcards", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    await user.click(screen.getByRole("checkbox", { name: "Service A" }));
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveToolsConfig.mock.calls[0][0].document.remote.services).toEqual([
      { mcp_service_id: "service-a", tool_names: null },
    ]);
    await user.click(screen.getByRole("textbox", { name: "Service A tool names" }));
    await user.paste("read\nse?rch");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("exact names");
    expect(api.saveToolsConfig).toHaveBeenCalledTimes(1);
  });

  it("shows discovered remote tools without granting them implicitly", async () => {
    const { api, app } = harness();
    api.testToolService.mockResolvedValue({
      tools: [{ name: "search", description: "Search the service" }],
      error: null,
    });
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    await user.click(screen.getByRole("checkbox", { name: "Service A" }));
    await user.click(screen.getByRole("button", { name: "Discover remote tools" }));
    expect(await screen.findByRole("checkbox", { name: /search/ })).not.toBeChecked();
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveToolsConfig.mock.calls[0][0].document.remote.services).toEqual([
      { mcp_service_id: "service-a", tool_names: null },
    ]);
  });

  it("takes remote tool names typed one per line", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    await user.click(screen.getByRole("checkbox", { name: "Service A" }));
    const names = screen.getByRole("textbox", { name: "Service A tool names" });
    await user.type(names, "read{Enter}search{Enter}read");
    expect(names).toHaveValue("read\nsearch\nread");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveToolsConfig.mock.calls[0][0].document.remote.services[0]).toEqual({
      mcp_service_id: "service-a",
      tool_names: ["read", "search"],
    });
  }, 10_000);

  it("grants a reported tool by ticking it, in the one tool-names field", async () => {
    const { api, app } = harness();
    api.testToolService.mockResolvedValue({
      tools: [
        { name: "search", description: "Search the service" },
        { name: "fetch", description: null },
      ],
      error: null,
    });
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    await user.click(screen.getByRole("checkbox", { name: "Service A" }));
    expect(screen.getByText(/No tools granted yet/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Discover remote tools" }));
    expect(await screen.findByText("2 tools reported")).toBeInTheDocument();
    expect(screen.queryByText("Discovered tools")).toBeNull();
    await user.click(screen.getByRole("checkbox", { name: /search/ }));
    expect(screen.getByRole("textbox", { name: "Service A tool names" })).toHaveValue(
      "search",
    );
    expect(screen.getByText("1 tool granted.")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(
      api.saveToolsConfig.mock.calls[0][0].document.remote.services[0].tool_names,
    ).toEqual(["search"]);
  });

  it("folds a service's settings with defaults and counts those changed", () => {
    const { app } = harness();
    const configured = {
      ...deployment.tools[0],
      remote: {
        services: [
          {
            mcp_service_id: "service-a",
            tool_names: ["search"],
            required: true,
            connect_timeout_secs: 5,
            discovery_timeout_secs: 30,
          },
        ],
      },
    };
    renderIn(
      app,
      <ToolsPanel deployment={{ ...deployment, tools: [configured] }} item="tools-a" />,
    );
    const fold = screen
      .getByText(/Service A: presentation, admission and timeouts/)
      .closest("details")!;
    expect(fold).toHaveTextContent("2 changed from the defaults");
    expect(fold.open).toBe(false);
    expect(fold).toContainElement(
      screen.getByRole("textbox", { name: "Connection timeout seconds" }),
    );
    expect(screen.getByRole("textbox", { name: "Service A tool names" })).toBeVisible();
  });

  it("opens a service's fold to an invalid timeout on Save and names the service", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    const configured = {
      ...deployment.tools[0],
      remote: { services: [{ mcp_service_id: "service-a", tool_names: ["search"] }] },
    };
    renderIn(
      app,
      <ToolsPanel deployment={{ ...deployment, tools: [configured] }} item="tools-a" />,
    );
    const timeout = screen.getByRole("textbox", { name: "Connection timeout seconds" });
    const fold = timeout.closest("details")!;
    fold.open = true;
    fireEvent.change(timeout, { target: { value: "0" } });
    fold.open = false;
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveToolsConfig).not.toHaveBeenCalled();
    expect(screen.getByRole("alert")).toHaveTextContent(
      "Service A: connection timeout seconds must be a positive whole number",
    );
    expect(fold.open).toBe(true);
    expect(timeout).toHaveFocus();
  });

  it("keeps a background grant through an edit that passes through another name", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    const configured = {
      ...deployment.tools[0],
      remote: {
        services: [
          {
            mcp_service_id: "service-a",
            tool_names: ["search"],
            background_tool_names: ["search"],
          },
        ],
      },
    };
    renderIn(
      app,
      <ToolsPanel deployment={{ ...deployment, tools: [configured] }} item="tools-a" />,
    );
    const names = screen.getByRole("textbox", { name: "Service A tool names" });
    await user.click(names);
    await user.type(names, "{End}{Backspace}h{Enter}read");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(
      api.saveToolsConfig.mock.calls[0][0].document.remote.services[0],
    ).toMatchObject({
      tool_names: ["search", "read"],
      background_tool_names: ["search"],
    });
  });

  it("searches again from the start after discovering again", async () => {
    const { api, app } = harness();
    const tool = (name: string) => ({ name, description: null });
    api.testToolService
      .mockResolvedValueOnce({
        tools: Array.from({ length: 10 }, (_, i) => tool(`tool-${i}`)),
        error: null,
      })
      .mockResolvedValueOnce({
        tools: ["alpha", "beta", "gamma"].map(tool),
        error: null,
      });
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    await user.click(screen.getByRole("checkbox", { name: "Service A" }));
    await user.click(screen.getByRole("button", { name: "Discover remote tools" }));
    await user.type(await screen.findByLabelText("Search reported tools"), "nothing");
    await user.click(screen.getByRole("button", { name: "Discover again" }));
    expect(await screen.findByText("3 tools reported")).toBeInTheDocument();
    expect(screen.queryByLabelText("Search reported tools")).toBeNull();
    expect(screen.getAllByRole("checkbox", { name: /alpha|beta|gamma/ })).toHaveLength(
      3,
    );
  });

  it("focuses the invalid field that comes first on the page, not the first reported", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    const configured = {
      ...deployment.tools[0],
      remote: { services: [{ mcp_service_id: "service-a", tool_names: ["search"] }] },
    };
    renderIn(
      app,
      <ToolsPanel deployment={{ ...deployment, tools: [configured] }} item="tools-a" />,
    );
    const remote = screen.getByRole("textbox", { name: "Connection timeout seconds" });
    remote.closest("details")!.open = true;
    fireEvent.change(remote, { target: { value: "0" } });
    const bash = screen.getByRole("textbox", { name: "Bash timeout seconds" });
    fireEvent.change(bash, { target: { value: "0" } });
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveToolsConfig).not.toHaveBeenCalled();
    expect(bash).toHaveFocus();
  });

  it("reports remote discovery errors without changing the grant", async () => {
    const { api, app } = harness();
    api.testToolService.mockResolvedValue({
      tools: [],
      error: "service handshake failed",
    });
    const user = userEvent.setup();
    const remote = { ...deployment, nodeDid: "did:key:remote", local: false };
    renderIn(app, <ToolsPanel deployment={remote} item="tools-a" />);
    await user.click(screen.getByRole("checkbox", { name: "Service A" }));
    await user.click(
      screen.getByRole("button", { name: "Discover remote tools from this computer" }),
    );
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Discovery from this computer failed. service handshake failed",
    );
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveToolsConfig.mock.calls[0][0].document.remote.services[0]).toEqual({
      mcp_service_id: "service-a",
      tool_names: null,
    });
  });

  it("preserves unedited advanced host fields through guided save and reload", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    const configured = {
      ...deployment.tools[0],
      host: {
        ...deployment.tools[0].host,
        cli: [{ name: "git", timeout_secs: 12 }],
        bash: {
          ...deployment.tools[0].host?.bash,
          allowed_argv_prefixes: [["git", "status"]],
        },
      },
      tags: ["reviewed"],
    };
    const view = { ...deployment, tools: [configured] };
    const rendered = renderIn(app, <ToolsPanel deployment={view} item="tools-a" />);
    await user.click(screen.getByRole("switch", { name: "Read and update goals" }));
    await user.click(screen.getByRole("button", { name: "Save" }));
    const saved = api.saveToolsConfig.mock.calls[0][0].document;
    expect(saved.host.cli).toEqual([{ name: "git", timeout_secs: 12 }]);
    expect(saved.host.bash.allowed_argv_prefixes).toEqual([["git", "status"]]);
    expect(saved.tags).toEqual(["reviewed"]);
    rendered.rerender(
      <ToolsPanel deployment={{ ...view, tools: [saved] }} item="tools-a" />,
    );
    await waitFor(() =>
      expect(
        screen.getByRole("switch", { name: "Read and update goals" }),
      ).toBeChecked(),
    );
  });

  it("clearing selected remote tools also clears background grants", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    const configured = {
      ...deployment.tools[0],
      remote: {
        services: [
          {
            mcp_service_id: "service-a",
            tool_names: ["search"],
            background_tool_names: ["search"],
          },
        ],
      },
    };
    renderIn(
      app,
      <ToolsPanel deployment={{ ...deployment, tools: [configured] }} item="tools-a" />,
    );
    await user.clear(screen.getByRole("textbox", { name: "Service A tool names" }));
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(
      api.saveToolsConfig.mock.calls[0][0].document.remote.services[0],
    ).toMatchObject({ tool_names: null, background_tool_names: null });
  });

  it("rejects inconsistent timeout ceilings before persistence", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    const editor = screen.getByRole("textbox", { name: "Canonical JSON" });
    const advanced = JSON.parse((editor as HTMLTextAreaElement).value);
    advanced.host = {
      ...advanced.host,
      bash: {
        ...advanced.host?.bash,
        wait_timeout_secs: 60,
        max_wait_timeout_secs: 30,
      },
    };
    fireEvent.change(editor, { target: { value: JSON.stringify(advanced) } });
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Bash wait timeout maximum",
    );
    expect(api.saveToolsConfig).not.toHaveBeenCalled();
  });

  it.each([
    ["bash", { host: { bash: { max_timeout_secs: 5 } } }, "Bash timeout"],
    [
      "bash wait",
      { host: { bash: { max_wait_timeout_secs: 5 } } },
      "Bash wait timeout",
    ],
    [
      "language server",
      { integrations: { lsp: { max_timeout_secs: 5 } } },
      "Language server timeout",
    ],
    [
      "remote wait",
      {
        remote: {
          services: [{ mcp_service_id: "service-a", max_wait_timeout_secs: 5 }],
        },
      },
      "Remote wait timeout",
    ],
  ])(
    "rejects a %s ceiling below its canonical effective default",
    async (_name, groups, message) => {
      const { api, app } = harness();
      const user = userEvent.setup();
      renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
      fireEvent.change(screen.getByRole("textbox", { name: "Canonical JSON" }), {
        target: { value: JSON.stringify(groups) },
      });
      await user.click(screen.getByRole("button", { name: "Save" }));
      expect(await screen.findByRole("alert")).toHaveTextContent(message);
      expect(api.saveToolsConfig).not.toHaveBeenCalled();
    },
  );

  it("preserves valid independent remote call and stale-health caps", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    fireEvent.change(screen.getByRole("textbox", { name: "Canonical JSON" }), {
      target: {
        value: JSON.stringify({
          remote: {
            services: [
              {
                mcp_service_id: "service-a",
                timeout_secs: 1,
                stale_timeout_secs: 120,
              },
            ],
          },
        }),
      },
    });
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(api.saveToolsConfig).toHaveBeenCalledTimes(1);
    expect(api.saveToolsConfig.mock.calls[0][0].document.remote.services[0]).toEqual(
      expect.objectContaining({ timeout_secs: 1, stale_timeout_secs: 120 }),
    );
  });

  it("keeps malformed JSON editable and blocks persistence", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    renderIn(app, <ToolsPanel deployment={deployment} item="tools-a" />);
    await user.clear(screen.getByRole("textbox", { name: "Canonical JSON" }));
    const alerts = screen.getAllByRole("alert").map((alert) => alert.textContent);
    expect(alerts.some((text) => text?.includes("Repair"))).toBe(true);
    expect(alerts).toContain("Advanced configuration must be valid JSON");
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(screen.getByRole("textbox", { name: "Canonical JSON" })).toHaveFocus();
    expect(api.saveToolsConfig).not.toHaveBeenCalled();
  });

  it("uses searchable skill names while persisting canonical IDs", async () => {
    const { api, app } = harness();
    const user = userEvent.setup();
    const skills = [
      {
        ...deployment.skills[0],
        skillId: "skill-doc",
        name: "Code review",
        displayName: "Code review",
        description: "Read-only review",
      },
    ];
    renderIn(
      app,
      <ContextsPanel deployment={{ ...deployment, skills }} item="context-b" />,
    );
    await user.type(screen.getByRole("combobox", { name: "Skills" }), "review");
    await user.click(screen.getByRole("option", { name: "Code review" }));
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(
      api.patchConfigComponents.mock.calls[0][0].patches[0].changes.skill_ids,
    ).toContain("skill-doc");
  });
});
