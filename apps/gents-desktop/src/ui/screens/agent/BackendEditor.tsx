import { useHomeDid } from "@/ui/hooks/useClient";
import { isLocalNode } from "@/ui/lib/firstRun";
import type { NodeView } from "@/hooks/fleetStore";
import { deleteBlocker } from "./dependents";
import { useLayoutEffect, useState } from "react";
import { toast } from "sonner";
import { newestWins } from "@/lib/reads";
import type {
  BackendProviderKind,
  BackendSaveRequest,
  AccountUsageView,
  InferenceBackend,
  InferenceBackendView,
  OpenAiWireApi,
  ProviderAccountView,
} from "@source-inc/gents-desktop-client";
import { Badge } from "@gents/ui/components/badge";
import { Button } from "@gents/ui/components/button";
import { cn } from "@gents/ui/lib/utils";
import { RotateCw } from "lucide-react";
import { Hint } from "@/ui/screens/Hint";
import { Input } from "@gents/ui/components/input";
import { setupErrorMessage } from "@/lib/setupErrors";
import { optionalInteger, requiredHttpUrl, str, useDraft, problemOf } from "./draft";
import {
  ChoiceRow,
  DraftActions,
  FactRow,
  NumberRow,
  SwitchRow,
  TextRow,
  TagsRow,
} from "./editors";
import { DeleteButton } from "./ListDetail";
import { Group, NameLinks, Row, StackedRow, Unfold } from "./rows";
import { ProviderSummary } from "./ProviderSummary";
import { href } from "@/ui/lib/router";
import { ProviderLogo } from "@/ui/screens/ProviderLogo";
import { useApp } from "@/ui/app/AppContext";
import { toastFailure } from "@/ui/lib/failure";
import { healthy, isSubscriptionKind, KINDS, SUBSCRIPTION } from "./inferenceKinds";
import { UsageRows, UsageSkeleton } from "./ProviderUsage";
import { accountWarnings, AccountRows, backendAccount } from "./ProviderAccounts";
import { errorText } from "@/lib/errorText";
import {
  authChange,
  canPool,
  isPool,
  movedCredential,
  poolAccounts,
} from "./backendRotation";
import { tagsInUse } from "./tags";

export function backendSave(
  nodeDid: string,
  fields: {
    backendId: string;
    name: string;
    providerKind: string;
    openaiWireApi: string | null;
    endpoint: string;
    apiKey: string | null;
    apiKeyEnvVar: string | null;
    connectTimeoutSecs: number | null;
    discoveryTimeoutSecs: number | null;
    maxConcurrent: number | null;
    maxQueueDepth: number | null;
    enabled: boolean | null;
  },
): BackendSaveRequest {
  return {
    document: {
      node_did: nodeDid,
      backend_id: fields.backendId,
      name: fields.name,
      provider_kind: fields.providerKind as BackendProviderKind,
      openai_wire_api: (fields.openaiWireApi as OpenAiWireApi | null) ?? null,
      endpoint: fields.endpoint,
      auth: isSubscriptionKind(fields.providerKind)
        ? { kind: "node_oauth" }
        : fields.apiKey
          ? { kind: "api_key", key: fields.apiKey }
          : fields.apiKeyEnvVar
            ? { kind: "environment", variable: fields.apiKeyEnvVar }
            : { kind: "unauthenticated" },
      connect_timeout_secs: fields.connectTimeoutSecs,
      discovery_timeout_secs: fields.discoveryTimeoutSecs,
      max_concurrent: fields.maxConcurrent,
      max_queue_depth: fields.maxQueueDepth,
      enabled: fields.enabled,
    },
  };
}

