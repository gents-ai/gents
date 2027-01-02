import { useHomeDid } from "@/ui/hooks/useClient";
import { isLocalNode } from "@/ui/lib/firstRun";
import { supportsLoopback, toolsLabel } from "./automation";
import type { NodeView } from "@/hooks/fleetStore";
import type { Tools, AgentTargetDocument } from "@source-inc/gents-desktop-client";
import { deleteBlocker } from "./dependents";
import {
  AreaRow,
  ChoiceRow,
  DraftActions,
  FactRow,
  SwitchRow,
  TextRow,
  PathRow,
} from "./editors";
import {
  focusFirstProblem,
  newId,
  optionalAbsolutePath,
  problemOf,
  useDraft,
} from "./draft";
import { CrudPanel, sectionRoute, type ItemDraft } from "./CrudPanel";
import { DeleteButton } from "./ListDetail";
import { Group, Unfold } from "./rows";
import { ToolsSummary, ToolsUsedBy } from "./ToolsSummary";
import {
  BACKGROUND_TOOL_CALL_LIMIT,
  BASH_OUTPUT_LIMIT,
  FILE_LIMITS,
  INSTRUCTION_LIMIT,
  TOOL_LIMIT_DEFAULTS,
  ToolGroupControls,
} from "./ToolGroupControls";
import { RowMenu } from "./RowMenu";
import { useCallback, useState } from "react";
import { useApp } from "@/ui/app/AppContext";
import { Disclosure } from "@/ui/components/Disclosure";

export function newToolsDocument(deployment: NodeView): Tools {
  return {
    tools_id: newId("tools"),
    node_did: deployment.nodeDid,
    display_name: "",
    host: { files: { mode: "ReadOnly" }, bash: { mode: "Off" } },
  };
}

const ROOT = "Workspace root";

