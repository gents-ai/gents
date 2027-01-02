import { useEffect, useMemo, useReducer, useRef, useState } from "react";
import { ArrowLeft, KeyRound, Orbit, Server, Sparkles } from "lucide-react";
import type { DesktopClientSnapshot } from "@source-inc/gents-desktop-client";
import { DEFAULT_NODE_NAME } from "@source-inc/gents-desktop-fleet";
import { newestWins } from "@/lib/reads";
import { Button } from "@gents/ui/components/button";
import { Spinner } from "@gents/ui/components/spinner";
import { cn } from "@gents/ui/lib/utils";
import { ManagedServerWaitNotice } from "./StartupProgress";
import { supportsLocalManagedServer } from "@/lib/shellPlatform";
import {
  CREDENTIAL_NOT_SAVED,
  PROVIDER_CREDENTIAL_KIND,
  type OauthProvider,
} from "@/ui/lib/providerLogin";
import { bridgeErrorCode, setupErrorMessage } from "@/lib/setupErrors";
import { isLocalNode } from "@/ui/lib/firstRun";
import {
  currentInferenceDiscovery,
  inferenceDiscoveryKey,
} from "@/ui/lib/providerDiscovery";
import {
  buildInferenceSetupPlan,
  resolveSetupBackendIdentity,
} from "@/ui/lib/inferenceSetupPersistence";
import { validateInferenceSettings } from "@/ui/screens/inference/InferenceModelControls";
import { useApp } from "@/ui/app/AppContext";
import { useBootstrap, useSelectedNode } from "@/ui/hooks/useClient";
import { useFleet } from "@/ui/hooks/useFleet";
import { nodeOf } from "@/hooks/fleetStore";
import { Frame, Nav, Option, Title } from "./parts";
import { ConnectionFields } from "./ConnectionFields";
import { ModelChoice } from "./ModelChoice";
import { useSetupCatalog } from "@/ui/hooks/useProviders";
import {
  connectionDefaults,
  initialSetupForm,
  oauthProviderFor,
  setupBackendName,
  setupProfileName,
  setupFormReducer,
  type ConnectionDraft,
  type ProviderId,
} from "./inferenceSetupForm";

const SAVE_CONFIRMATION_TIMEOUT_MS = 15_000;

export const PROVIDER_VISUALS: Record<
  ProviderId,
  { icon: typeof Server; logo: string }
> = {
  openai: { icon: KeyRound, logo: "/logos/openai.svg" },
  anthropic: { icon: Sparkles, logo: "/logos/claude.svg" },
  grok: { icon: Orbit, logo: "/logos/grok.svg" },
  local: { icon: Server, logo: "/logos/ollama.svg" },
  openrouter: { icon: KeyRound, logo: "/logos/openrouter.svg" },
};

const PROVIDER_IDS: ReadonlySet<string> = new Set(Object.keys(PROVIDER_VISUALS));
export const isProviderId = (value: string): value is ProviderId =>
  PROVIDER_IDS.has(value);

const notAdded = (label: string) =>
  `This sign-in refreshed the account stored as ${label}. No account was added.`;

