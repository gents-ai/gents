import type { NodeView } from "@/hooks/fleetStore";
import { setEnabled } from "./enabled";
import { useState } from "react";
import { MoreHorizontal } from "lucide-react";
import type { AgentView } from "@source-inc/gents-desktop-client";
import { Button } from "@gents/ui/components/button";
import { Switch } from "@gents/ui/components/switch";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@gents/ui/components/dropdown-menu";
import { toast } from "sonner";
import { href, navigate } from "@/ui/lib/router";
import { agentReadiness } from "@/ui/lib/agent-readiness";
import { shortAccess } from "@/ui/screens/behavior";
import { AgentInitials } from "@/ui/screens/parts";
import { ListDetail } from "./ListDetail";
import { toastFailure } from "@/ui/lib/failure";
import { agentOf } from "@/ui/lib/agents";
import { useApp } from "@/ui/app/AppContext";
import type { ShellActions } from "@/hooks/shellActions";
import { listNames, newAgentView } from "./behaviorDraft";
import { AgentEditor } from "./BehaviorEditor";
import { NEW_ITEM } from "./draftItems";
import { NewItemPage, sectionRoute } from "./CrudPanel";
import { useHidden } from "@/ui/lib/hidden";
import { preferences } from "@/ui/preferences";
import { pageConnection } from "@/ui/lib/nodeConnection";
import { ConnectionPlaceholder, StaleNotice } from "@/ui/screens/NodeConnectionState";

export async function saveDefault(
  changeConfig: ShellActions["changeConfig"],
  deployment: NodeView,
  agentDid: string,
) {
  await changeConfig("setDefaultAgent", {
    nodeDid: deployment.nodeDid,
    agentDid,
  });
}

export const DEFAULT_STAYS_ENABLED =
  "The default agent stays enabled. Choose another default before turning it off.";

function RowControls({
  deployment,
  agent,
  inEditor = false,
}: {
  deployment: NodeView;
  agent: AgentView;
  inEditor?: boolean;
}) {
  const { changeConfig } = useApp().actions;
  const hidden = useHidden().agent(deployment.nodeDid, agent.agentDid);
  const [busy, setBusy] = useState(false);
  const keptOn = agent.enabled && agent.isDefault;
  const toggle = async (next: boolean) => {
    setBusy(true);
    try {
      await setEnabled(changeConfig, deployment.nodeDid, "Agent", agent.agentDid, next);
      toast(`${agent.displayName} is ${next ? "enabled" : "disabled"}`);
    } catch (e) {
      toastFailure(`turn it ${next ? "on" : "off"}`, e);
    } finally {
      setBusy(false);
    }
  };
  const makeDefault = async () => {
    try {
      await saveDefault(changeConfig, deployment, agent.agentDid);
      toast(
        agent.enabled
          ? "Default agent set"
          : `${agent.displayName} is enabled and is now the default`,
      );
    } catch (e) {
      toastFailure("set the default agent", e);
    }
  };
  return (
    <div
      className="flex items-center gap-1"
      data-testid={inEditor ? "agent-status" : "agent-row-controls"}
    >
      {hidden && !inEditor && (
        <Button
          variant="outline"
          size="sm"
          aria-label={`Show ${agent.displayName}`}
          onClick={() =>
            preferences.setAgentHidden(deployment.nodeDid, agent.agentDid, false)
          }
        >
          Show
        </Button>
      )}
      <span
        className="flex items-center gap-2.5 px-1 text-sm"
        title={keptOn ? DEFAULT_STAYS_ENABLED : undefined}
      >
        {inEditor && (agent.enabled ? "Enabled" : "Disabled")}
        <Switch
          aria-label={`${agent.displayName} is ${agent.enabled ? "enabled" : "disabled"}`}
          aria-description={keptOn ? DEFAULT_STAYS_ENABLED : undefined}
          checked={agent.enabled}
          disabled={busy || keptOn}
          onCheckedChange={(v) => void toggle(v)}
        />
      </span>
      <DropdownMenu>
        <DropdownMenuTrigger
          render={
            <Button
              variant="quiet"
              size="icon-sm"
              aria-label={`More for ${agent.displayName}`}
            />
          }
        >
          <MoreHorizontal />
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="w-auto min-w-44">
          <DropdownMenuGroup>
            <DropdownMenuItem
              className="whitespace-nowrap"
              disabled={agent.isDefault}
              onClick={() => void makeDefault()}
            >
              {agent.isDefault ? (
                "The default agent"
              ) : (
                <span className="flex flex-col">
                  <span>Make default</span>
                  {!agent.enabled && (
                    <span className="text-xs text-muted-foreground">
                      Also enables it
                    </span>
                  )}
                </span>
              )}
            </DropdownMenuItem>
            {!inEditor && (
              <DropdownMenuItem
                className="whitespace-nowrap"
                render={
                  <a
                    href={href({
                      name: "agent",
                      nodeDid: deployment.nodeDid,
                      section: "agents",
                      item: agent.agentDid,
                    })}
                  />
                }
              >
                Edit
              </DropdownMenuItem>
            )}
            <DropdownMenuItem
              className="whitespace-nowrap"
              onClick={() =>
                preferences.setAgentHidden(deployment.nodeDid, agent.agentDid, !hidden)
              }
            >
              {hidden ? "Show in menus" : "Hide from menus"}
            </DropdownMenuItem>
          </DropdownMenuGroup>
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  );
}