export function parseAdvancedTools(
  text: string,
  deployment: NodeView,
  pendingTargets: readonly { target_id: string }[],
): Partial<Tools> {
  let advanced: Partial<Tools>;
  try {
    advanced = JSON.parse(text) as Partial<Tools>;
  } catch {
    throw new Error("Advanced configuration must be valid JSON");
  }
  if (!advanced || typeof advanced !== "object" || Array.isArray(advanced))
    throw new Error("Advanced configuration must be a JSON object");
  const allowed = new Set([
    "host",
    "remote",
    "agents",
    "built_ins",
    "datastore",
    "integrations",
    "self_config",
    "tags",
  ]);
  const unknown = Object.keys(advanced).find((key) => !allowed.has(key));
  if (unknown) throw new Error(`Unknown advanced configuration field: ${unknown}`);
  if ("tools_id" in advanced || "node_did" in advanced || "display_name" in advanced)
    throw new Error("IDs and display name are edited in their dedicated fields");
  const positiveWholeNumber = (label: string, value: unknown) => {
    if (
      value != null &&
      (typeof value !== "number" || !Number.isInteger(value) || value < 1)
    )
      throw new Error(`${label} must be a positive whole number`);
  };
  const boundedSeconds = (
    label: string,
    authored: number | null | undefined,
    maximum: number | null | undefined,
    fallback: number,
    maximumFallback?: number,
  ) => {
    const effective = authored ?? fallback;
    const effectiveMaximum = maximum ?? maximumFallback ?? effective;
    if (effectiveMaximum < effective)
      throw new Error(`${label} maximum must be at least its default`);
  };
  for (const [label, value] of [
    ["Bash timeout", advanced.host?.bash?.timeout_secs],
    ["Maximum bash timeout", advanced.host?.bash?.max_timeout_secs],
    ["Background bash timeout", advanced.host?.bash?.background_timeout_secs],
    ["Bash wait timeout", advanced.host?.bash?.wait_timeout_secs],
    ["Maximum bash wait timeout", advanced.host?.bash?.max_wait_timeout_secs],
    ["Language server timeout", advanced.integrations?.lsp?.timeout_secs],
    ["Maximum language server timeout", advanced.integrations?.lsp?.max_timeout_secs],
  ] as const)
    positiveWholeNumber(label, value);
  for (const [field, { label, max }] of Object.entries(FILE_LIMITS)) {
    const value = advanced.host?.files?.[field as keyof typeof FILE_LIMITS];
    positiveWholeNumber(label, value);
    if (typeof value === "number" && value > max)
      throw new Error(`${label} must be at most ${max.toLocaleString("en-US")}`);
  }
  for (const [{ label, max }, value] of [
    [BASH_OUTPUT_LIMIT, advanced.host?.bash?.max_output_chars],
    [INSTRUCTION_LIMIT, advanced.host?.max_instruction_chars],
    [BACKGROUND_TOOL_CALL_LIMIT, advanced.host?.max_background_tool_calls],
  ] as const) {
    positiveWholeNumber(label, value);
    if (typeof value === "number" && value > max)
      throw new Error(`${label} must be at most ${max.toLocaleString("en-US")}`);
  }
  boundedSeconds(
    "Bash timeout",
    advanced.host?.bash?.timeout_secs,
    advanced.host?.bash?.max_timeout_secs,
    TOOL_LIMIT_DEFAULTS.bashTimeout,
  );
  boundedSeconds(
    "Bash wait timeout",
    advanced.host?.bash?.wait_timeout_secs,
    advanced.host?.bash?.max_wait_timeout_secs,
    TOOL_LIMIT_DEFAULTS.waitTimeout,
    TOOL_LIMIT_DEFAULTS.maxWaitTimeout,
  );
  boundedSeconds(
    "Language server timeout",
    advanced.integrations?.lsp?.timeout_secs,
    advanced.integrations?.lsp?.max_timeout_secs,
    TOOL_LIMIT_DEFAULTS.lspTimeout,
    TOOL_LIMIT_DEFAULTS.maxLspTimeout,
  );
  for (const target of advanced.agents?.target_ids ?? []) {
    if (
      ![...(deployment.agentTargets ?? []), ...pendingTargets].some(
        (row) => row.target_id === target,
      )
    )
      throw new Error(`Unknown agent target: ${target}`);
  }
  for (const service of advanced.remote?.services ?? []) {
    const names = [
      ...new Set((service.tool_names ?? []).map((name) => name.trim()).filter(Boolean)),
    ];
    service.tool_names = names.length ? names : null;
    if (Object.prototype.hasOwnProperty.call(service, "background_tool_names")) {
      const backgroundNames = [
        ...new Set(
          (service.background_tool_names ?? [])
            .map((name) => name.trim())
            .filter(Boolean),
        ),
      ];
      const granted = backgroundNames.filter((name) => names.includes(name));
      service.background_tool_names = granted.length ? granted : null;
    }
    if (
      !deployment.toolServiceRegistries.some(
        (row) => row.service_id === service.mcp_service_id,
      )
    )
      throw new Error(`Unknown remote service: ${service.mcp_service_id}`);
    if (service.tool_names?.some((name) => /[*?]/.test(name)))
      throw new Error("Remote tool names must be exact names, not wildcards");
    for (const [label, value] of [
      ["Remote connection timeout", service.connect_timeout_secs],
      ["Remote discovery timeout", service.discovery_timeout_secs],
      ["Remote call timeout", service.timeout_secs],
      ["Remote stale-health timeout", service.stale_timeout_secs],
      ["Remote background timeout", service.background_timeout_secs],
      ["Remote wait timeout", service.wait_timeout_secs],
      ["Maximum remote wait timeout", service.max_wait_timeout_secs],
    ] as const)
      positiveWholeNumber(label, value);
    boundedSeconds(
      "Remote wait timeout",
      service.wait_timeout_secs,
      service.max_wait_timeout_secs,
      TOOL_LIMIT_DEFAULTS.waitTimeout,
      TOOL_LIMIT_DEFAULTS.maxWaitTimeout,
    );
  }
  for (const surface of advanced.datastore?.datastore_tool_surface_ids ?? []) {
    if (!deployment.datastoreToolSurfaces?.some((row) => row.surface_id === surface))
      throw new Error(`Unknown datastore surface: ${surface}`);
  }
  return advanced;
}

