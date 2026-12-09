import { useCallback, useEffect, useState } from "react";

import type {
  CodexLoginResult,
  GoogleLoginResult,
  GrokLoginResult,
} from "@source-inc/gents-desktop-client";
import {
  CODEX_DEFAULT_MODEL,
  CODEX_ENDPOINT,
  GOOGLE_AI_ULTRA_DEFAULT_MODEL,
  GOOGLE_AI_ULTRA_ENDPOINT,
  GROK_DEFAULT_MODEL,
  GROK_ENDPOINT,
  LOCAL_PROBE_URLS,
  OLLAMA_DEFAULT_URL,
  OPENAI_DEFAULT_MODEL,
  OPENAI_ENDPOINT,
  PROVIDER_CODEX,
  PROVIDER_GOOGLE_AI_ULTRA,
  PROVIDER_GROK,
  PROVIDER_OPENAI,
  WIRE_CHAT_COMPLETIONS,
  WIRE_RESPONSES,
  type Detection,
  type WizardStep,
} from "./constants.js";
import {
  persistInferenceBackend,
  type PersistBackendOptions,
} from "./persistBackend.js";
import { resolveTargets } from "./resolveTargets.js";
import type { InferenceSetupOptions } from "./types.js";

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
}: InferenceSetupOptions) {
  const targets = resolveTargets(deployment);
  const [step, setStep] = useState<WizardStep>("choose");
  const [submitting, setSubmitting] = useState(false);
  const [signingIn, setSigningIn] = useState(false);
  const [error, setError] = useState<string | null>(targets.error);
  const [done, setDone] = useState<string | null>(null);
  const [openaiKey, setOpenaiKey] = useState("");
  const [openaiModel, setOpenaiModel] = useState(OPENAI_DEFAULT_MODEL);
  const [localUrl, setLocalUrl] = useState(OLLAMA_DEFAULT_URL);
  const [localModel, setLocalModel] = useState("");
  const [customUrl, setCustomUrl] = useState("");
  const [customModel, setCustomModel] = useState("");
  const [customKey, setCustomKey] = useState("");
  const [detection, setDetection] = useState<Detection>({
    status: "idle",
    url: "",
    models: [],
  });
  const [codexAuthUrl, setCodexAuthUrl] = useState<string | null>(null);
  const [codexResult, setCodexResult] = useState<CodexLoginResult | null>(null);

  useEffect(() => {
    let cancelled = false;
    (async () => {
      setDetection({ status: "probing", url: "", models: [] });
      for (const url of LOCAL_PROBE_URLS) {
        try {
          const result = await onProbeInferenceEndpoint(url);
          if (cancelled) return;
          if (result.reachable && result.models.length > 0) {
            setDetection({ status: "found", url, models: result.models });
            setLocalUrl(url);
            setLocalModel(result.models[0]);
            return;
          }
        } catch {}
      }
      if (!cancelled) setDetection({ status: "none", url: "", models: [] });
    })();
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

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

  function persistBackend(options: PersistBackendOptions) {
    return persistInferenceBackend({
      deployment,
      options,
      onPatchConfigComponents,
    });
  }

  function backendName(fallback: string) {
    return targets.backend?.name ?? targets.backend?.backendId ?? fallback;
  }

  async function submitOpenai() {
    if (!openaiKey.trim() || !openaiModel.trim()) return;
    setSubmitting(true);
    setError(null);
    try {
      await persistBackend({
        name: backendName("OpenAI"),
        providerKind: PROVIDER_OPENAI,
        openaiWireApi: WIRE_RESPONSES,
        endpoint: OPENAI_ENDPOINT,
        modelName: openaiModel.trim(),
        auth: { kind: "api_key", key: openaiKey },
      });
      setDone(`OpenAI · ${openaiModel.trim()}`);
    } catch (caught) {
      setError(String(caught));
    } finally {
      setSubmitting(false);
    }
  }

  async function submitLocal() {
    const url = localUrl.trim();
    const model = localModel.trim();
    if (!url || !model) return;
    setSubmitting(true);
    setError(null);
    try {
      await persistBackend({
        name: backendName("Local server"),
        providerKind: PROVIDER_OPENAI,
        openaiWireApi: WIRE_CHAT_COMPLETIONS,
        endpoint: url,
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

  async function reprobeLocal() {
    const url = localUrl.trim();
    if (!url) return;
    setDetection({ status: "probing", url, models: [] });
    try {
      const result = await onProbeInferenceEndpoint(url);
      if (result.reachable && result.models.length > 0) {
        setDetection({ status: "found", url, models: result.models });
        setLocalModel((current) => current || result.models[0]);
      } else {
        setDetection({ status: "none", url, models: [] });
      }
    } catch {
      setDetection({ status: "none", url, models: [] });
    }
  }

  async function submitCustom() {
    const url = customUrl.trim();
    const model = customModel.trim();
    if (!url || !model) return;
    setSubmitting(true);
    setError(null);
    try {
      await persistBackend({
        name: backendName("Custom backend"),
        providerKind: PROVIDER_OPENAI,
        openaiWireApi: WIRE_CHAT_COMPLETIONS,
        endpoint: url,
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

  async function signInWithGoogle() {
    if (!onGoogleLogin) {
      setError("Google AI Ultra login is not available in this build");
      return;
    }
    setSubmitting(true);
    setSigningIn(true);
    setError(null);
    setGoogleAuthUrl(null);
    let unlisten: (() => void) | undefined;
    try {
      unlisten = await onGoogleLoginUrl?.(setGoogleAuthUrl);
      const result = await onGoogleLogin(deployment.nodeDid);
      setGoogleResult(result);
      await persistBackend({
        name: backendName("Google AI Ultra"),
        providerKind: PROVIDER_GOOGLE_AI_ULTRA,
        endpoint: GOOGLE_AI_ULTRA_ENDPOINT,
        modelName: GOOGLE_AI_ULTRA_DEFAULT_MODEL,
        auth: result.signIn.accountRef
          ? { kind: "node_oauth", account_ref: result.signIn.accountRef }
          : { kind: "node_oauth" },
      });
      setDone(`Google AI Ultra · ${GOOGLE_AI_ULTRA_DEFAULT_MODEL}`);
    } catch (caught) {
      setError(String(caught));
    } finally {
      unlisten?.();
      setGoogleAuthUrl(null);
      setSigningIn(false);
      setSubmitting(false);
    }
  }

  function backToOptions() {
    setError(null);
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
    googleAuthUrl,
    googleAvailable: Boolean(onGoogleLogin),
    googleResult,
    grokAuthUrl,
    grokResult,
    localModel,
    localUrl,
    openaiKey,
    openaiModel,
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