export function InferenceSetup({
  onDone,
  purpose,
  nodeDid,
  onCancel,
  onBack,
  checkRuntime,
  provider: fixedProvider,
}: {
  onDone: (snapshot: DesktopClientSnapshot) => void;
  purpose: "onboarding" | "add-backend";
  nodeDid?: string;
  onCancel?: () => void;
  onBack?: () => void;
  checkRuntime: boolean;
  provider?: ProviderId;
}) {
  const bootstrap = useBootstrap();
  const { stores, actions } = useApp();
  const { changeConfig } = actions;
  const selectedNode = useSelectedNode();
  const allowLocal = supportsLocalManagedServer();
  const [form, dispatch] = useReducer(
    setupFormReducer,
    fixedProvider,
    initialSetupForm,
  );
  const managedWait = stores.localServer.use.wait();
  const { catalog, error: catalogFailure, retry: retryCatalog } = useSetupCatalog();
  const busy = form.op !== null;
  const { error, runtimeGate, accountLabel } = form;
  const { signedIn, pendingSave, stored: storedAccounts } = form.accounts;
  const {
    discovery,
    name: model,
    recommendation: selectedRecommendation,
    settings,
  } = form.model;
  const resumed = catalog?.providers.find(
    (option) => signedIn[option.id] || pendingSave[option.id],
  )?.id;
  const [resumedPin, setResumedPin] = useState<ProviderId | null>(null);
  useEffect(() => {
    if (resumed && !resumedPin) setResumedPin(resumed);
  }, [resumed, resumedPin]);
  const chosen: ProviderId | null = form.provider ?? resumedPin ?? resumed ?? null;
  const provider: ProviderId = chosen ?? catalog?.providers[0]?.id ?? "openai";
  const providerOption = catalog?.providers.find((option) => option.id === provider);
  const edited = form.connections[provider];
  const connection = useMemo(
    () => edited ?? (providerOption ? connectionDefaults(providerOption) : undefined),
    [edited, providerOption],
  );
  const oauthAccountRef =
    connection && oauthProviderFor(connection.authMethod)
      ? (signedIn[provider]?.accountRef ?? null)
      : null;
  const [accountReads] = useState(newestWins);
  const setupNodeDid = nodeDid ?? selectedNode?.nodeDid;
  const setupNodeDidRef = useRef(setupNodeDid);
  setupNodeDidRef.current = setupNodeDid;
  const discoveryRevision = useRef(0);
  const autoDiscovered = useRef("");
  const setupDeployment = useFleet((s) => nodeOf(s, setupNodeDid));
  const local = setupDeployment && isLocalNode(setupDeployment, bootstrap?.initNodeDid);
  const requiresManagedRuntime = Boolean(
    checkRuntime && allowLocal && actions.localServerOffers.status && local,
  );
  const runtimeFallbackName = bootstrap?.initNodeName?.trim() || DEFAULT_NODE_NAME;
  const checkManagedRuntime = async () => {
    dispatch({ type: "runtimeGate", gate: "checking" });
    try {
      await actions.ensureLocalServerServing(runtimeFallbackName);
      dispatch({ type: "runtimeGate", gate: "ready" });
      if (setupNodeDidRef.current) void observeAccounts(setupNodeDidRef.current);
    } catch (cause) {
      dispatch({
        type: "runtimeGate",
        gate: "unavailable",
        error: setupErrorMessage(cause),
      });
    }
  };
  useEffect(() => {
    if (!requiresManagedRuntime || runtimeGate !== "idle") return;
    void checkManagedRuntime();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [requiresManagedRuntime, runtimeGate]);
  const observeAccounts = (nodeDid: string) => {
    const current = accountReads.begin();
    const seedSignedIn = purpose !== "add-backend";
    return actions.loadProviderAccounts(nodeDid).then((accounts) => {
      if (!accounts) return;
      if (!current() || setupNodeDidRef.current !== nodeDid) return;
      dispatch({ type: "accountsRead", accounts, seedSignedIn });
    });
  };
  const invalidateDiscovery = () => {
    discoveryRevision.current += 1;
    autoDiscovered.current = "";
  };
  useEffect(() => {
    invalidateDiscovery();
    dispatch({ type: "accountsCleared" });
    setResumedPin(null);
    if (!setupNodeDid) {
      accountReads.supersede();
      return invalidateDiscovery;
    }
    void observeAccounts(setupNodeDid);
    return invalidateDiscovery;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [setupNodeDid]);

  const accountsOf = (oauthProvider: OauthProvider) =>
    storedAccounts.filter(
      (account) =>
        !account.pendingSave &&
        account.provider === PROVIDER_CREDENTIAL_KIND[oauthProvider],
    );
  const signIn = async () => {
    if (!connection) return;
    const oauthProvider = oauthProviderFor(connection.authMethod);
    if (!oauthProvider) return;
    if (requiresManagedRuntime && runtimeGate !== "ready") return;
    dispatch({ type: "autoSignInTaken" });
    const label = accountLabel.trim();
    if (label && accountsOf(oauthProvider).some((account) => account.label === label)) {
      dispatch({
        type: "failed",
        error: `Another account is already labelled “${label}”. Choose another label.`,
      });
      return;
    }
    dispatch({ type: "opStarted", op: "signIn" });
    let nodeDid: string | undefined;
    try {
      nodeDid =
        setupNodeDid ?? (await actions.readSnapshot()).client?.deployments[0]?.nodeDid;
      if (!nodeDid) throw new Error("No node to sign in");
      const result = await actions.signInToProvider(nodeDid, oauthProvider, {
        label: label || null,
        onUrl: (url) => dispatch({ type: "authUrl", url }),
      });
      if (setupNodeDidRef.current !== nodeDid) return;
      accountReads.supersede();
      dispatch({ type: "pendingSaveCleared", provider });
      dispatch({ type: "authUrl", url: null });
      const outcome = result.signIn;
      if (outcome.result === "refreshed")
        dispatch({ type: "hint", hint: outcome.hint });
      if (
        purpose === "add-backend" &&
        (outcome.accountRef !== null || outcome.result === "refreshed")
      ) {
        if (outcome.result === "added") onDone(await actions.readSnapshot());
        else dispatch({ type: "hint", hint: outcome.hint ?? notAdded(outcome.label) });
        return;
      }
      dispatch({
        type: "connected",
        provider,
        account: { credentialId: result.credentialId, accountRef: outcome.accountRef },
      });
      invalidateDiscovery();
    } catch (cause) {
      dispatch({ type: "authUrl", url: null });
      if (nodeDid && bridgeErrorCode(cause) === CREDENTIAL_NOT_SAVED) {
        void observeAccounts(nodeDid);
      }
      dispatch({ type: "failed", error: setupErrorMessage(cause) });
    } finally {
      dispatch({ type: "opEnded" });
    }
  };

  const retrySaveSignIn = async () => {
    const nodeDid = setupNodeDid;
    const oauthProvider = connection ? oauthProviderFor(connection.authMethod) : null;
    if (!nodeDid || !oauthProvider || !actions.canRetryProviderSave) return;
    const pendingProvider = provider;
    const hadStored = accountsOf(oauthProvider).length > 0;
    dispatch({ type: "opStarted", op: "retrySave" });
    try {
      if (requiresManagedRuntime) {
        await actions.ensureLocalServerServing(runtimeFallbackName);
        dispatch({ type: "runtimeGate", gate: "ready" });
      }
      const account = await actions.retrySaveProviderAccount(
        nodeDid,
        PROVIDER_CREDENTIAL_KIND[oauthProvider],
      );
      if (setupNodeDidRef.current !== nodeDid) return;
      accountReads.supersede();
      if (purpose === "add-backend" && account.accountRef !== null) {
        onDone(await actions.readSnapshot());
        return;
      }
      dispatch({ type: "pendingSaveCleared", provider: pendingProvider });
      if (purpose === "add-backend" && hadStored) {
        dispatch({ type: "hint", hint: notAdded(account.label) });
        return;
      }
      dispatch({
        type: "connected",
        provider: pendingProvider,
        account: { credentialId: account.credentialId, accountRef: account.accountRef },
      });
      invalidateDiscovery();
    } catch (cause) {
      if (bridgeErrorCode(cause) === "notFound") void observeAccounts(nodeDid);
      dispatch({ type: "failed", error: setupErrorMessage(cause) });
    } finally {
      dispatch({ type: "opEnded" });
    }
  };

  const useAnotherAccount = () => {
    dispatch({ type: "signedOut", provider });
    invalidateDiscovery();
  };

  const cancelSignIn = () => {
    const oauthProvider = connection ? oauthProviderFor(connection.authMethod) : null;
    if (oauthProvider)
      void actions
        .cancelProviderSignIn(oauthProvider)
        .catch((cause: unknown) =>
          dispatch({ type: "failed", error: setupErrorMessage(cause) }),
        );
  };

  const updateConnection = (
    changes: Partial<ConnectionDraft>,
    { autoSignIn = false } = {},
  ) => {
    if (!connection) return;
    dispatch({
      type: "connectionEdited",
      provider,
      connection: { ...connection, ...changes },
      autoSignIn,
    });
    invalidateDiscovery();
  };

  const discoverModels = async () => {
    if (!connection || busy) return;
    dispatch({ type: "opStarted", op: "discover" });
    const revision = ++discoveryRevision.current;
    const current = () =>
      revision === discoveryRevision.current &&
      setupNodeDidRef.current === setupNodeDid;
    let remote = local === false;
    try {
      const snapshot = await actions.readSnapshot();
      if (!current()) return;
      const target = setupNodeDid
        ? (snapshot.client?.deployments.find((node) => node.nodeDid === setupNodeDid) ??
          setupDeployment)
        : snapshot.client?.deployments[0];
      if (!target) {
        dispatch({ type: "failed", error: "No node to configure" });
        return;
      }
      remote = !isLocalNode(target, snapshot.bootstrap.initNodeDid);
      const requestKey = inferenceDiscoveryKey(
        revision,
        target.nodeDid,
        provider,
        connection.authMethod,
        connection.endpoint,
      );
      const result = await actions.discoverInferenceModels({
        requestKey,
        nodeDid: target.nodeDid,
        provider,
        authMethod: connection.authMethod,
        endpoint: connection.endpoint,
        apiKey: connection.apiKey.trim() || null,
        accountRef: oauthAccountRef,
      });
      const discovery = currentInferenceDiscovery(requestKey, result);
      if (!current() || !discovery) return;
      dispatch({ type: "modelsDiscovered", discovery });
    } catch (cause) {
      if (!current()) return;
      const message = setupErrorMessage(cause);
      dispatch({
        type: "failed",
        error: remote
          ? `Model discovery from this computer failed. ${message}`
          : message,
      });
    } finally {
      if (current()) dispatch({ type: "opEnded" });
    }
  };

  const describeManualModel = async () => {
    if (!connection || !model.trim()) return;
    dispatch({ type: "opStarted", op: "describe" });
    try {
      const recommendation = await actions.getInferenceModelRecommendation({
        provider,
        authMethod: connection.authMethod,
        modelName: model.trim(),
        displayName: null,
        contextWindow: null,
        maxContextWindow: null,
        maxOutputTokens: null,
        reasoningEfforts: null,
      });
      dispatch({ type: "recommendationLoaded", recommendation });
    } catch (cause) {
      dispatch({ type: "failed", error: setupErrorMessage(cause) });
    } finally {
      dispatch({ type: "opEnded" });
    }
  };
  const persistInference = async () => {
    if (!connection || !discovery || !selectedRecommendation || !settings)
      throw new Error("Complete provider discovery and model selection first");
    const settingsError = validateInferenceSettings(selectedRecommendation, settings);
    if (settingsError) throw new Error(settingsError);
    const snapshot = await actions.readSnapshot();
    const deployment = snapshot.client?.deployments.find(
      (candidate) => candidate.nodeDid === setupNodeDid,
    );
    if (!deployment) throw new Error("No node to configure");

    const defaultBackendName = resolveSetupBackendIdentity({
      deployment,
      purpose,
      provider,
      oauth: oauthProviderFor(connection.authMethod) !== null,
      accountRef: oauthAccountRef,
      discovery,
    }).backendName;
    const plan = buildInferenceSetupPlan({
      purpose,
      deployment,
      provider,
      apiKey: connection.apiKey,
      oauth: oauthProviderFor(connection.authMethod) !== null,
      accountRef: oauthAccountRef,
      discovery,
      model,
      backendName: form.model.backendNameEdited
        ? setupBackendName(form.model, defaultBackendName).trim()
        : undefined,
      profileName: setupProfileName(form.model, defaultBackendName).trim(),
      recommendation: selectedRecommendation,
      settings,
    });
    await changeConfig("applyConfigComponents", { document: plan.document });
    const publishKey = `${discovery.requestKey}:publish`;
    void Promise.resolve()
      .then(() =>
        actions.discoverInferenceModels({
          requestKey: publishKey,
          nodeDid: deployment.nodeDid,
          provider,
          authMethod: connection.authMethod,
          endpoint: connection.endpoint,
          apiKey: connection.apiKey.trim() || null,
          accountRef: oauthAccountRef,
        }),
      )
      .catch(() => {});
    return plan;
  };

  const waitForSelectedAgent = async (
    profileId: string,
    defaultAgentDid: string | null,
    backendName: string,
    profileName: string,
  ) => {
    const deadline = Date.now() + SAVE_CONFIRMATION_TIMEOUT_MS;
    while (Date.now() < deadline) {
      const snapshot = await actions.readSnapshot();
      const deployment = snapshot.client?.deployments.find(
        (candidate) => candidate.nodeDid === setupNodeDid,
      );
      const bound = deployment?.agentConfigs.find(
        (agent) =>
          agent.agent_did === defaultAgentDid &&
          agent.inference_profile_id === profileId,
      );
      const ready = deployment?.nodeReadiness.agents.some(
        (status) => status.state === "ready" && status.agentDid === defaultAgentDid,
      );
      const savedProfile = deployment?.inferenceProfiles.find(
        (profile) => profile.profile_id === profileId,
      );
      const savedBackend = deployment?.inferenceBackends.find(
        (backend) => backend.backendId === savedProfile?.backend_id,
      );
      const savedSelection =
        savedProfile?.model_name === model.trim() &&
        savedProfile?.display_name === profileName &&
        (savedProfile?.reasoning_effort ?? null) ===
          (settings?.reasoningEffort || null) &&
        savedBackend?.name === backendName &&
        savedBackend?.providerKind === discovery?.providerKind &&
        savedBackend?.endpoint === discovery?.effectiveEndpoint;
      if (savedSelection && (purpose === "add-backend" || (bound && ready)))
        return snapshot;
      await new Promise((resolve) => window.setTimeout(resolve, 250));
    }
    throw new Error(
      "The runtime has not confirmed the saved inference configuration. Your selection is retained; retry saving.",
    );
  };

  const formDefaultBackendName =
    setupDeployment && discovery && connection
      ? resolveSetupBackendIdentity({
          deployment: setupDeployment,
          purpose,
          provider,
          oauth: oauthProviderFor(connection.authMethod) !== null,
          accountRef: oauthAccountRef,
          discovery,
        }).backendName
      : discovery?.backendName;

  const saveInference = async () => {
    dispatch({ type: "opStarted", op: "save" });
    try {
      const backendName = setupBackendName(form.model, formDefaultBackendName).trim();
      if (!backendName) throw new Error("Backend name is required");
      const profileName = setupProfileName(form.model, formDefaultBackendName).trim();
      if (!profileName) throw new Error("Profile name is required");
      const plan = await persistInference();
      const savedBackendName =
        plan.document.inference_backends?.[0]?.name ?? backendName;
      const savedProfileName =
        plan.document.inference_profiles?.[0]?.display_name ?? profileName;
      const snapshot = await waitForSelectedAgent(
        plan.profileId,
        plan.defaultAgentDid,
        savedBackendName,
        savedProfileName,
      );
      onDone(snapshot);
    } catch (cause) {
      dispatch({ type: "failed", error: setupErrorMessage(cause) });
    } finally {
      dispatch({ type: "opEnded" });
    }
  };

  const connectedId =
    connection && oauthProviderFor(connection.authMethod)
      ? signedIn[provider]?.credentialId
      : undefined;
  const autoKey = connectedId
    ? `${provider}:${connection?.authMethod}:${connectedId}`
    : "";
  const autoPending = Boolean(
    autoKey && !discovery && autoDiscovered.current !== autoKey,
  );
  useEffect(() => {
    if (!autoPending || busy) return;
    autoDiscovered.current = autoKey;
    void discoverModels();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [autoPending, busy, autoKey]);

  const [browsing, setBrowsing] = useState(false);
  const side = purpose === "onboarding" && !fixedProvider;
  const pickProvider = (id: ProviderId) => {
    if (busy) return;
    setBrowsing(false);
    if (id !== chosen) invalidateDiscovery();
    dispatch({ type: "providerPicked", provider: id, current: chosen });
  };
  useEffect(() => {
    if (
      form.autoSignIn?.provider !== provider ||
      !catalog ||
      !connection ||
      !oauthProviderFor(connection.authMethod) ||
      !form.accounts.observed ||
      busy ||
      (requiresManagedRuntime && runtimeGate !== "ready")
    )
      return;
    dispatch({ type: "autoSignInTaken" });
    if (signedIn[provider] || pendingSave[provider]) return;
    const oauthProvider = oauthProviderFor(connection.authMethod)!;
    if (purpose === "add-backend" && accountsOf(oauthProvider).length) return;
    void signIn();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [
    form.autoSignIn,
    provider,
    catalog,
    connection,
    form.accounts,
    busy,
    requiresManagedRuntime,
    runtimeGate,
  ]);
  if (
    requiresManagedRuntime &&
    runtimeGate !== "ready" &&
    Object.keys(pendingSave).length === 0
  ) {
    return (
      <Frame embedded={purpose === "add-backend"}>
        <Title note="Provider sign-in and the saved configuration are stored by your local node.">
          {purpose === "add-backend"
            ? "Add an inference backend"
            : "Choose an inference provider"}
        </Title>
        {runtimeGate === "unavailable" ? (
          <div className="grid gap-3">
            <p role="alert" className="text-sm text-destructive">
              {error ??
                "The local node is not running, so provider sign-in is unavailable."}
            </p>
            <Button
              variant="brand"
              className="justify-self-start"
              onClick={() => void checkManagedRuntime()}
            >
              Try again
            </Button>
          </div>
        ) : (
          <div className="grid gap-3">
            <p className="flex items-center gap-2 text-sm text-muted-foreground">
              <Spinner /> Starting your local node…
            </p>
            {managedWait ? (
              <ManagedServerWaitNotice
                wait={managedWait}
                testId="setup-managed-server-wait"
                loginItemsTestId="setup-open-login-items"
                onOpenLoginItems={
                  actions.localServerOffers.loginItems
                    ? actions.openLocalServerLoginItems
                    : undefined
                }
              />
            ) : null}
          </div>
        )}
        <Nav onBack={onCancel} />
      </Frame>
    );
  }
  const providerDetails = (
    <div className="grid gap-4">
      <ConnectionFields
        form={form}
        dispatch={dispatch}
        provider={provider}
        connection={connection}
        option={providerOption}
        purpose={purpose}
        canRetrySave={actions.canRetryProviderSave}
        finding={form.op === "discover" || autoPending}
        ops={{
          updateConnection,
          signIn: () => void signIn(),
          cancelSignIn,
          useAnotherAccount,
          useSavedAccount: (account) => {
            dispatch({
              type: "connected",
              provider,
              account: {
                credentialId: account.credentialId,
                accountRef: account.accountRef,
              },
            });
            dispatch({ type: "hint", hint: null });
            invalidateDiscovery();
          },
          retrySave: () => void retrySaveSignIn(),
          discover: () => void discoverModels(),
        }}
      />
      {local === false && (
        <p className="text-sm text-muted-foreground">
          This computer connects to the provider to find models.
        </p>
      )}
      <ModelChoice
        choice={form.model}
        defaultBackendName={formDefaultBackendName}
        busy={busy}
        dispatch={dispatch}
        purpose={purpose}
        onDiscover={() => void discoverModels()}
        onDescribe={() => void describeManualModel()}
        onSave={() => void saveInference()}
      />
      {error ? (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      ) : null}
    </div>
  );

  return (
    <Frame
      embedded={purpose === "add-backend"}
      paired={side}
      aside={side && chosen !== null}
      onBack={purpose === "add-backend" ? onCancel : undefined}
    >
      {fixedProvider ? (
        <header className="mb-6">
          <h2 className="font-heading text-lg text-heading">
            Set up{" "}
            {catalog?.providers.find((o) => o.id === fixedProvider)?.displayName ??
              fixedProvider}
          </h2>
          <p className="mt-1 text-sm text-muted-foreground">
            {catalog?.providers.find((o) => o.id === fixedProvider)?.description}
          </p>
        </header>
      ) : (
        <Title
          note={
            purpose === "add-backend"
              ? "Connect a provider, then pick a model."
              : "Connect one provider to start. You can add more later in an agent’s Providers settings."
          }
        >
          {purpose === "add-backend"
            ? "Add an inference backend"
            : "Choose an inference provider"}
        </Title>
      )}
      {catalog && fixedProvider ? (
        <div className="rounded-3xl bg-raised px-5 py-4 shadow-sm ring-1 ring-foreground/5">
          {providerDetails}
        </div>
      ) : catalog ? (
        <div className="relative">
          <div
            className={cn(
              "gap-2",
              !chosen || browsing
                ? "grid"
                : side
                  ? "hidden min-[900px]:grid"
                  : "hidden",
            )}
            role="radiogroup"
            aria-label="Inference provider"
          >
            {catalog.providers.map((option) => {
              const visual = PROVIDER_VISUALS[option.id];
              return (
                <Option
                  key={option.id}
                  selected={chosen === option.id}
                  disabled={busy}
                  onSelect={() => pickProvider(option.id)}
                  title={option.displayName}
                  hint={option.description}
                  icon={visual.icon}
                  logo={visual.logo}
                  testId={`setup-provider-${option.id}`}
                />
              );
            })}
          </div>
          {chosen ? (
            <section
              key={provider}
              aria-label={`Set up ${providerOption?.displayName ?? provider}`}
              className={cn(
                "min-w-0 animate-in rounded-2xl border border-border/60 bg-raised px-5 py-4 duration-300 ease-out fade-in slide-in-from-right-3 motion-reduce:animate-none",
                side &&
                  "min-[900px]:absolute min-[900px]:top-0 min-[900px]:left-full min-[900px]:ml-4 min-[900px]:w-full",
                browsing && (side ? "hidden min-[900px]:block" : "hidden"),
              )}
            >
              <button
                type="button"
                disabled={busy}
                onClick={() => setBrowsing(true)}
                className={cn(
                  "mb-3 inline-flex items-center gap-1 text-sm text-muted-foreground hover:text-foreground disabled:opacity-50",
                  side && "min-[900px]:hidden",
                )}
              >
                <ArrowLeft className="size-3.5" /> All providers
              </button>
              <h2 className="mb-3 flex items-center gap-2.5 font-heading text-lg text-heading">
                <img
                  src={PROVIDER_VISUALS[chosen].logo}
                  alt=""
                  className="size-5 shrink-0 object-contain dark:invert"
                />
                {providerOption?.displayName ?? provider}
              </h2>
              {providerDetails}
            </section>
          ) : null}
        </div>
      ) : (
        <div className="grid gap-3">
          {catalogFailure ? (
            <>
              <p role="alert" className="text-sm text-destructive">
                {catalogFailure}
              </p>
              <Button
                variant="outline"
                className="justify-self-start"
                onClick={() => void retryCatalog()}
              >
                Try again
              </Button>
            </>
          ) : (
            <p className="flex items-center gap-2 text-sm text-muted-foreground">
              <Spinner /> Loading provider options…
            </p>
          )}
        </div>
      )}
      {!fixedProvider && <Nav onBack={busy ? undefined : (onCancel ?? onBack)} />}
    </Frame>
  );
}