export function ToolsEditor({
  deployment,
  tools,
  embedded = false,
  draft: draftMode,
}: {
  deployment: NodeView;
  embedded?: boolean;
  tools: Tools;
  draft?: ItemDraft;
}) {
  const { changeConfig } = useApp().actions;
  const [invalidLimits, setInvalidLimits] = useState<Record<string, string>>({});
  const [controlsGeneration, setControlsGeneration] = useState(0);
  const [editing, setEditing] = useState(draftMode !== undefined);
  const reportInvalidLimit = useCallback((id: string, label: string | null) => {
    setInvalidLimits((current) => {
      if ((current[id] ?? null) === label) return current;
      const next = { ...current };
      if (label === null) delete next[id];
      else next[id] = label;
      return next;
    });
  }, []);
  const limitError = Object.values(invalidLimits).length
    ? `${Object.values(invalidLimits).join(", ")} must be a positive whole number`
    : null;
  const saved = {
    displayName: tools.display_name ?? "",
    root: tools.host?.root ?? "",
    files: (tools.host?.files?.mode ?? "Off") as "Off" | "ReadOnly" | "ReadWrite",
    bash: (tools.host?.bash?.mode ?? "Off") as "Off" | "ReadOnly" | "Unrestricted",
    background: tools.host?.bash?.background_enabled ?? false,
    pendingTargets: [] as AgentTargetDocument[],
    advanced: JSON.stringify(
      {
        host: tools.host ?? null,
        remote: tools.remote ?? null,
        agents: tools.agents ?? null,
        built_ins: tools.built_ins ?? null,
        datastore: tools.datastore ?? null,
        integrations: tools.integrations ?? null,
        self_config: tools.self_config ?? null,
        tags: tools.tags ?? null,
      },
      null,
      2,
    ),
  };
  const local = isLocalNode(deployment, useHomeDid());
  const workspaceRoot = (value: string) =>
    local ? optionalAbsolutePath(ROOT, value) : value.trim() || null;
  const d = useDraft(
    saved,
    async (next) => {
      if (limitError) throw new Error(limitError);
      const root = workspaceRoot(next.root);
      const advanced = parseAdvancedTools(
        next.advanced,
        deployment,
        next.pendingTargets,
      );
      const advancedHost =
        advanced.host && typeof advanced.host === "object" ? advanced.host : {};
      if (
        next.bash !== "Off" &&
        advancedHost.bash?.network_mode === "loopback" &&
        !supportsLoopback(next.bash, advancedHost.bash.execution_mode)
      ) {
        throw new Error(
          "Localhost access requires workspace write or artifact write execution with command access.",
        );
      }
      const document: Tools = {
        ...tools,
        ...advanced,
        tools_id: tools.tools_id,
        node_did: deployment.nodeDid,
        display_name: next.displayName.trim() || null,
        host: {
          ...advancedHost,
          root,
          files: {
            ...(advancedHost.files ?? {}),
            mode: next.files as NonNullable<
              NonNullable<Tools["host"]>["files"]
            >["mode"],
          },
          bash: {
            ...(advancedHost.bash ?? {}),
            mode: next.bash as NonNullable<NonNullable<Tools["host"]>["bash"]>["mode"],
            background_enabled: next.background,
          },
        },
      };
      if (next.pendingTargets.length) {
        await changeConfig("applyConfigComponents", {
          document: {
            node: { node_did: deployment.nodeDid },
            tools: [document],
            agent_targets: next.pendingTargets,
          },
        });
      } else {
        await changeConfig("saveToolsConfig", { document });
      }
    },
    {
      isNew: draftMode !== undefined,
      problems: (next) => ({
        root: problemOf(() => workspaceRoot(next.root)),
        advanced: problemOf(() =>
          parseAdvancedTools(next.advanced, deployment, next.pendingTargets),
        ),
      }),
    },
  );
  const id = (f: string) => `${tools.tools_id}-${f}`;
  /* its own page opens on what the tools allow; a sheet keeps the form */
  const page = !embedded && !draftMode;
  const draftBash = (() => {
    try {
      const parsed = JSON.parse(d.draft.advanced) as Partial<Tools>;
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        return {
          executionMode: parsed.host?.bash?.execution_mode ?? null,
          networkMode: parsed.host?.bash?.network_mode ?? null,
        };
      }
    } catch {
      /* keep saved bash settings while canonical JSON is temporarily invalid */
    }
    return {
      executionMode: tools.host?.bash?.execution_mode ?? null,
      networkMode: tools.host?.bash?.network_mode ?? null,
    };
  })();
  const identity = (
    <>
      {!draftMode && (
        <FactRow label="Tools ID" mono>
          {tools.tools_id}
        </FactRow>
      )}
      <TextRow
        id={id("name")}
        label="Display name"
        value={d.draft.displayName}
        onChange={(v) => d.set("displayName", v)}
      />
    </>
  );
  return (
    <>
      {page && (
        <>
          <ToolsSummary
            deployment={deployment}
            tools={tools}
            draft={{
              name: d.draft.displayName,
              files: d.draft.files,
              bash: d.draft.bash,
              root: d.draft.root,
              executionMode: draftBash.executionMode,
              networkMode: draftBash.networkMode,
            }}
            edit={{
              open: editing,
              onToggle: () => setEditing((open) => !open),
              controls: id("about"),
            }}
          />
          <Unfold open={editing} id={id("about")}>
            <Group title="About">{identity}</Group>
          </Unfold>
        </>
      )}
      {!page && <ToolsUsedBy deployment={deployment} tools={tools} />}
      <Group title={page ? "Files and commands" : undefined}>
        {!page && identity}
        <PathRow
          id={id("root")}
          label={ROOT}
          local={local}
          description="The directory file and command tools are confined to."
          value={d.draft.root}
          onChange={(v) => d.set("root", v)}
          error={d.problems.root}
        />
        <ChoiceRow
          id={id("files")}
          label="Files"
          value={d.draft.files}
          onChange={(v) => d.set("files", v as "Off" | "ReadOnly" | "ReadWrite")}
          items={[
            { value: "Off", label: "Off" },
            { value: "ReadOnly", label: "Read only" },
            { value: "ReadWrite", label: "Read / write" },
          ]}
        />
        <ChoiceRow
          id={id("bash")}
          label="Bash"
          value={d.draft.bash}
          onChange={(v) => d.set("bash", v as "Off" | "ReadOnly" | "Unrestricted")}
          items={[
            { value: "Off", label: "Off" },
            { value: "ReadOnly", label: "Read only" },
            { value: "Unrestricted", label: "Unrestricted" },
          ]}
        />
        <SwitchRow
          id={id("background")}
          label="Background processes"
          description="Permit background execution for the selected bash capability."
          checked={d.draft.background}
          onChange={(v) => d.set("background", v)}
        />
      </Group>
      <ToolGroupControls
        bashMode={d.draft.bash}
        key={controlsGeneration}
        onInvalid={reportInvalidLimit}

        value={d.draft.advanced}
        onChange={(value) => d.set("advanced", value)}
        deployment={{
          ...deployment,
          agentTargets: [
            ...(deployment.agentTargets ?? []),
            ...d.draft.pendingTargets.filter(
              (target) =>
                !deployment.agentTargets?.some(
                  (saved) => saved.target_id === target.target_id,
                ),
            ),
          ],
        }}
        onCreateTarget={(agentDid) => {
          const agent = deployment.agentConfigs.find(
            (row) => row.agent_did === agentDid,
          );
          if (!agent) return;
          const target: AgentTargetDocument = {
            target_id: newId("target"),
            node_did: deployment.nodeDid,
            target_node_did: deployment.nodeDid,
            agent_did: agentDid,
            name: agent.display_name ?? agentDid,
            description: agent.description ?? null,
          };
          d.set("pendingTargets", [...d.draft.pendingTargets, target]);
        }}
      />
      <Group title="Advanced tool groups">
        <Disclosure summary="Canonical JSON" summaryClassName="px-5 py-4">
          <AreaRow
            id={id("advanced")}
            label="Canonical JSON"
            stacked
            expandedByDefault
            description="Host limits, MCP grants, agent targets, built-ins, datastore, integrations, self-config, and tags. Invalid or unknown fields are rejected before persistence."
            value={d.draft.advanced}
            onChange={(v) => d.set("advanced", v)}
            error={d.problems.advanced}
            rows={12}
            mono
          />
        </Disclosure>
      </Group>
      <DraftActions
        draft={d}
        fields={{ root: id("root"), advanced: id("advanced") }}
        dirty={d.dirty || limitError !== null}
        error={limitError ?? d.error}
        saveLabel={draftMode ? "Create" : undefined}
        onSave={() => {
          if (limitError) {
            focusFirstProblem(
              invalidLimits,
              Object.fromEntries(Object.keys(invalidLimits).map((id) => [id, id])),
            );
            return;
          }
          if (draftMode) {
            void d.save().then((ok) => ok && draftMode.onSaved(tools.tools_id));
            return;
          }
          void d.save();
        }}
        onCancel={() => {
          if (draftMode) {
            draftMode.onCancel();
            return;
          }
          d.reset();
          setInvalidLimits({});
          setControlsGeneration((current) => current + 1);
        }}
      />
      {!embedded && !draftMode && (
        <DeleteButton
          label={toolsLabel(deployment, tools)}
          blocked={deleteBlocker(deployment, "tools", tools.tools_id)}
          base={sectionRoute(deployment.nodeDid, "tools")}
          onDelete={() =>
            changeConfig("deleteToolsConfig", {
              toolsId: tools.tools_id,
              nodeDid: deployment.nodeDid,
            })
          }
        />
      )}
    </>
  );
}

