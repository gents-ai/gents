import { useHomeDid } from "@/ui/hooks/useClient";
import { isLocalNode } from "@/ui/lib/firstRun";
import { supportsLoopback } from "./automation";
import type { NodeView } from "@/hooks/fleetStore";
import type { Tools } from "@source-inc/gents-desktop-client";
import { AreaRow, ChoiceRow, NumberRow, SwitchRow } from "./editors";
import { DocumentSelection } from "./DocumentSelection";
import { Group, Row } from "./rows";
import { RemoteToolNames } from "./RemoteToolNames";
import { Disclosure } from "@/ui/components/Disclosure";
import { Fragment, useEffect, useState, type ReactNode } from "react";
import { useApp } from "@/ui/app/AppContext";

export const TOOL_LIMIT_DEFAULTS = {
  bashTimeout: 120,
  waitTimeout: 30,
  maxWaitTimeout: 600,
  lspTimeout: 20,
  maxLspTimeout: 300,
} as const;

export const FILE_LIMITS = {
  max_read_chars: { label: "File read byte limit", max: 1_000_000, fallback: "32000" },
  max_list_entries: { label: "File listing entry limit", max: 5_000, fallback: "200" },
  max_matches: { label: "File search match limit", max: 5_000, fallback: "200" },
} as const;

export const BASH_OUTPUT_LIMIT = {
  label: "Bash output bytes shown per stream",
  max: 1_000_000,
  fallback: "16000",
} as const;

export const INSTRUCTION_LIMIT = {
  label: "Workspace instruction byte limit",
  max: 262_144,
  fallback: "32768",
} as const;

export const BACKGROUND_TOOL_CALL_LIMIT = {
  label: "Background calls per request",
  max: 8,
  fallback: "8",
} as const;

type RemoteService = NonNullable<NonNullable<Tools["remote"]>["services"]>[number];

const REMOTE_TIMEOUTS = {
  connect_timeout_secs: { label: "Connection timeout seconds", fallback: 15 },
  discovery_timeout_secs: { label: "Discovery timeout seconds", fallback: 30 },
  timeout_secs: { label: "Tool call timeout seconds", fallback: 300 },
  stale_timeout_secs: { label: "Stale-health timeout seconds", fallback: 120 },
  background_timeout_secs: { label: "Background lifetime seconds", fallback: 36000 },
  wait_timeout_secs: {
    label: "Background wait seconds",
    fallback: TOOL_LIMIT_DEFAULTS.waitTimeout,
  },
  max_wait_timeout_secs: {
    label: "Maximum background wait seconds",
    fallback: TOOL_LIMIT_DEFAULTS.maxWaitTimeout,
  },
} as const;

function advancedChanges(service: RemoteService) {
  return (
    (service.style === "flat" ? 1 : 0) +
    (service.required === true ? 1 : 0) +
    (Object.keys(REMOTE_TIMEOUTS) as (keyof typeof REMOTE_TIMEOUTS)[]).filter(
      (field) =>
        service[field] != null && service[field] !== REMOTE_TIMEOUTS[field].fallback,
    ).length
  );
}

function Note({ children }: { children: ReactNode }) {
  return <p className="px-5 py-3 text-sm text-muted-foreground">{children}</p>;
}

function WholeNumberRow({
  id,
  label,
  value,
  onChange,
  onInvalid,
  placeholder,
  max,
  problemLabel = label,
}: {
  id: string;
  label: string;
  problemLabel?: string;
  value: number | null | undefined;
  onChange: (value: number | null) => void;
  onInvalid: (id: string, label: string | null) => void;
  placeholder: string;
  max?: number;
}) {
  const canonical = value == null ? "" : String(value);
  const [raw, setRaw] = useState(canonical);
  const showing = `${id}\u0000${canonical}`;
  const [shownFor, setShownFor] = useState(showing);
  if (shownFor !== showing) {
    setShownFor(showing);
    setRaw(canonical);
  }
  useEffect(() => {
    onInvalid(id, null);
  }, [canonical, id, onInvalid]);
  useEffect(() => () => onInvalid(id, null), [id, onInvalid]);
  return (
    <NumberRow
      id={id}
      label={label}
      value={raw}
      placeholder={placeholder}
      onChange={(text) => {
        setRaw(text);
        const valid =
          text === "" ||
          (/^[1-9]\d*$/.test(text) &&
            Number.isSafeInteger(Number(text)) &&
            (max === undefined || Number(text) <= max));
        onInvalid(
          id,
          valid
            ? null
            : max === undefined
              ? problemLabel
              : `${problemLabel} (at most ${max.toLocaleString("en-US")})`,
        );
        if (valid) onChange(text === "" ? null : Number(text));
      }}
    />
  );
}

