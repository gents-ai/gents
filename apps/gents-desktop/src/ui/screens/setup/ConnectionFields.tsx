import type { Dispatch } from "react";
import type {
  InferenceAuthMethod,
  InferenceProviderOption,
  ProviderAccountView,
} from "@source-inc/gents-desktop-client";
import { Button } from "@gents/ui/components/button";
import { Input } from "@gents/ui/components/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@gents/ui/components/select";
import { Spinner } from "@gents/ui/components/spinner";
import { useApp } from "@/app/AppContext";
import { PROVIDER_CREDENTIAL_KIND } from "@/lib/providerLogin";
import { ArrowLeftRight } from "lucide-react";
import { Field, IconAction } from "./parts";
import {
  oauthProviderFor,
  type ConnectionDraft,
  type ProviderId,
  type SetupEvent,
  type SetupForm,
} from "./inferenceSetupForm";

const authLabel = (method: InferenceAuthMethod) =>
  ({
    chat_gpt_oauth: "ChatGPT sign-in",
    api_key: "API key",
    claude_oauth: "Claude sign-in",
    grok_oauth: "Grok sign-in",
    google_ai_ultra_oauth: "Sign in with Google (AI Ultra)",
    optional_api_key: "Endpoint + optional key",
  })[method];

export function ConnectionFields({
  form,
  dispatch,
  provider,
  connection,
  option,
  purpose,
  canRetrySave,
  finding,
  ops,
}: {
  form: SetupForm;
  dispatch: Dispatch<SetupEvent>;
  provider: ProviderId;
  connection: ConnectionDraft | undefined;
  option: InferenceProviderOption | undefined;
  purpose: "onboarding" | "add-backend";
  canRetrySave: boolean;
  finding: boolean;
  ops: {
    updateConnection: (
      changes: Partial<ConnectionDraft>,
      options?: { autoSignIn?: boolean },
    ) => void;
    signIn: () => void;
    cancelSignIn: () => void;
    useAnotherAccount: () => void;
    useSavedAccount: (account: ProviderAccountView) => void;
    retrySave: () => void;
    discover: () => void;
  };
}) {
  const { openExternalUrl } = useApp().actions;
  const busy = form.op !== null;
  const accountOp = form.op === "signIn" || form.op === "retrySave" ? form.op : null;
  const { accountLabel, signInHint, authUrl } = form;
  const { signedIn, pendingSave, stored } = form.accounts;
  const connectedAccount = stored.find(
    (account) => account.credentialId === signedIn[provider]?.credentialId,
  );
  const discovery = form.model.discovery;
  const authOptions = option?.authOptions ?? [];
  const oauthProvider = connection ? oauthProviderFor(connection.authMethod) : null;
  const savedAccounts = oauthProvider
    ? stored.filter(
        (account) =>
          account.provider === PROVIDER_CREDENTIAL_KIND[oauthProvider] &&
          account.enabled &&
          !account.pendingSave,
      )
    : [];
  const connectionReady = Boolean(
    connection?.endpoint.trim() &&
    (oauthProvider
      ? signedIn[provider]
      : connection.authMethod === "optional_api_key" || connection.apiKey.trim()),
  );
  return (
    <>
      <div className="grid gap-3 text-sm">
        {connection &&
        authOptions.length > 1 &&
        !(oauthProvider && signedIn[provider]) ? (
          <Field label="Connection method">
            <Select
              items={authOptions.map((option) => ({
                value: option.method,
                label: option.displayName,
              }))}
              disabled={busy}
              value={connection.authMethod}
              onValueChange={(next) => {
                if (!next) return;
                const option = authOptions.find((item) => item.method === next);
                ops.updateConnection(
                  {
                    authMethod: next as InferenceAuthMethod,
                    endpoint: option?.defaultEndpoint ?? connection.endpoint,
                    apiKey: "",
                  },
                  { autoSignIn: true },
                );
              }}
            >
              <SelectTrigger className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {authOptions.map((option) => (
                  <SelectItem key={option.method} value={option.method}>
                    {option.displayName}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </Field>
        ) : null}
        {oauthProvider ? (
          <div className="grid gap-3">
            {signedIn[provider] ? (
              <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
                <p className="min-w-0 truncate">
                  {connectedAccount?.accountId || connectedAccount?.label
                    ? `Connected as ${connectedAccount.accountId || connectedAccount.label}`
                    : "Account connected"}
                </p>
                <IconAction
                  label="Use another account"
                  icon={ArrowLeftRight}
                  disabled={busy}
                  onClick={ops.useAnotherAccount}
                />
              </div>
            ) : (
              <>
                {savedAccounts.map((account) => (
                  <Button
                    key={account.credentialId}
                    variant="outline"
                    disabled={busy}
                    onClick={() => ops.useSavedAccount(account)}
                  >
                    Use saved account: {account.label}
                  </Button>
                ))}
                {purpose === "add-backend" ? (
                  <Field label="Account label">
                    <Input
                      disabled={busy}
                      value={accountLabel}
                      onChange={(event) =>
                        dispatch({ type: "labelEdited", label: event.target.value })
                      }
                      placeholder="Optional, e.g. Work"
                    />
                  </Field>
                ) : null}
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <p className="text-xs text-muted-foreground">
                    {accountOp === "signIn"
                      ? "Finish signing in in your browser."
                      : authOptions.length > 1
                        ? "Sign-in opens in your browser."
                        : authLabel(connection!.authMethod)}
                  </p>
                  <span className="flex gap-2">
                    {accountOp === "signIn" && (
                      <Button variant="outline" onClick={ops.cancelSignIn}>
                        Cancel
                      </Button>
                    )}
                    {accountOp !== "signIn" &&
                      pendingSave[provider] &&
                      canRetrySave && (
                        <Button variant="brand" disabled={busy} onClick={ops.retrySave}>
                          {accountOp === "retrySave" && <Spinner />}
                          {accountOp === "retrySave" ? "Saving…" : "Retry save"}
                        </Button>
                      )}
                    <Button
                      variant={pendingSave[provider] && !busy ? "outline" : "brand"}
                      disabled={busy}
                      onClick={ops.signIn}
                    >
                      {accountOp === "signIn" && <Spinner />}
                      {accountOp === "signIn" ? "Waiting…" : "Sign in"}
                    </Button>
                  </span>
                </div>
                {oauthProvider === "google" ? (
                  <p className="text-xs text-muted-foreground">
                    Google AI Ultra usage via third-party apps is governed by
                    Google&apos;s{" "}
                    <button
                      type="button"
                      className="underline"
                      onClick={() =>
                        void openExternalUrl(
                          "https://ai.google.dev/gemini-api/terms#unpaid-services",
                        )
                      }
                    >
                      Gemini API Unpaid Services Terms
                    </button>
                    .
                  </p>
                ) : null}
              </>
            )}
            {signInHint ? <p className="text-muted-foreground">{signInHint}</p> : null}
            {authUrl ? (
              <button
                type="button"
                className="justify-self-start text-xs underline"
                onClick={() => void openExternalUrl(authUrl)}
              >
                Open the sign-in page
              </button>
            ) : null}
          </div>
        ) : (
          <>
            <Field
              label={
                connection?.authMethod === "optional_api_key"
                  ? "API key (optional)"
                  : "API key"
              }
            >
              <Input
                type="password"
                disabled={busy}
                value={connection?.apiKey ?? ""}
                onChange={(event) =>
                  ops.updateConnection({ apiKey: event.target.value })
                }
                placeholder="Stored only when you save"
              />
            </Field>
            <Field label="Endpoint">
              <Input
                disabled={busy}
                value={connection?.endpoint ?? ""}
                className="font-mono"
                onChange={(event) =>
                  ops.updateConnection({ endpoint: event.target.value })
                }
              />
            </Field>
          </>
        )}
      </div>
      {discovery ? null : oauthProvider ? (
        signedIn[provider] ? (
          finding ? (
            <p
              role="status"
              className="flex items-center gap-2 text-sm text-muted-foreground"
            >
              <Spinner /> Finding models…
            </p>
          ) : (
            <Button variant="outline" disabled={busy} onClick={ops.discover}>
              Find models
            </Button>
          )
        ) : null
      ) : (
        <Button
          variant={connectionReady ? "brand" : "outline"}
          disabled={busy || !connectionReady}
          onClick={ops.discover}
        >
          {finding ? <Spinner /> : null} Connect and find models
        </Button>
      )}
    </>
  );
}
