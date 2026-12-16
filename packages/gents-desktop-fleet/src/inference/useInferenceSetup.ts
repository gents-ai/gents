import { useCallback, useEffect, useState } from "react";

import { defaultInferenceProfileName } from "@source-inc/gents-desktop-client";
import type {
  CodexLoginResult,
  GrokLoginResult,
} from "@source-inc/gents-desktop-client";
import {
  CODEX_DEFAULT_MODEL,
  CODEX_ENDPOINT,
  GROK_DEFAULT_MODEL,
  GROK_ENDPOINT,
  OPENAI_DEFAULT_MODEL,
  OPENAI_ENDPOINT,
  PROVIDER_CODEX,
  PROVIDER_GROK,
  PROVIDER_OPENAI,
  WIRE_CHAT_COMPLETIONS,
  WIRE_RESPONSES,
  type WizardStep,
} from "./constants.js";
import {
  persistInferenceBackend,
  type PersistBackendOptions,
} from "./persistBackend.js";
import { resolveTargets } from "./resolveTargets.js";
import type { InferenceSetupOptions } from "./types.js";
import { useLocalDetection } from "./useLocalDetection.js";

export type { InferenceSetupOptions } from "./types.js";

export function useInferenceSetup({
  deployment,
  onClose,
  onPatchConfigComponents,
  onProbeInferenceEndpoint,
  onCodexLogin,
  onCancelCodexLogin,
  onCodexLoginUrl,
  onGrokLogin,
  onCancelGrokLogin,
  onGrokLoginUrl,
  onOpenProfile,
}: InferenceSetupOptions) {
  const targets = resolveTargets(deployment);
  const {
    detection,
    localModel,
    localUrl,
    reprobeLocal,
    setLocalModel,
    setLocalUrl,
  } = useLocalDetection(onProbeInferenceEndpoint);
  const [step, setStep] = useState<WizardStep>("choose");
  const [submitting, setSubmitting] = useState(false);
  const [signingIn, setSigningIn] = useState(false);
  const [error, setError] = useState<string | null>(targets.error);
  const [done, setDone] = useState<string | null>(null);
  const [savedProfile, setSavedProfile] = useState<{
    profileId: string;
    displayName: string;
    modelName: string;
  } | null>(null);
  const [profileNameOverride, setProfileNameOverride] = useState<string | null>(
    null,
  );
  const [openaiKey, setOpenaiKey] = useState("");
  const [openaiModel, setOpenaiModel] = useState(OPENAI_DEFAULT_MODEL);
  const [customUrl, setCustomUrl] = useState("");
  const [customModel, setCustomModel] = useState("");
  const [customKey, setCustomKey] = useState("");
  const [codexAuthUrl, setCodexAuthUrl] = useState<string | null>(null);
  const [codexResult, setCodexResult] = useState<CodexLoginResult | null>(null);

  const [grokAuthUrl, setGrokAuthUrl] = useState<string | null>(null);
  const [grokResult, setGrokResult] = useState<GrokLoginResult | null>(null);

  const cancelAndClose = useCallback(() => {
    if (signingIn) {
      void Promise.resolve(onCancelCodexLogin?.()).catch(() => {});
      void Promise.resolve(onCancelGrokLogin?.()).catch(() => {});
    }
    onClose();
  }, [signingIn, onCancelCodexLogin, onCancelGrokLogin, onClose]);

  useEffect(() => {
    const handler = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape") cancelAndClose();
    };
    document.addEventListener("keydown", handler);
    return () => document.removeEventListener("keydown", handler);
  }, [cancelAndClose]);

  async function persistBackend(options: PersistBackendOptions) {
    const saved = await persistInferenceBackend({
      deployment,
      options,
      onPatchConfigComponents,
    });
    setSavedProfile({
      profileId: saved.profileId,
      displayName: options.profileName,
      modelName: options.modelName,
    });
    return saved;
  }

  function backendName(fallback: string) {
    return targets.backend?.name ?? targets.backend?.backendId ?? fallback;
  }

  function profileNameFor(model: string, fallbackBackend: string) {
    if (profileNameOverride !== null) return profileNameOverride;
    const modelName = model.trim();
    if (!modelName) return "";
    return defaultInferenceProfileName(backendName(fallbackBackend), modelName);
  }

  async function submitOpenai() {
    const model = openaiModel.trim();
    const profileName = profileNameFor(model, "OpenAI");
    if (!openaiKey.trim() || !model || !profileName.trim()) return;
    setSubmitting(true);
    setError(null);
    try {
      await persistBackend({
        name: backendName("OpenAI"),
        providerKind: PROVIDER_OPENAI,
        openaiWireApi: WIRE_RESPONSES,
        endpoint: OPENAI_ENDPOINT,
        profileName,
        modelName: model,
        auth: { kind: "api_key", key: openaiKey },
      });
      setDone(`OpenAI · ${model}`);
    } catch (caught) {
      setError(String(caught));
    } finally {
      setSubmitting(false);
    }
  }

  async function submitLocal() {
    const url = localUrl.trim();
    const model = localModel.trim();
    const profileName = profileNameFor(model, "Local server");
    if (!url || !model || !profileName.trim()) return;
    setSubmitting(true);
    setError(null);
    try {
      await persistBackend({
        name: backendName("Local server"),
        providerKind: PROVIDER_OPENAI,
        openaiWireApi: WIRE_CHAT_COMPLETIONS,
        endpoint: url,
        profileName,
        modelName: model,
        auth: { kind: "unauthenticated" },
      });
      setDone(`${url} · ${model}`);
    } catch (caught) {
      setError(String(caught));
    } finally {
      setSubmitting(false);
    }
  }

  async function submitCustom() {
    const url = customUrl.trim();
    const model = customModel.trim();
    const profileName = profileNameFor(model, "Custom backend");
    if (!url || !model || !profileName.trim()) return;
    setSubmitting(true);
    setError(null);
    try {
      await persistBackend({
        name: backendName("Custom backend"),
        providerKind: PROVIDER_OPENAI,
        openaiWireApi: WIRE_CHAT_COMPLETIONS,
        endpoint: url,
        profileName,
        modelName: model,
        auth: customKey.trim()
          ? { kind: "api_key", key: customKey }
          : { kind: "unauthenticated" },
      });
      setDone(`${url} · ${model}`);
    } catch (caught) {
      setError(String(caught));
    } finally {
      setSubmitting(false);
    }
  }

  async function signInWithChatGpt() {
    const profileName = profileNameFor(CODEX_DEFAULT_MODEL, "ChatGPT / Codex");
    if (!profileName.trim()) return;
    setSubmitting(true);
    setSigningIn(true);
    setError(null);
    setCodexAuthUrl(null);
    let unlisten: (() => void) | undefined;
    try {
      unlisten = await onCodexLoginUrl?.(setCodexAuthUrl);
      const result = await onCodexLogin(deployment.nodeDid);
      setCodexResult(result);
      await persistBackend({
        name: backendName("ChatGPT / Codex"),
        providerKind: PROVIDER_CODEX,
        endpoint: CODEX_ENDPOINT,
        profileName,
        modelName: CODEX_DEFAULT_MODEL,
        auth: { kind: "node_oauth" },
      });
      setDone(`ChatGPT / Codex · ${CODEX_DEFAULT_MODEL}`);
    } catch (caught) {
      setError(String(caught));
    } finally {
      unlisten?.();
      setCodexAuthUrl(null);
      setSigningIn(false);
      setSubmitting(false);
    }
  }

  async function signInWithGrok() {
    if (!onGrokLogin) {
      setError("Grok login is not available in this build");
      return;
    }
    const profileName = profileNameFor(GROK_DEFAULT_MODEL, "Grok subscription");
    if (!profileName.trim()) return;
    setSubmitting(true);
    setSigningIn(true);
    setError(null);
    setGrokAuthUrl(null);
    let unlisten: (() => void) | undefined;
    try {
      unlisten = await onGrokLoginUrl?.(setGrokAuthUrl);
      const result = await onGrokLogin(deployment.nodeDid);
      setGrokResult(result);
      await persistBackend({
        name: backendName("Grok subscription"),
        providerKind: PROVIDER_GROK,
        endpoint: GROK_ENDPOINT,
        profileName,
        modelName: GROK_DEFAULT_MODEL,
        auth: { kind: "node_oauth" },
      });
      setDone(`Grok · ${GROK_DEFAULT_MODEL}`);
    } catch (caught) {
      setError(String(caught));
    } finally {
      unlisten?.();
      setGrokAuthUrl(null);
      setSigningIn(false);
      setSubmitting(false);
    }
  }

  function backToOptions() {
    setError(null);
    setProfileNameOverride(null);
    setSavedProfile(null);
    setStep("choose");
  }

  return {
    codexAuthUrl,
    codexResult,
    customKey,
    customModel,
    customUrl,
    detection,
    done,
    error,
    grokAuthUrl,
    grokResult,
    localModel,
    localUrl,
    openProfile: onOpenProfile,
    openaiKey,
    openaiModel,
    profileNameFor,
    savedProfile,
    signingIn,
    step,
    submitting,
    backToOptions,
    cancelAndClose,
    reprobeLocal,
    setCustomKey,
    setCustomModel,
    setCustomUrl,
    setLocalModel,
    setLocalUrl,
    setOpenaiKey,
    setOpenaiModel,
    setProfileName: setProfileNameOverride,
    setStep,
    signInWithChatGpt,
    signInWithGrok,
    submitCustom,
    submitLocal,
    submitOpenai,
  };
}

export type InferenceSetupController = ReturnType<typeof useInferenceSetup>;