export function parseToolGroups(value: string): Partial<Tools> | null {
  try {
    const parsed: unknown = JSON.parse(value);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
    const document = parsed as Partial<Tools>;
    for (const key of [
      "host",
      "remote",
      "agents",
      "built_ins",
      "datastore",
      "integrations",
      "self_config",
    ] as const) {
      const group = document[key];
      if (group != null && (typeof group !== "object" || Array.isArray(group)))
        return null;
    }
    for (const list of [
      document.agents?.target_ids,
      document.datastore?.datastore_tool_surface_ids,
    ]) {
      if (
        list != null &&
        (!Array.isArray(list) || list.some((id) => typeof id !== "string"))
      )
        return null;
    }
    if (
      document.remote?.services != null &&
      (!Array.isArray(document.remote.services) ||
        document.remote.services.some(
          (service) =>
            !service ||
            typeof service !== "object" ||
            typeof service.mcp_service_id !== "string" ||
            (service.tool_names != null &&
              (!Array.isArray(service.tool_names) ||
                service.tool_names.some((name) => typeof name !== "string"))),
        ))
    )
      return null;
    return document;
  } catch {
    return null;
  }
}

export function ToolGroupControls({
  bashMode,
  value,
  onChange,
  deployment,
  onCreateTarget,
  onInvalid,
}: {
  value: string;
  onChange: (value: string) => void;
  bashMode: NonNullable<NonNullable<Tools["host"]>["bash"]>["mode"];
  deployment: NodeView;
  onCreateTarget: (agentDid: string) => void;
  onInvalid: (id: string, label: string | null) => void;
}) {
  const {
    actions: { testToolService },
  } = useApp();
  const local = isLocalNode(deployment, useHomeDid());
  const groups = parseToolGroups(value);
  if (!groups)
    return (
      <p role="alert" className="mb-4 text-sm text-destructive">
        Repair the canonical JSON to use the guided controls.
      </p>
    );
  const loopback = supportsLoopback(bashMode, groups.host?.bash?.execution_mode);
  const update = <K extends keyof Tools>(
    key: K,
    patch: Partial<NonNullable<Tools[K]>>,
  ) =>
    onChange(
      JSON.stringify(
        { ...groups, [key]: { ...(groups[key] as object), ...patch } },
        null,
        2,
      ),
    );
  const flags = <K extends "built_ins" | "self_config" | "agents" | "datastore">(
    key: K,
    entries: [keyof NonNullable<Tools[K]>, string, boolean?][],
  ) =>
    entries.map(([field, label, unsetIsOn]) => (
      <SwitchRow
        key={String(field)}
        id={`tools-${key}-${String(field)}`}
        label={label}
        checked={
          unsetIsOn
            ? (groups[key] as NonNullable<Tools[K]> | undefined)?.[field] !== false
            : (groups[key] as NonNullable<Tools[K]> | undefined)?.[field] === true
        }
        onChange={(checked) =>
          update(key, { [field]: checked } as Partial<NonNullable<Tools[K]>>)
        }
      />
    ));
  const seconds = (
    id: string,
    label: string,
    value: number | null | undefined,
    onValidChange: (value: number | null) => void,
    placeholder: string,
    problemLabel?: string,
  ) => (
    <WholeNumberRow
      id={id}
      label={label}
      problemLabel={problemLabel}
      value={value}
      placeholder={placeholder}
      onInvalid={onInvalid}
      onChange={onValidChange}
    />
  );
  const fileLimit = (field: keyof typeof FILE_LIMITS) => (
    <WholeNumberRow
      id={`tools-files-${field.replace(/_/g, "-")}`}
      label={FILE_LIMITS[field].label}
      value={groups.host?.files?.[field]}
      placeholder={FILE_LIMITS[field].fallback}
      max={FILE_LIMITS[field].max}
      onInvalid={onInvalid}
      onChange={(value) =>
        update("host", { files: { ...groups.host?.files, [field]: value } })
      }
    />
  );
  const bashOutputLimit = (
    <WholeNumberRow
      id="tools-bash-max-output-chars"
      label={BASH_OUTPUT_LIMIT.label}
      value={groups.host?.bash?.max_output_chars}
      placeholder={BASH_OUTPUT_LIMIT.fallback}
      max={BASH_OUTPUT_LIMIT.max}
      onInvalid={onInvalid}
      onChange={(max_output_chars) =>
        update("host", { bash: { ...groups.host?.bash, max_output_chars } })
      }
    />
  );
  const instructionLimit = (
    <WholeNumberRow
      id="tools-host-max-instruction-chars"
      label={INSTRUCTION_LIMIT.label}
      value={groups.host?.max_instruction_chars}
      placeholder={INSTRUCTION_LIMIT.fallback}
      max={INSTRUCTION_LIMIT.max}
      onInvalid={onInvalid}
      onChange={(max_instruction_chars) => update("host", { max_instruction_chars })}
    />
  );
  const backgroundCallLimit = (
    <WholeNumberRow
      id="tools-host-max-background-tool-calls"
      label={BACKGROUND_TOOL_CALL_LIMIT.label}
      value={groups.host?.max_background_tool_calls}
      placeholder={BACKGROUND_TOOL_CALL_LIMIT.fallback}
      max={BACKGROUND_TOOL_CALL_LIMIT.max}
      onInvalid={onInvalid}
      onChange={(max_background_tool_calls) =>
        update("host", { max_background_tool_calls })
      }
    />
  );
  return (
    <>
      <Group title="Host execution policy">
        <ChoiceRow
          id="tools-bash-execution"
          label="Bash execution restrictions"
          value={groups.host?.bash?.execution_mode ?? ""}
          items={[
            { value: "", label: "Mode-derived policy" },
            { value: "read_only", label: "Read only" },
            { value: "workspace_write", label: "Workspace write" },
            { value: "artifact_write", label: "Artifact write" },
            { value: "unrestricted", label: "Unrestricted" },
          ]}
          onChange={(mode) =>
            update("host", {
              bash: {
                ...groups.host?.bash,
                execution_mode: mode
                  ? (mode as NonNullable<
                      NonNullable<Tools["host"]>["bash"]
                    >["execution_mode"])
                  : null,
              },
            })
          }
        />
        {fileLimit("max_read_chars")}
        {fileLimit("max_list_entries")}
        {fileLimit("max_matches")}
        {bashOutputLimit}
        {instructionLimit}
        <Note>
          A shared tool-result limit can further shorten the combined output sent to the
          model.
        </Note>
        {seconds(
          "tools-bash-timeout",
          "Bash timeout seconds",
          groups.host?.bash?.timeout_secs,
          (timeout_secs) =>
            update("host", { bash: { ...groups.host?.bash, timeout_secs } }),
          `Host default (${TOOL_LIMIT_DEFAULTS.bashTimeout})`,
        )}
        {seconds(
          "tools-bash-max-timeout",
          "Maximum bash timeout seconds",
          groups.host?.bash?.max_timeout_secs,
          (max_timeout_secs) =>
            update("host", { bash: { ...groups.host?.bash, max_timeout_secs } }),
          "Bash timeout, else host maximum",
        )}
        {backgroundCallLimit}
        {seconds(
          "tools-bash-background-timeout",
          "Background lifetime seconds",
          groups.host?.bash?.background_timeout_secs,
          (background_timeout_secs) =>
            update("host", {
              bash: { ...groups.host?.bash, background_timeout_secs },
            }),
          "36000",
        )}
        <ChoiceRow
          id="tools-bash-network"
          label="Bash network access"
          description={
            loopback
              ? "On Linux, localhost is private to each command. On macOS, it includes host services."
              : "Localhost access requires command access with Workspace write or Artifact write."
          }
          error={
            !loopback && groups.host?.bash?.network_mode === "loopback"
              ? "Choose a bounded write mode or change network access."
              : undefined
          }
          value={groups.host?.bash?.network_mode ?? ""}
          items={[
            { value: "", label: "Runtime default" },
            { value: "inherit", label: "Inherit" },
            { value: "disabled", label: "Disabled" },
            ...(loopback || groups.host?.bash?.network_mode === "loopback"
              ? [{ value: "loopback", label: "Localhost only" }]
              : []),
            { value: "enabled", label: "Enabled" },
          ]}
          onChange={(mode) =>
            update("host", {
              bash: {
                ...groups.host?.bash,
                network_mode: mode
                  ? (mode as "inherit" | "disabled" | "loopback" | "enabled")
                  : null,
              },
            })
          }
        />
      </Group>
      <Group title="Runtime tools">
        {flags("built_ins", [
          ["enable_goal_tools", "Read and update goals"],
          ["enable_goal_creation", "Create goals"],
          ["enable_session_history_tool", "Session history", true],
          ["enable_memory_tool", "Persistent memory", true],
          ["enable_context_budget", "Context budget"],
        ])}
      </Group>
      <Group title="Self-configuration">
        {flags("self_config", [
          ["enable_self_config", "Can change this node's configuration"],
          ["enable_pack_install", "Install packs"],
          [
            "enable_pack_authority",
            "Grant plugin permissions and compile plugin source",
          ],
          ["self_config_no_lockout", "Prevent self-configuration lockout"],
          ["self_config_preview", "Preview configuration changes"],
        ])}
        <Note>
          Permissions are independent opt-ins. Process authority remains the ceiling.
        </Note>
      </Group>
      <Group title="Agent sessions">
        {flags("agents", [["enabled", "Start and message agent sessions"]])}
        <DocumentSelection
          label="Agent targets"
          description="The agents this one may start with agent new. Once agent sessions are enabled it can message and list sessions on this node without a target."
          options={(deployment.agentTargets ?? []).map((target) => ({
            value: target.target_id,
            label: target.name,
            description: `${target.agent_did}${target.target_node_did !== deployment.nodeDid ? ` · ${target.target_node_did}` : ""}`,
          }))}
          selected={groups.agents?.target_ids ?? []}
          onChange={(ids) => update("agents", { target_ids: ids.length ? ids : null })}
        />
        <ChoiceRow
          id="tools-create-target"
          label="Add a local delegation target"
          description="Created with Save; select it above to grant access."
          value=""
          items={[
            { value: "", label: "Choose an agent…" },
            ...deployment.agentConfigs
              .filter(
                (agent) =>
                  !deployment.agentTargets.some(
                    (target) =>
                      target.target_node_did === deployment.nodeDid &&
                      target.agent_did === agent.agent_did,
                  ),
              )
              .map((agent) => ({
                value: agent.agent_did,
                label: agent.display_name ?? agent.agent_did,
              })),
          ]}
          onChange={(id) => {
            if (id) onCreateTarget(id);
          }}
        />
      </Group>
      <Group title="Remote Tools">
        <DocumentSelection
          label="Remote services"
          options={deployment.toolServiceRegistries.map((service) => ({
            value: service.service_id,
            label: service.display_name ?? service.service_id,
            description: service.description,
          }))}
          selected={(groups.remote?.services ?? []).map(
            (service) => service.mcp_service_id,
          )}
          onChange={(ids) =>
            update("remote", {
              services: ids.length
                ? ids.map(
                    (id) =>
                      groups.remote?.services?.find(
                        (service) => service.mcp_service_id === id,
                      ) ?? { mcp_service_id: id, tool_names: null },
                  )
                : null,
            })
          }
        />
        {(groups.remote?.services ?? []).map((service, index) => {
          const registry = deployment.toolServiceRegistries.find(
            (row) => row.service_id === service.mcp_service_id,
          );
          const name = registry?.display_name ?? service.mcp_service_id;
          const patch = (change: Partial<RemoteService>) =>
            update("remote", {
              services: groups.remote!.services!.map((row, i) =>
                i === index ? { ...row, ...change } : row,
              ),
            });
          const timeout = (field: keyof typeof REMOTE_TIMEOUTS, id: string) =>
            seconds(
              `remote-${id}-${service.mcp_service_id}`,
              REMOTE_TIMEOUTS[field].label,
              service[field],
              (value) => patch({ [field]: value }),
              String(REMOTE_TIMEOUTS[field].fallback),
              `${name}: ${REMOTE_TIMEOUTS[field].label.toLowerCase()}`,
            );
          const granted = service.tool_names?.length ?? 0;
          const changed = advancedChanges(service);
          return (
            <Fragment key={service.mcp_service_id}>
              <Row
                label={<span className="font-medium">{name}</span>}
                description={
                  granted
                    ? `${granted === 1 ? "1 tool" : `${granted} tools`} granted.`
                    : "No tools granted yet. List or discover them below; until then this service gives the agent nothing."
                }
              />
              <RemoteToolNames
                key={JSON.stringify([deployment.nodeDid, registry])}
                local={local}
                id={`remote-tools-${service.mcp_service_id}`}
                label={`${name} tool names`}
                selected={service.tool_names ?? []}
                onChange={(names) => patch({ tool_names: names.length ? names : null })}
                discover={async () => {
                  if (!registry) throw new Error("Remote service is unavailable");
                  const result = await testToolService({
                    serviceId: registry.service_id,
                    hostname: registry.hostname ?? null,
                    tailscaleIp: registry.tailscale_ip ?? null,
                    lanIp: registry.lan_ip ?? null,
                    mcpPort: registry.mcp_port ?? null,
                    mcpPath: registry.mcp_path ?? null,
                  });
                  if (result.error) throw new Error(result.error);
                  return result.tools;
                }}
              />
              <DocumentSelection
                label={`${name} background tools`}
                options={(service.tool_names ?? []).map((tool) => ({
                  value: tool,
                  label: tool,
                }))}
                selected={service.background_tool_names ?? []}
                onChange={(names) =>
                  patch({ background_tool_names: names.length ? names : null })
                }
              />
              <Disclosure
                summary={`${name}: presentation, admission and timeouts${changed ? ` · ${changed} changed from the defaults` : ""}`}
                summaryClassName="px-5 py-4"
              >
                <div className="divide-y divide-border/60 border-t border-border/60">
                  <ChoiceRow
                    id={`remote-style-${service.mcp_service_id}`}
                    label="Remote tool presentation"
                    value={service.style ?? "discovery"}
                    items={[
                      { value: "discovery", label: "Discover tools on demand" },
                      { value: "flat", label: "Expose selected tools directly" },
                    ]}
                    onChange={(style) =>
                      patch({ style: style as "flat" | "discovery" })
                    }
                  />
                  <SwitchRow
                    id={`remote-required-${service.mcp_service_id}`}
                    label="Required for admission"
                    description="Block new work while this selected service is unavailable."
                    checked={service.required === true}
                    onChange={(required) => patch({ required })}
                  />
                  {timeout("connect_timeout_secs", "connect-timeout")}
                  {timeout("discovery_timeout_secs", "discovery-timeout")}
                  {timeout("timeout_secs", "call-timeout")}
                  {timeout("stale_timeout_secs", "stale-timeout")}
                  {timeout("background_timeout_secs", "background-timeout")}
                  {timeout("wait_timeout_secs", "wait-timeout")}
                  {timeout("max_wait_timeout_secs", "max-wait-timeout")}
                </div>
              </Disclosure>
            </Fragment>
          );
        })}
      </Group>
      <Group title="Datastore">
        {flags("datastore", [["enable_defra_query", "Query datastore"]])}
        <DocumentSelection
          label="Datastore surfaces"
          options={(deployment.datastoreToolSurfaces ?? []).map((surface) => ({
            value: surface.surface_id,
            label: surface.display_name ?? surface.surface_id,
          }))}
          selected={groups.datastore?.datastore_tool_surface_ids ?? []}
          onChange={(ids) =>
            update("datastore", { datastore_tool_surface_ids: ids.length ? ids : null })
          }
        />
      </Group>
      <Group title="Integrations">
        <SwitchRow
          id="tools-lsp"
          label="Language server tools"
          description="Uses configured language servers and the selected host root. Additional language-server settings remain in canonical JSON."
          checked={groups.integrations?.lsp != null}
          onChange={(enabled) => update("integrations", { lsp: enabled ? {} : null })}
        />
        {groups.integrations?.lsp != null && (
          <>
            <AreaRow
              id="tools-lsp-config"
              label="Language server configuration"
              description="Runtime-owned language-server flags and catalog overrides."
              value={groups.integrations.lsp.config ?? ""}
              onChange={(config) =>
                update("integrations", {
                  lsp: { ...groups.integrations?.lsp, config: config || null },
                })
              }
              rows={5}
              mono
              stacked
            />
            {seconds(
              "tools-lsp-timeout",
              "Language server action timeout seconds",
              groups.integrations.lsp.timeout_secs,
              (timeout_secs) =>
                update("integrations", {
                  lsp: { ...groups.integrations?.lsp, timeout_secs },
                }),
              String(TOOL_LIMIT_DEFAULTS.lspTimeout),
            )}
            {seconds(
              "tools-lsp-max-timeout",
              "Maximum language server timeout seconds",
              groups.integrations.lsp.max_timeout_secs,
              (max_timeout_secs) =>
                update("integrations", {
                  lsp: { ...groups.integrations?.lsp, max_timeout_secs },
                }),
              String(TOOL_LIMIT_DEFAULTS.maxLspTimeout),
            )}
          </>
        )}
      </Group>
    </>
  );
}
