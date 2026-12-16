import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { toast } from "sonner";
import { describe, expect, it, vi } from "vitest";
import type { DesktopApiAdapter } from "@source-inc/gents-desktop-client";
import { renderIn, testApp } from "./app-fixture";
import { SetupScreen } from "../src/ui/screens/setup/SetupScreen";
import {
  ProfileEditor,
  newProfileDocument,
} from "../src/ui/screens/agent/ProfileEditor";
import { InferencePanel } from "../src/ui/screens/agent/InferencePanel";
import { createDesktopUiHarness } from "./ui-harness/desktopHarness";
import { deployment as baseDeployment } from "./config-panel-wiring/fixtures";

const NODE_DID = "did:key:z6MkBombadilAgent";

function setupApp(overrides: Partial<DesktopApiAdapter> = {}) {
  const harness = createDesktopUiHarness();
  const api = {
    ...harness.adapter,
    managedServerStatus: undefined,
    ...overrides,
  } as DesktopApiAdapter;
  const applySpy = vi.spyOn(api, "applyConfigComponents");
  const patchSpy = vi.spyOn(api, "patchConfigComponents");
  const app = testApp({ api, snapshot: null });
  return { api, app, applySpy, patchSpy, harness };
}

describe("OpenAI-compatible backend names, picker hosts, and rename", () => {
  it("asks for host-defaulted names when adding two OpenAI-compatible backends and shows both with hosts in the profile picker", async () => {
    const user = userEvent.setup();
    const { app, applySpy } = setupApp();

    const addLocalBackend = async (endpoint: string, customName: string) => {
      const onDone = vi.fn();
      const view = renderIn(
        app,
        <SetupScreen
          initialStep="inference"
          purpose="add-backend"
          provider="local"
          nodeDid={NODE_DID}
          onCancel={vi.fn()}
          onDone={onDone}
        />,
      );
      const endpointInput = await screen.findByLabelText("Endpoint");
      await user.clear(endpointInput);
      await user.type(endpointInput, endpoint);
      await user.click(screen.getByRole("button", { name: "Connect and find models" }));
      const option = (await screen.findAllByRole("option"))[0]!;
      await user.click(option);

      const backendNameInput = await screen.findByTestId("setup-backend-name");
      expect(backendNameInput).toHaveValue(new URL(endpoint).host);
      await user.clear(backendNameInput);
      await user.type(backendNameInput, customName);

      await user.click(screen.getByTestId("setup-save-inference"));
      await waitFor(() => expect(onDone).toHaveBeenCalledTimes(1));
      view.unmount();
    };

    await addLocalBackend("https://opencode.example.com/v1", "OpenCode Go");
    await addLocalBackend("http://gpu-box:8000/v1", "GPU Box");

    const savedBackends = applySpy.mock.calls.flatMap(
      ([req]) => req.document.inference_backends ?? [],
    );
    expect(savedBackends).toHaveLength(2);
    expect(savedBackends[0]).toMatchObject({
      backend_id: "opencode-go",
      name: "OpenCode Go",
      endpoint: "https://opencode.example.com/v1",
    });
    expect(savedBackends[1]).toMatchObject({
      backend_id: "gpu-box",
      name: "GPU Box",
      endpoint: "http://gpu-box:8000/v1",
    });

    const deployment = structuredClone(baseDeployment);
    deployment.inferenceBackends = [
      {
        ...baseDeployment.inferenceBackends[0]!,
        backendId: "opencode-go",
        name: "OpenCode Go",
        providerKind: "OpenAiCompatible",
        endpoint: "https://opencode.example.com/v1",
        models: ["glm-5.4"],
      },
      {
        ...baseDeployment.inferenceBackends[0]!,
        backendId: "gpu-box",
        name: "GPU Box",
        providerKind: "OpenAiCompatible",
        endpoint: "http://gpu-box:8000/v1",
        models: ["qwen-3"],
      },
    ];
    const profile = newProfileDocument(deployment);
    renderIn(
      app,
      <ProfileEditor
        deployment={deployment}
        profile={profile}
        draft={{ onSaved: vi.fn(), onCancel: vi.fn() }}
      />,
    );

    const backendTrigger = await screen.findByRole("combobox", { name: "Backend" });
    await user.click(backendTrigger);
    const listbox = await screen.findByRole("listbox");
    expect(within(listbox).getByText("OpenCode Go")).toBeVisible();
    expect(within(listbox).getByText("opencode.example.com")).toBeVisible();
    expect(within(listbox).getByText("GPU Box")).toBeVisible();
    expect(within(listbox).getByText("gpu-box:8000")).toBeVisible();
  });

  it("shows endpoint hosts in the backends list and renames a backend through patchConfigComponents", async () => {
    const user = userEvent.setup();
    const { app, patchSpy } = setupApp();
    const deployment = structuredClone(baseDeployment);
    deployment.inferenceBackends = [
      {
        ...baseDeployment.inferenceBackends[0]!,
        backendId: "workstation-1",
        name: "Workstation",
        providerKind: "OpenAiCompatible",
        endpoint: "http://workstation-1:8000/v1",
        models: ["llama-3"],
      },
    ];

    renderIn(app, <InferencePanel deployment={deployment} />);

    expect(await screen.findByText("workstation-1:8000")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "More for Workstation" }));
    await user.click(await screen.findByRole("menuitem", { name: "Rename…" }));

    const dialog = await screen.findByRole("dialog", { name: "Rename backend" });
    const input = within(dialog).getByRole("textbox");
    expect(input).toHaveValue("Workstation");
    await user.clear(input);
    await user.type(input, "Studio GPU");
    await user.click(within(dialog).getByRole("button", { name: "Save" }));

    await waitFor(() =>
      expect(patchSpy).toHaveBeenCalledWith({
        nodeDid: deployment.nodeDid,
        patches: [
          {
            collection: "InferenceBackend",
            id: "workstation-1",
            changes: { name: "Studio GPU" },
          },
        ],
      }),
    );
  });

  it("surfaces save warnings returned on DesktopClientSnapshot via toast.warning", async () => {
    const warnSpy = vi.spyOn(toast, "warning");
    const warning =
      "profile opencode-coder: reasoning_effort 'medium' isn't accepted by glm-5.4; it accepts low, high or max";
    const { api, app } = setupApp();
    const baseSnapshot = await api.fetchDesktopSnapshot();
    vi.spyOn(api, "applyConfigComponents").mockResolvedValue({
      ...baseSnapshot,
      warnings: [warning],
    });
    await app.actions.changeConfig("applyConfigComponents", {
      document: { node: { node_did: NODE_DID } },
    });
    expect(warnSpy).toHaveBeenCalledWith(warning);
    warnSpy.mockRestore();
  });
});