export function AgentsPanel({
  deployment,
  agentDid,
}: {
  deployment: NodeView;
  agentDid?: string;
}) {
  const base = sectionRoute(deployment.nodeDid, "agents");
  const hidden = useHidden();
  const connection = pageConnection(deployment, deployment.agents.length > 0);
  const inUse = new Set(deployment.agents.map((b) => b.contextId));
  const unusedContexts = deployment.contexts.filter(
    (c) => !inUse.has(c.context_id),
  ).length;
  const byContext = new Map<string, AgentView[]>();
  for (const b of deployment.agents) {
    if (!b.contextId) continue;
    const list = byContext.get(b.contextId);
    if (list) list.push(b);
    else byContext.set(b.contextId, [b]);
  }
  const contextIds = new Set(deployment.contexts.map((c) => c.context_id));
  const line = (b: AgentView) => {
    const readiness = agentReadiness(deployment, b.agentDid);
    if (!readiness.ready) return `unavailable: ${readiness.reason}`;
    const e = deployment.agentEnvironments.find((x) => x.agentDid === b.agentDid);
    const sharing = (b.contextId ? (byContext.get(b.contextId) ?? []) : []).filter(
      (x) => x.agentDid !== b.agentDid,
    );
    return [
      e?.modelName ?? "no backend",
      `files ${shortAccess(e?.fileAccess)}`,
      `bash ${shortAccess(e?.bashAccess)}`,
      ...(!b.contextId || !contextIds.has(b.contextId) ? ["no instructions"] : []),
      ...(sharing.length
        ? [`shared with ${listNames(sharing.map((x) => x.displayName))}`]
        : []),
    ].join(" · ");
  };
  /* a saved agent's id is not expected to be the draft's item, but nothing
     stops another writer from using it; the saved one wins */
  if (agentDid === NEW_ITEM && !agentOf(deployment, NEW_ITEM))
    return (
      <NewItemPage
        key={deployment.nodeDid}
        base={base}
        back="Agents"
        fresh={() => newAgentView(deployment)}
      >
        {(agent, draft) => (
          <AgentEditor deployment={deployment} agent={agent} draft={draft} />
        )}
      </NewItemPage>
    );
  return (
    <>
      {!agentDid && (
        <p
          data-testid="agents-intro"
          className="mb-6 max-w-prose text-sm text-muted-foreground"
        >
          Each session runs on one agent. An agent chooses the model and a context, the
          instructions, tools and skills it works with.{" "}
          <a
            href={href({ ...base, section: "contexts" })}
            className="text-foreground underline-offset-2 hover:underline"
          >
            Contexts
          </a>
        </p>
      )}
      {!agentDid && connection?.kind === "stale" && (
        <StaleNotice state={connection} className="mb-3" />
      )}
      <ListDetail
        base={base}
        item={agentDid}
        toolbar={(id) => {
          const b = agentOf(deployment, id);
          return b ? <RowControls deployment={deployment} agent={b} inEditor /> : null;
        }}
        rows={[...deployment.agents]
          .sort((a, b) => Number(b.isDefault) - Number(a.isDefault))
          .map((b) => ({
            tags: b.tags,
            id: b.agentDid,
            title: b.displayName,
            titleNote: b.isDefault ? "Default" : undefined,
            /* left out of the agent picker and search on this device */
            hidden: hidden.agent(deployment.nodeDid, b.agentDid),
            meta: line(b),
            metaMono: true,
            trailing: <RowControls deployment={deployment} agent={b} />,
            icon: (
              <AgentInitials
                name={b.displayName}
                className="size-6 border-0 bg-transparent text-[10px]"
              />
            ),
          }))}
        createLabel="New agent"
        empty={
          connection && connection.kind !== "stale" ? (
            <ConnectionPlaceholder state={connection} className="py-0" />
          ) : (
            "No agents yet. An agent is what a session is told, what it may use, and what model runs it."
          )
        }
        onCreate={() => navigate({ ...base, item: NEW_ITEM })}
        detail={(id) => {
          const agent = agentOf(deployment, id)!;
          return (
            <AgentEditor key={agent.agentDid} deployment={deployment} agent={agent} />
          );
        }}
      />
      {!agentDid && unusedContexts > 0 && (
        <p data-testid="unused-contexts" className="mt-3 text-sm text-muted-foreground">
          {unusedContexts === 1
            ? "1 context isn’t used by any agent"
            : `${unusedContexts} contexts aren’t used by any agent`}{" "}
          ·{" "}
          <a
            href={href({ ...base, section: "contexts" })}
            className="text-foreground underline-offset-2 hover:underline"
          >
            Review
          </a>
        </p>
      )}
    </>
  );
}
