import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
}));

import { InferenceSetupWizard } from "../../../packages/gents-desktop-fleet/src/InferenceSetupWizard";
import { deployment } from "./config-panel-wiring/fixtures";

function renderWizard(
  overrides: Partial<Parameters<typeof InferenceSetupWizard>[0]> = {},
) {
  const props = {
    deployment: {
      ...deployment,
      inferenceProfiles: [
        {
          node_did: deployment.nodeDid,
          profile_id: "profile-a",
          backend_id: "backend-a",
          model_name: "initial",
        },
      ],
    },
    onClose: vi.fn(),
    onPatchConfigComponents: vi.fn(async () => undefined),
    onProbeInferenceEndpoint: vi.fn(async () => ({ reachable: false, models: [] })),
    onCodexLogin: vi.fn(async () => ({
      docId: "doc-1",
      credentialId: "chatgpt-codex:did:key:z6MkAgent",
      nodeDid: "did:key:z6MkAgent",
      provider: "chatgpt-codex",
      accountId: "acct-1",
      chatgptPlanType: "plus",
      isFedramp: false,
      accessTokenExpiresAt: "2026-08-01T00:00:00Z",
      enabled: true,
      signIn: {
        result: "added" as const,
        label: "Personal",
        accountRef: null,
        hint: null,
      },
    })),
    ...overrides,
  };
  const view = render(<InferenceSetupWizard {...props} />);
  return {
    ...props,
    changeNode: (next: typeof deployment) =>
      view.rerender(<InferenceSetupWizard {...props} deployment={next} />),
  };
}

