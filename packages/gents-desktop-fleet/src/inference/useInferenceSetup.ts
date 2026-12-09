import { useCallback, useEffect, useState } from "react";

import {
  defaultBackendNameForEndpoint,
  defaultInferenceProfileName,
  type CodexLoginResult,
  type GoogleLoginResult,
  type GrokLoginResult,
} from "@source-inc/gents-desktop-client";
import * as C from "./constants.js";
import type { WizardStep } from "./constants.js";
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
  onGoogleLogin,
  onCancelGoogleLogin,
  onGoogleLoginUrl,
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
  const [profileNameOverride, setProfileNameOverride] = useState<string | null>(null);
  const [backendNameOverride, setBackendNameOverride] = useState<string | null>(null);
  const [openaiKey, setOpenaiKey] = useState("");
  const [openaiModel, setOpenaiModel] = useState(C.OPENAI_DEFAULT_MODEL);
  const [customUrl, setCustomUrl] = useState("");
  const [customModel, setCustomModel] = useState("");
  const [customKey, setCustomKey] = useState("");
  const [codexAuthUrl, setCodexAuthUrl] = useState<string | null>(null);
  const [codexResult, setCodexResult] = useState<CodexLoginResult | null>(null);

  const [grokAuthUrl, setGrokAuthUrl] = useState<string | null>(null);
  const [grokResult, setGrokResult] = useState<GrokLoginResult | null>(null);
  const [googleAuthUrl, setGoogleAuthUrl] = useState<string | null>(null);
  const [googleResult, setGoogleResult] = useState<GoogleLoginResult | null>(
    null,
  );

  const cancelAndClose = useCallback(() => {
    if (signingIn) {
      void Promise.resolve(onCancelCodexLogin?.()).catch(() => {});
      void Promise.resolve(onCancelGrokLogin?.()).catch(() => {});
      void Promise.resolve(onCancelGoogleLogin?.()).catch(() => {});
    }
    onClose();
  }, [
    signingIn,
    onCancelCodexLogin,
    onCancelGrokLogin,
    onCancelGoogleLogin,
    onClose,
  ]);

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

  function backendName(fallback: string, endpoint?: string) {
    if (backendNameOverride !== null) return backendNameOverride;
    return (
      targets.backend?.name ??
      targets.backend?.backendId ??
      (endpoint ? defaultBackendNameForEndpoint(endpoint, fallback) : fallback)
    );
  }

  function profileNameFor(
    model: string,
    fallbackBackend: string,
    endpoint?: string,
  ) {
    if (profileNameOverride !== null) return profileNameOverride;
    const modelName = model.trim();
    if (!modelName) return "";
    return defaultInferenceProfileName(
      backendName(fallbackBackend, endpoint),
      modelName,
    );
  }

  async function runSubmit(options: PersistBackendOptions, doneLabel: string) {
    setSubmitting(true);
    setError(null);
    try {
      await persistBackend(options);
      setDone(doneLabel);
    } catch (caught) {
      setError(String(caught));
    } finally {
      setSubmitting(false);
    }
  }

  async function submitOpenai() {
    const model = openaiModel.trim();
    const profileName = profileNameFor(model, "OpenAI");
    if (!openaiKey.trim() || !model || !profileName.trim()) return;
    await runSubmit(
      {
        name: backendName("OpenAI"),
        providerKind: C.PROVIDER_OPENAI,
        openaiWireApi: C.WIRE_RESPONSES,
        endpoint: C.OPENAI_ENDPOINT,
        profileName,
        modelName: model,
        auth: { kind: "api_key", key: openaiKey },
      },
      `OpenAI · ${model}`,
    );
  }

  async function submitOpenAiCompat(
    rawUrl: string,
    rawModel: string,
    fallbackBackend: string,
    apiKey?: string,
  ) {
    const url = rawUrl.trim();
    const model = rawModel.trim();
    const resolvedBackendName = backendName(fallbackBackend, url).trim();
    const profileName = profileNameFor(model, fallbackBackend, url);
    if (!url || !model || !resolvedBackendName || !profileName.trim()) return;
    await runSubmit(
      {
        name: resolvedBackendName,
        providerKind: C.PROVIDER_OPENAI,
        openaiWireApi: C.WIRE_CHAT_COMPLETIONS,
        endpoint: url,
        profileName,
        modelName: model,
        auth: apiKey?.trim()
          ? { kind: "api_key", key: apiKey }
          : { kind: "unauthenticated" },
      },
      `${url} · ${model}`,
    );
  }

  const submitLocal = () =>
    submitOpenAiCompat(localUrl, localModel, "Local server");

  const submitCustom = () =>
    submitOpenAiCompat(customUrl, customModel, "Custom backend", customKey);

  async function runOAuthSignIn<T>(
    profileName: string,
    onLogin: (nodeDid: string) => Promise<T>,
    onLoginUrl: ((listener: (url: string | null) => void) => Promise<() => void> | (() => void)) | undefined,
    setAuthUrl: (url: string | null) => void,
    setResult: (result: T) => void,
    options: PersistBackendOptions,
    doneLabel: string,
  ) {
    if (!profileName.trim()) return;
    setSubmitting(true);
    setSigningIn(true);
    setError(null);
    setAuthUrl(null);
    let unlisten: (() => void) | undefined;
    try {
      unlisten = await onLoginUrl?.(setAuthUrl);
      setResult(await onLogin(deployment.nodeDid));
      await persistBackend(options);
      setDone(doneLabel);
    } catch (caught) {
      setError(String(caught));
    } finally {
      unlisten?.();
      setAuthUrl(null);
      setSigningIn(false);
      setSubmitting(false);
    }
  }

  async function signInWithChatGpt() {
    const profileName = profileNameFor(C.CODEX_DEFAULT_MODEL, "ChatGPT / Codex");
    await runOAuthSignIn(
      profileName,
      onCodexLogin,
      onCodexLoginUrl,
      setCodexAuthUrl,
      setCodexResult,
      {
        name: backendName("ChatGPT / Codex"),
        providerKind: C.PROVIDER_CODEX,
        endpoint: C.CODEX_ENDPOINT,
        profileName,
        modelName: C.CODEX_DEFAULT_MODEL,
        auth: { kind: "node_oauth" },
      },
      `ChatGPT / Codex · ${C.CODEX_DEFAULT_MODEL}`,
    );
  }

  async function signInWithGrok() {
    if (!onGrokLogin) {
      setError("Grok login is not available in this build");
      return;
    }
    const profileName = profileNameFor(C.GROK_DEFAULT_MODEL, "Grok subscription");
    await runOAuthSignIn(
      profileName,
      onGrokLogin,
      onGrokLoginUrl,
      setGrokAuthUrl,
      setGrokResult,
      {
        name: backendName("Grok subscription"),
        providerKind: C.PROVIDER_GROK,
        endpoint: C.GROK_ENDPOINT,
        profileName,
        modelName: C.GROK_DEFAULT_MODEL,
        auth: { kind: "node_oauth" },
      },
      `Grok · ${C.GROK_DEFAULT_MODEL}`,
    );
  }

  async function signInWithGoogle() {
    if (!onGoogleLogin) {
      setError("Google AI Ultra login is not available in this build");
      return;
    }
    const profileName = profileNameFor(
      C.GOOGLE_AI_ULTRA_DEFAULT_MODEL,
      "Google AI Ultra",
    );
    await runOAuthSignIn(
      profileName,
      onGoogleLogin,
      onGoogleLoginUrl,
      setGoogleAuthUrl,
      setGoogleResult,
      {
        name: backendName("Google AI Ultra"),
        providerKind: C.PROVIDER_GOOGLE_AI_ULTRA,
        endpoint: C.GOOGLE_AI_ULTRA_ENDPOINT,
        profileName,
        modelName: C.GOOGLE_AI_ULTRA_DEFAULT_MODEL,
        auth: { kind: "node_oauth" },
      },
      `Google AI Ultra · ${C.GOOGLE_AI_ULTRA_DEFAULT_MODEL}`,
    );
  }

  function backToOptions() {
    setError(null);
    setBackendNameOverride(null);
    setProfileNameOverride(null);
    setSavedProfile(null);
    setStep("choose");
  }

  return {
    backendNameFor: backendName,
    codexAuthUrl,
    codexResult,
    customKey,
    customModel,
    customUrl,
    detection,
    done,
    error,
    googleAuthUrl,
    googleAvailable: Boolean(onGoogleLogin),
    googleResult,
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
    setBackendName: setBackendNameOverride,
    setProfileName: setProfileNameOverride,
    setStep,
    signInWithChatGpt,
    signInWithGoogle,
    signInWithGrok,
    submitCustom,
    submitLocal,
    submitOpenai,
  };
}

export type InferenceSetupController = ReturnType<typeof useInferenceSetup>;
