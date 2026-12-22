import { useState } from "react";
import type { GoogleLoginResult } from "@source-inc/gents-desktop-client";
import * as C from "./constants.js";
import type { PersistBackendOptions } from "./persistBackend.js";
import type { InferenceSetupOptions } from "./types.js";

type GoogleSignInDeps = Pick<InferenceSetupOptions, "onGoogleLogin" | "onGoogleLoginUrl"> & {
  runOAuthSignIn: (
    profileName: string,
    onLogin: (nodeDid: string) => Promise<GoogleLoginResult>,
    onLoginUrl: InferenceSetupOptions["onGoogleLoginUrl"],
    setAuthUrl: (url: string | null) => void,
    setResult: (result: GoogleLoginResult) => void,
    options: PersistBackendOptions,
    doneLabel: string,
  ) => Promise<void>;
  profileNameFor: (model: string, fallbackBackend: string) => string;
  backendName: (fallback: string) => string;
  setError: (error: string) => void;
};

export function useGoogleSignIn({
  onGoogleLogin,
  onGoogleLoginUrl,
  runOAuthSignIn,
  profileNameFor,
  backendName,
  setError,
}: GoogleSignInDeps) {
  const [googleAuthUrl, setGoogleAuthUrl] = useState<string | null>(null);
  const [googleResult, setGoogleResult] = useState<GoogleLoginResult | null>(null);

  async function signInWithGoogle() {
    if (!onGoogleLogin) {
      setError("Google AI Ultra login is not available in this build");
      return;
    }
    const profileName = profileNameFor(C.GOOGLE_AI_ULTRA_DEFAULT_MODEL, "Google AI Ultra");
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

  return { googleAuthUrl, googleAvailable: Boolean(onGoogleLogin), googleResult, signInWithGoogle };
}