export function ToolsPanel({
  deployment,
  item,
}: {
  deployment: NodeView;
  item?: string;
}) {
  const { changeConfig } = useApp().actions;
  return (
    <CrudPanel
      deployment={deployment}
      section="tools"
      item={item}
      entries={deployment.tools}
      idOf={(t) => t.tools_id}
      row={(t, base) => ({
        title: toolsLabel(deployment, t),
        meta: t.host?.files?.mode ?? "no host tools",
        tags: t.tags,
        trailing: (
          <RowMenu
            name={toolsLabel(deployment, t)}
            base={base}
            id={t.tools_id}
            onDuplicate={async () => {
              const tools_id = newId("tools");
              await changeConfig("saveToolsConfig", {
                document: {
                  ...t,
                  tools_id,
                  display_name: `${toolsLabel(deployment, t)} copy`,
                },
              });
              return tools_id;
            }}
            onDelete={() =>
              changeConfig("deleteToolsConfig", {
                toolsId: t.tools_id,
                nodeDid: deployment.nodeDid,
              })
            }
            blocked={deleteBlocker(deployment, "tools", t.tools_id)}
          />
        ),
      })}
      createLabel="New tools"
      empty="No Tools documents. An agent reaches tools only through its context."
      back="Tools"
      fresh={() => ({
        ...newToolsDocument(deployment),
        display_name: "New tools",
        tags: null,
      })}
      editor={(tools, draft) => (
        <ToolsEditor deployment={deployment} tools={tools} draft={draft} />
      )}
    />
  );
}