export function BackendEditor({
  deployment,
  backend,
  accounts,
  usage,
  embedded = false,
}: {
  deployment: NodeView;
  backend: InferenceBackendView;
  accounts: readonly ProviderAccountView[];
  usage?: {
    view?: AccountUsageView;
    /** the node's first usage read is still out */
    loading?: boolean;
    refresh: (provider: string | null) => Promise<void>;
  };
  embedded?: boolean;
}) {
  const {
    actions: {
      changeConfig,
      discoverInferenceModels,
      probeInferenceEndpoint,
      removeProviderAccount,
    },
  } = useApp();
  const [rotating, setRotating] = useState(false);
  const base = {
    name: "agent" as const,
    nodeDid: deployment.nodeDid,
    section: "inference",
  };
  const saved = {
    name: backend.name ?? "",
    providerKind: backend.providerKind ?? "OpenAiCompatible",
    openaiWireApi: backend.openaiWireApi ?? "",
    endpoint: backend.endpoint ?? "",
    apiKeyEnvVar: backend.apiKeyEnvVar ?? "",
    apiKey: "",
    connectTimeoutSecs: str(backend.connectTimeoutSecs),
    discoveryTimeoutSecs: str(backend.discoveryTimeoutSecs),
    requestTimeoutSecs: str(backend.requestTimeoutSecs),
    clientVersion: backend.clientVersion ?? "",
    maxConcurrent: str(backend.maxConcurrent),
    maxQueueDepth: str(backend.maxQueueDepth),
    enabled: backend.enabled ?? true,
    tags: backend.tags,
  };
  const fieldsOf = (next: typeof saved) => ({
    name: () => {
      const name = next.name.trim();
      if (!name) throw new Error("Name is required");
      return name;
    },
    endpoint: () => {
      const moved = movedCredential(backend, saved, next, isSubscriptionKind);
      if (moved) throw new Error(moved);
      return next.providerKind === "ClaudeCliSubscription" &&
        next.endpoint === "claude-cli://subscription"
        ? next.endpoint
        : requiredHttpUrl("Endpoint", next.endpoint);
    },
    apiKeyEnvVar: () => {
      if (next.apiKey.trim() && next.apiKeyEnvVar.trim())
        throw new Error("Choose an API key or an environment variable, not both");
    },
    maxConcurrent: () =>
      optionalInteger("Max concurrent", next.maxConcurrent, { min: 1 }),
    maxQueueDepth: () =>
      optionalInteger("Max queue depth", next.maxQueueDepth, { min: 0 }),
    connectTimeoutSecs: () =>
      optionalInteger("Connect timeout seconds", next.connectTimeoutSecs, { min: 1 }),
    discoveryTimeoutSecs: () =>
      optionalInteger("Discovery timeout seconds", next.discoveryTimeoutSecs, {
        min: 1,
      }),
    requestTimeoutSecs: () =>
      optionalInteger("Plugin request timeout seconds", next.requestTimeoutSecs, {
        min: 1,
      }),
  });
  const d = useDraft(
    saved,
    async (next) => {
      const value = fieldsOf(next);
      const name = value.name();
      const endpoint = value.endpoint();
      const maxConcurrent = value.maxConcurrent();
      const maxQueueDepth = value.maxQueueDepth();
      const connectTimeoutSecs = value.connectTimeoutSecs();
      const discoveryTimeoutSecs = value.discoveryTimeoutSecs();
      const requestTimeoutSecs = value.requestTimeoutSecs();
      const auth = authChange(backend, saved, next, isSubscriptionKind);

      const changes: Partial<Omit<InferenceBackend, "node_did" | "backend_id">> = {
        name,
        provider_kind: next.providerKind as BackendProviderKind,
        openai_wire_api: (next.openaiWireApi as OpenAiWireApi) || null,
        endpoint,
        connect_timeout_secs: connectTimeoutSecs,
        discovery_timeout_secs: discoveryTimeoutSecs,
        request_timeout_secs: requestTimeoutSecs,
        client_version: next.clientVersion.trim() || null,
        max_concurrent: maxConcurrent,
        max_queue_depth: maxQueueDepth,
        enabled: next.enabled,
        tags: next.tags.length ? next.tags : null,
      };
      if (auth) changes.auth = auth;
      await changeConfig("patchConfigComponents", {
        nodeDid: deployment.nodeDid,
        patches: [{ collection: "InferenceBackend", id: backend.backendId, changes }],
      });
    },
    {
      problems: (next) => {
        const fields = fieldsOf(next);
        return Object.fromEntries(
          (Object.keys(fields) as (keyof typeof fields)[]).map((field) => [
            field,
            problemOf(fields[field]),
          ]),
        );
      },
    },
  );
  const [probe, setProbe] = useState<string | null>(null);
  const [editing, setEditing] = useState(false);
  const [discoveredModels, setDiscoveredModels] = useState<string[] | null>(null);
  const [discoveries] = useState(newestWins);
  const id = (f: string) => `${backend.backendId}-${f}`;
  const subscription = d.draft.providerKind in SUBSCRIPTION;
  const connection = `${d.draft.providerKind}\u0000${d.draft.endpoint}`;
  const [readFor, setReadFor] = useState(connection);
  if (readFor !== connection) {
    setReadFor(connection);
    setDiscoveredModels(null);
    setProbe(null);
  }
  /* superseded within the commit that drops them, which closes the gap as
     long as that render does not yield (the editor is keyed by backend and
     nothing reaches it through a transition): a read landing any later
     would be shown under the new connection */
  useLayoutEffect(() => {
    discoveries.supersede();
  }, [connection, discoveries]);
  const removable = backend.accountRef ? backendAccount(accounts, backend) : undefined;
  const signIn = SUBSCRIPTION[backend.providerKind ?? ""];
  const usable = !signIn || backendAccount(accounts, backend)?.enabled;
  const [refreshing, setRefreshing] = useState(false);
  const refreshUsage = async () => {
    setRefreshing(true);
    try {
      await usage?.refresh(signIn?.provider ?? null);
    } catch (error) {
      toast(`Refresh failed: ${setupErrorMessage(error)}`);
    } finally {
      setRefreshing(false);
    }
  };
  const pool = isPool(backend);
  const rotate = async (
    rotation: { kind: "single" } | { kind: "pool"; allow_overage?: boolean },
    label: string,
  ) => {
    setRotating(true);
    try {
      await changeConfig(
        "setBackendRotation",
        { nodeDid: deployment.nodeDid, backendId: backend.backendId, rotation },
        label,
      );
    } catch (error) {
      toastFailure(label, error);
    } finally {
      setRotating(false);
    }
  };
  const profiles = deployment.inferenceProfiles.filter(
    (p) => p.backend_id === backend.backendId,
  );
  const usedByRow = (
    <FactRow label="Used by" description="Delete is blocked while a profile uses it.">
      {profiles.length ? (
        <NameLinks
          items={profiles.map((p) => ({
            key: p.profile_id,
            name: p.display_name ?? p.profile_id,
            href: href({
              name: "agent",
              nodeDid: deployment.nodeDid,
              section: "profiles",
              item: p.profile_id,
            }),
          }))}
        />
      ) : (
        "No profile yet."
      )}
    </FactRow>
  );
  const probeOrigin = isLocalNode(deployment, useHomeDid())
    ? ""
    : " from this computer";
  const probeButton = (
    <Button
      size="sm"
      variant="outline"
      onClick={async () => {
        const current = discoveries.begin();
        try {
          if (subscription) {
            setProbe("Discovering models…");
            const connection = SUBSCRIPTION[d.draft.providerKind]!;
            const result = await discoverInferenceModels({
              requestKey: `backend-${backend.backendId}-${Date.now()}`,
              nodeDid: deployment.nodeDid,
              provider: connection.providerId,
              authMethod: connection.authMethod,
              endpoint: d.draft.endpoint,
              apiKey: null,
              accountRef: backend.accountRef ?? null,
            });
            if (!result.reachable)
              throw new Error(result.failure?.message ?? "Discovery failed");
            if (!current()) return;
            setDiscoveredModels(
              result.models.map((option) => option.advertised.model_name),
            );
            setProbe(`Authenticated${probeOrigin} · ${result.models.length} models`);
            return;
          }
          const endpoint = requiredHttpUrl("Endpoint", d.draft.endpoint);
          setProbe("probing…");
          const r = await probeInferenceEndpoint(endpoint);
          if (!current()) return;
          setProbe(
            r.reachable
              ? `reachable${probeOrigin} · ${r.models.length} models`
              : `unreachable${probeOrigin}`,
          );
          toast(`Endpoint ${r.reachable ? "reachable" : "unreachable"}${probeOrigin}`);
        } catch (error) {
          if (!current()) return;
          setProbe(`probe failed${probeOrigin}`);
          toast(`Probe failed${probeOrigin}: ${errorText(error)}`);
        }
      }}
    >
      {subscription ? "Refresh models" : "Probe"}
      {probeOrigin}
    </Button>
  );
  const kindLabel =
    KINDS.find((k) => k.value === d.draft.providerKind)?.label ?? d.draft.providerKind;
  return (
    <>
      {embedded ? (
        <Group
          action={
            <span className="flex items-center gap-2">
              <ProviderLogo
                kind={d.draft.providerKind}
                endpoint={d.draft.endpoint}
                className="mr-1"
              />
              {subscription && <Badge variant="secondary">Subscription</Badge>}
              <Badge
                variant={healthy(backend.probeStatus) ? "secondary" : "destructive"}
              >
                {backend.probeStatus ?? "unprobed"}
              </Badge>
              {probeButton}
            </span>
          }
        >
          <FactRow label="Backend ID" mono>
            {backend.backendId}
          </FactRow>
          <TextRow
            id={id("name")}
            label="Name"
            value={d.draft.name}
            error={d.problems.name}
            onChange={(v) => d.set("name", v)}
          />
          <ChoiceRow
            id={id("kind")}
            label="Provider kind"
            description="Decides how it is paid for: a key, or a subscription sign-in."
            value={d.draft.providerKind}
            onChange={(v) => d.set("providerKind", v)}
            items={KINDS}
          />
          {!subscription && (
            <ChoiceRow
              id={id("wire")}
              label="OpenAI wire API"
              description="Leave automatic unless the endpoint requires one protocol."
              value={d.draft.openaiWireApi}
              onChange={(v) => d.set("openaiWireApi", v)}
              items={[
                { value: "responses", label: "Responses" },
                { value: "chat_completions", label: "Chat completions" },
              ]}
              none="Automatic"
            />
          )}
          {usedByRow}
        </Group>
      ) : (
        <>
          <ProviderSummary
            deployment={deployment}
            backend={backend}
            accounts={accounts}
            profiles={profiles}
            draft={{
              name: d.draft.name,
              kind: d.draft.providerKind,
              kindLabel,
              endpoint: d.draft.endpoint,
              enabled: d.draft.enabled,
              onEnabled: (v) => d.set("enabled", v),
            }}
            edit={{
              open: editing,
              onToggle: () => setEditing((open) => !open),
              controls: id("about"),
            }}
            probe={probeButton}
          />
          <Unfold open={editing} id={id("about")}>
            <Group title="About">
              <FactRow label="Backend ID" mono>
                {backend.backendId}
              </FactRow>
              <TextRow
                id={id("name")}
                label="Name"
                value={d.draft.name}
                error={d.problems.name}
                onChange={(v) => d.set("name", v)}
              />
              <ChoiceRow
                id={id("kind")}
                label="Provider kind"
                description="Decides how it is paid for: a key, or a subscription sign-in."
                value={d.draft.providerKind}
                onChange={(v) => d.set("providerKind", v)}
                items={KINDS}
              />
              {!subscription && (
                <ChoiceRow
                  id={id("wire")}
                  label="OpenAI wire API"
                  description="Leave automatic unless the endpoint requires one protocol."
                  value={d.draft.openaiWireApi}
                  onChange={(v) => d.set("openaiWireApi", v)}
                  items={[
                    { value: "responses", label: "Responses" },
                    { value: "chat_completions", label: "Chat completions" },
                  ]}
                  none="Automatic"
                />
              )}
              {usedByRow}
              <TagsRow
                id={id("tags")}
                label="Tags"
                value={d.draft.tags}
                onChange={(v) => d.set("tags", v)}
                suggestions={tagsInUse(deployment)}
              />
            </Group>
          </Unfold>
        </>
      )}
      <Group title={subscription ? "Subscription" : "Credential"}>
        {subscription && canPool(backend) && (
          <ChoiceRow
            id={id("rotation")}
            label="Accounts"
            description="A pool rotates every call over the enabled accounts."
            value={pool ? "pool" : "single"}
            disabled={rotating}
            onChange={(v) =>
              rotate(
                v === "pool" ? { kind: "pool" } : { kind: "single" },
                "change the account rotation",
              )
            }
            items={[
              { value: "single", label: "One account" },
              { value: "pool", label: "Account pool" },
            ]}
          />
        )}
        {pool && canPool(backend) ? (
          <>
            <SwitchRow
              id={id("overage")}
              label="Use paid extra usage"
              description="Draw it once every account is past its limit."
              checked={backend.allowOverage ?? false}
              onChange={(v) =>
                rotate({ kind: "pool", allow_overage: v }, "change paid extra usage")
              }
            />
            <PoolAccounts accounts={poolAccounts(accounts, signIn?.provider ?? "")} />
          </>
        ) : subscription ? (
          <AccountRows
            deployment={deployment}
            kind={d.draft.providerKind}
            accountRef={backend.accountRef ?? null}
            accounts={accounts}
          />
        ) : (
          <>
            <TextRow
              id={id("env")}
              label="API key env var"
              description="Read from the environment at start."
              value={d.draft.apiKeyEnvVar}
              error={d.problems.apiKeyEnvVar}
              onChange={(v) => d.set("apiKeyEnvVar", v)}
              placeholder="OPENAI_API_KEY"
              mono
            />
            <TextRow
              id={id("key")}
              label="API key"
              description={
                backend.authKind === "credential"
                  ? "A credential is stored; enter an API key to replace it."
                  : backend.apiKeyConfigured
                    ? "A key is stored; enter one to replace it."
                    : "Stored by the bridge, never shown again."
              }
              value={d.draft.apiKey}
              onChange={(v) => d.set("apiKey", v)}
              placeholder={backend.apiKeyConfigured ? "Configured" : "sk-…"}
              password
            />
            {backend.apiKeyConfigured && (
              <Row
                label={
                  backend.authKind === "credential" ? "Stored credential" : "Stored key"
                }
              >
                <Button
                  size="sm"
                  variant="quiet"
                  onClick={() =>
                    changeConfig(
                      "patchConfigComponents",
                      {
                        nodeDid: deployment.nodeDid,
                        patches: [
                          {
                            collection: "InferenceBackend",
                            id: backend.backendId,
                            changes: { auth: { kind: "unauthenticated" } },
                          },
                        ],
                      },
                      "clear the stored key",
                    )
                      .then(() => toast("Stored key cleared"))
                      .catch((error) => toastFailure("clear the stored key", error))
                  }
                >
                  Clear stored key
                </Button>
              </Row>
            )}
          </>
        )}
      </Group>
      {usage && usable && (
        <Group
          title="Usage"
          action={
            <Hint label="Refresh usage">
              <Button
                size="icon-sm"
                variant="ghost"
                aria-label="Refresh usage"
                disabled={refreshing}
                onClick={refreshUsage}
              >
                <RotateCw className={cn(refreshing && "animate-spin")} />
              </Button>
            </Hint>
          }
        >
          {/* the meters are not rows: they take a row's padding, and lay out
              by the group's width as on the Providers list */}
          <div className="@container grid min-w-0 gap-3 px-5 py-4">
            {usage.loading && !usage.view ? (
              <div aria-busy="true">
                <UsageSkeleton />
              </div>
            ) : (
              <UsageRows view={usage.view} />
            )}
          </div>
        </Group>
      )}
      <Group title="Endpoint and models">
        <TextRow
          id={id("endpoint")}
          label="Endpoint"
          value={d.draft.endpoint}
          error={d.problems.endpoint}
          onChange={(v) => d.set("endpoint", v)}
          placeholder="https://…/v1"
          mono
          wide
        />
        {probe && <FactRow label="Last probe">{probe}</FactRow>}
        <AdvertisedModels models={discoveredModels ?? backend.models} />
        <NumberRow
          id={id("connect-timeout")}
          label="Connect timeout seconds"
          description="Positive whole number, or blank for the runtime default."
          value={d.draft.connectTimeoutSecs}
          error={d.problems.connectTimeoutSecs}
          placeholder="Runtime default (10)"
          onChange={(v) => d.set("connectTimeoutSecs", v)}
        />
        <NumberRow
          id={id("discovery-timeout")}
          label="Discovery timeout seconds"
          description="Positive whole number, or blank for the runtime default."
          value={d.draft.discoveryTimeoutSecs}
          error={d.problems.discoveryTimeoutSecs}
          placeholder="Runtime default (10)"
          onChange={(v) => d.set("discoveryTimeoutSecs", v)}
        />
        <NumberRow
          id={id("request-timeout")}
          label="Plugin request timeout seconds"
          description="Positive whole number, or blank for the runtime default."
          value={d.draft.requestTimeoutSecs}
          error={d.problems.requestTimeoutSecs}
          placeholder="Runtime default (120)"
          onChange={(v) => d.set("requestTimeoutSecs", v)}
        />
        <TextRow
          id={id("client-version")}
          label="Client version"
          description="The version a ChatGPT or Grok sign-in advertises to its provider, or blank for the built-in version."
          value={d.draft.clientVersion}
          onChange={(v) => d.set("clientVersion", v)}
          placeholder="Built-in version"
          mono
        />
        <NumberRow
          id={id("conc")}
          label="Max concurrent"
          description="Whole number of 1 or more."
          value={d.draft.maxConcurrent}
          error={d.problems.maxConcurrent}
          onChange={(v) => d.set("maxConcurrent", v)}
        />
        <NumberRow
          id={id("queue")}
          label="Max queue depth"
          description="Whole number of 0 or more; 0 disables queueing."
          value={d.draft.maxQueueDepth}
          error={d.problems.maxQueueDepth}
          onChange={(v) => d.set("maxQueueDepth", v)}
        />
        {/* on its own page these sit in the header and behind Edit */}
        {embedded && (
          <>
            <SwitchRow
              id={id("enabled")}
              label="Enabled"
              checked={d.draft.enabled}
              onChange={(v) => d.set("enabled", v)}
            />
            <TagsRow
              id={id("tags")}
              label="Tags"
              value={d.draft.tags}
              onChange={(v) => d.set("tags", v)}
              suggestions={tagsInUse(deployment)}
            />
          </>
        )}
      </Group>
      <DraftActions
        draft={d}
        fields={{
          name: id("name"),
          apiKeyEnvVar: id("env"),
          endpoint: id("endpoint"),
          connectTimeoutSecs: id("connect-timeout"),
          discoveryTimeoutSecs: id("discovery-timeout"),
          requestTimeoutSecs: id("request-timeout"),
          maxConcurrent: id("conc"),
          maxQueueDepth: id("queue"),
        }}
      />
      {!embedded && removable && (
        <DeleteButton
          label={removable.label}
          noun="account"
          warning={accountWarnings(deployment, accounts, removable).remove}
          base={base}
          onDelete={() =>
            removeProviderAccount(deployment.nodeDid, removable.credentialId)
          }
        />
      )}
      {!embedded && !removable && (
        <DeleteButton
          label={backend.name ?? backend.backendId}
          blocked={deleteBlocker(deployment, "backend", backend.backendId)}
          base={base}
          onDelete={() =>
            changeConfig("deleteBackendConfig", {
              backendId: backend.backendId,
              nodeDid: deployment.nodeDid,
            })
          }
        />
      )}
    </>
  );
}

