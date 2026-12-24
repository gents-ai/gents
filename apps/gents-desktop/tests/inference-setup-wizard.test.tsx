import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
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
  render(<InferenceSetupWizard {...props} />);
  return props;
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

  it("offers Google only with its login, and signs in before writing the Google AI Ultra backend", async () => {
    renderWizard();
    expect(screen.queryByTestId("inference-option-google")).not.toBeInTheDocument();
    cleanup();

    const onGoogleLogin = vi.fn(async (nodeDid: string) => ({
      docId: "doc-google",
      credentialId: "credential-google",
      nodeDid,
      provider: "google-ai-ultra",
      accessTokenExpiresAt: "2026-08-01T00:00:00Z",
      enabled: true,
      signIn: {
        result: "added" as const,
        label: "Personal",
        accountRef: null,
        hint: null,
      },
    }));
    const props = renderWizard({ onGoogleLogin });
    fireEvent.click(screen.getByTestId("inference-option-google"));
    fireEvent.click(screen.getByTestId("inference-google-signin"));

    await waitFor(() => {
      expect(props.onPatchConfigComponents).toHaveBeenCalledWith({
        nodeDid: deployment.nodeDid,
        patches: [
          {
            collection: "InferenceBackend",
            id: "backend-a",
            changes: expect.objectContaining({
              provider_kind: "GoogleAiUltra",
              endpoint: "https://generativelanguage.googleapis.com/v1beta",
              auth: { kind: "node_oauth" },
            }),
          },
          {
            collection: "InferenceProfile",
            id: "profile-a",
            changes: {
              display_name: "Backend A · gemini-4-hydrogen",
              model_name: "gemini-4-hydrogen",
            },
          },
        ],
      });
    });
    expect(onGoogleLogin).toHaveBeenCalledWith("did:key:z6MkAgent");
    expect(onGoogleLogin.mock.invocationCallOrder[0]!).toBeLessThan(
      vi.mocked(props.onPatchConfigComponents).mock.invocationCallOrder[0]!,
    );
  });

  it("cancels a Google sign-in under way through its cancel command", async () => {
    const props = renderWizard({
      onGoogleLogin: vi.fn(() => new Promise<never>(() => {})),
      onCancelGoogleLogin: vi.fn(async () => undefined),
    });
    fireEvent.click(screen.getByTestId("inference-option-google"));
    fireEvent.click(screen.getByTestId("inference-google-signin"));
    fireEvent.click(await screen.findByTestId("inference-google-cancel"));

    expect(props.onCancelGoogleLogin).toHaveBeenCalledTimes(1);
    expect(props.onClose).toHaveBeenCalledTimes(1);
    expect(props.onPatchConfigComponents).not.toHaveBeenCalled();
  });
});