describe("InferenceSetupWizard", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("updates OpenAI connection and selected profile model atomically", async () => {
    const props = renderWizard();

    fireEvent.click(screen.getByTestId("inference-option-openai"));
    fireEvent.change(screen.getByTestId("inference-openai-key"), {
      target: { value: "sk-test" },
    });
    fireEvent.change(screen.getByTestId("inference-openai-model"), {
      target: { value: "gpt-5.4-mini" },
    });
    expect(screen.getByTestId("inference-profile-name")).toHaveValue(
      "Backend A · gpt-5.4-mini",
    );
    fireEvent.click(screen.getByTestId("inference-openai-save"));

    await waitFor(() => {
      expect(props.onPatchConfigComponents).toHaveBeenCalledWith({
        nodeDid: deployment.nodeDid,
        patches: [
          {
            collection: "InferenceBackend",
            id: "backend-a",
            changes: expect.objectContaining({
              provider_kind: "OpenAiCompatible",
              openai_wire_api: "responses",
              endpoint: "https://api.openai.com/v1",
              auth: { kind: "api_key", key: "sk-test" },
              enabled: true,
            }),
          },
          {
            collection: "InferenceProfile",
            id: "profile-a",
            changes: {
              display_name: "Backend A · gpt-5.4-mini",
              model_name: "gpt-5.4-mini",
            },
          },
        ],
      });
    });
    expect(props.onPatchConfigComponents).toHaveBeenCalledTimes(1);
  });

  it("leaves remote server settings manual without probing this computer", () => {
    const props = renderWizard({ deployment: { ...deployment, local: false } });
    fireEvent.click(screen.getByTestId("inference-option-local"));
    expect(props.onProbeInferenceEndpoint).not.toHaveBeenCalled();
    expect(screen.queryByRole("button", { name: "Detect" })).toBeNull();
    expect(screen.getByTestId("inference-local-model").tagName).toBe("INPUT");
  });

  it("clears local discoveries on route changes and resets drafts only for another node", async () => {
    const wizard = renderWizard({
      onProbeInferenceEndpoint: vi.fn(async () => ({
        reachable: true,
        models: ["demo"],
      })),
    });
    fireEvent.click(screen.getByTestId("inference-option-local"));
    await screen.findByDisplayValue("demo");
    const remote = { ...deployment, local: false };
    wizard.changeNode(remote);
    expect(screen.getByTestId("inference-local-model")).toHaveValue("");
    fireEvent.change(screen.getByTestId("inference-local-model"), {
      target: { value: "custom" },
    });
    wizard.changeNode(deployment);
    await screen.findByRole("button", { name: "Detect" });
    expect(screen.getByTestId("inference-local-model")).toHaveValue("custom");
    fireEvent.click(screen.getByTestId("inference-local-save"));
    await waitFor(() =>
      expect(wizard.onPatchConfigComponents).toHaveBeenCalledWith(
        expect.objectContaining({
          patches: expect.arrayContaining([
            expect.objectContaining({
              changes: expect.objectContaining({ model_name: "custom" }),
            }),
          ]),
        }),
      ),
    );
    wizard.changeNode({ ...remote, nodeDid: "did:other" });
    fireEvent.click(screen.getByTestId("inference-option-local"));
    expect(screen.getByTestId("inference-local-model")).toHaveValue("");
  });

  it("detects a server on a local deployment", async () => {
    const props = renderWizard({
      onProbeInferenceEndpoint: vi.fn(async () => ({
        reachable: true,
        models: ["demo"],
      })),
    });
    fireEvent.click(screen.getByTestId("inference-option-local"));
    await screen.findByDisplayValue("demo");
    expect(props.onProbeInferenceEndpoint).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("button", { name: "Detect" })).toBeTruthy();
  });

  it("writes a chat-completions backend for a local server", async () => {
    const props = renderWizard({ onOpenProfile: vi.fn() });

    fireEvent.click(screen.getByTestId("inference-option-local"));
    fireEvent.change(screen.getByTestId("inference-local-url"), {
      target: { value: "http://127.0.0.1:11434/v1" },
    });
    fireEvent.change(screen.getByTestId("inference-local-model"), {
      target: { value: "llama-x" },
    });
    const profileName = screen.getByTestId("inference-profile-name");
    expect(profileName).toHaveValue("Backend A · llama-x");
    fireEvent.change(profileName, { target: { value: "Workstation" } });
    fireEvent.click(screen.getByTestId("inference-local-save"));

    await waitFor(() => {
      expect(props.onPatchConfigComponents).toHaveBeenCalledWith({
        nodeDid: deployment.nodeDid,
        patches: [
          {
            collection: "InferenceBackend",
            id: "backend-a",
            changes: expect.objectContaining({
              provider_kind: "OpenAiCompatible",
              openai_wire_api: "chat_completions",
              endpoint: "http://127.0.0.1:11434/v1",
              auth: { kind: "unauthenticated" },
            }),
          },
          {
            collection: "InferenceProfile",
            id: "profile-a",
            changes: { display_name: "Workstation", model_name: "llama-x" },
          },
        ],
      });
    });
    await waitFor(() => {
      const saved = screen.getByTestId("inference-saved-profile");
      expect(saved).toHaveTextContent("Workstation");
      expect(saved).toHaveTextContent("llama-x");
    });
    fireEvent.click(screen.getByTestId("inference-open-profile"));
    expect(props.onOpenProfile).toHaveBeenCalledWith("profile-a");
  });

  it("signs in with ChatGPT before writing the Codex backend", async () => {
    const props = renderWizard();

    fireEvent.click(screen.getByTestId("inference-option-codex"));
    fireEvent.click(screen.getByTestId("inference-codex-signin"));

    await waitFor(() => {
      expect(props.onPatchConfigComponents).toHaveBeenCalledWith({
        nodeDid: deployment.nodeDid,
        patches: [
          {
            collection: "InferenceBackend",
            id: "backend-a",
            changes: expect.objectContaining({
              provider_kind: "ChatGptCodex",
              endpoint: "https://chatgpt.com/backend-api/codex",
              auth: { kind: "node_oauth" },
            }),
          },
          {
            collection: "InferenceProfile",
            id: "profile-a",
            changes: {
              display_name: "Backend A · gpt-6-astra",
              model_name: "gpt-6-astra",
            },
          },
        ],
      });
    });
    expect(props.onCodexLogin).toHaveBeenCalledWith("did:key:z6MkAgent");
    const loginOrder = vi.mocked(props.onCodexLogin).mock.invocationCallOrder[0]!;
    const saveOrder = vi.mocked(props.onPatchConfigComponents).mock
      .invocationCallOrder[0]!;
    expect(loginOrder).toBeLessThan(saveOrder);
  });
});