function PoolAccounts({ accounts }: { accounts: readonly ProviderAccountView[] }) {
  return (
    <FactRow label="Pool accounts">
      {accounts.length ? (
        <ol aria-label="Pool accounts" className="grid gap-1">
          {accounts.map((account, index) => (
            <li key={account.credentialId}>
              {index + 1}. {account.label}
            </li>
          ))}
        </ol>
      ) : (
        "No enabled account."
      )}
    </FactRow>
  );
}

const FILTER_FROM = 8;

function AdvertisedModels({ models }: { models: readonly string[] }) {
  const [filter, setFilter] = useState("");
  /* a refresh can shorten the catalog below the filter's threshold, which
     hides the input; a hidden filter must not keep narrowing */
  const needle = models.length >= FILTER_FROM ? filter.trim().toLowerCase() : "";
  const shown = needle
    ? models.filter((model) => model.toLowerCase().includes(needle))
    : models;
  const count = `${models.length} model${models.length === 1 ? "" : "s"}`;
  return (
    <StackedRow
      label="Advertised models"
      description={
        models.length
          ? `${count}. Runtime discovery owns this catalog; choose a model on a profile.`
          : "No catalog yet. Refresh models to read it."
      }
    >
      {models.length ? (
        <div className="grid gap-2">
          {models.length >= FILTER_FROM ? (
            <Input
              value={filter}
              onChange={(event) => setFilter(event.target.value)}
              placeholder="Filter models"
              aria-label="Filter models"
            />
          ) : null}
          <ul
            aria-label="Advertised models"
            className="max-h-56 overflow-y-auto rounded-xl border border-border/60 p-1 font-mono text-xs text-muted-foreground"
          >
            {shown.map((model) => (
              <li key={model} className="truncate rounded-md px-3 py-1.5" title={model}>
                {model}
              </li>
            ))}
            {shown.length === 0 ? (
              <li className="px-3 py-1.5 font-sans">No model matches.</li>
            ) : null}
          </ul>
        </div>
      ) : null}
    </StackedRow>
  );
}
