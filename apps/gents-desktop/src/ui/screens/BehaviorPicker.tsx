import { useEffect, useId, useMemo, useRef, useState } from "react";
import { SEARCH_FIELD } from "@/ui/lib/textAssist";
import { ChevronDown, Package, Plus, Search } from "lucide-react";
import { nodeKeyOf, type NodeView } from "@/hooks/fleetStore";
import type { SessionSummary } from "@source-inc/gents-desktop-client";
import { Button } from "@gents/ui/components/button";
import { Popover, PopoverContent, PopoverTrigger } from "@gents/ui/components/popover";
import { cn } from "@gents/ui/lib/utils";
import { ScrollArea } from "@gents/ui/components/scroll-area";
import { AgentSheet } from "./agent/BehaviorSheet";
import { packOrigin, usePackGroups } from "./agent/ListDetail";
import { didTail, isShared, sharedNames, shortAccess } from "./behavior";
import { AgentInitials } from "./parts";
import { agentReadiness } from "@/ui/lib/agent-readiness";
import { useNodeConfigReadOnly } from "@/ui/hooks/useClient";
import { useExclusivePopover } from "@/ui/hooks/useExclusivePopover";
import { NO_SESSIONS, useFleet } from "@/ui/hooks/useFleet";
import { matchesSource } from "@/ui/lib/session-filter";
import { useHidden } from "@/ui/lib/hidden";

const RECENT = 3;

/** Agents of the sessions the person started, most recent first. Sessions
    another session or a task started don't count, so a busy worker never
    crowds out what the person picks. */
export function recentAgentDids(sessions: readonly SessionSummary[]): string[] {
  const ids = sessions
    .filter((c) => c.agentDid && matchesSource(c, "person"))
    .sort((a, b) => (b.createdAt ?? "").localeCompare(a.createdAt ?? ""))
    .map((c) => c.agentDid!);
  return [...new Set(ids)];
}

export function AgentPicker({
  deployment,
  agentDid,
  onChange,
  onAddNode,
}: {
  deployment: NodeView | null;
  agentDid: string | null;
  onChange: (agentDid: string) => void;
  /** where one node is all there is and no node menu shows beside the
      picker: closes the list with "Add node…", which leads here */
  onAddNode?: () => void;
}) {
  const hidden = useHidden();
  if (!deployment) return null;
  const enabled = deployment.agents.filter((b) => b.enabled);
  const chosen = enabled.find((b) => b.agentDid === agentDid) ?? enabled[0];
  if (!chosen) return null;
  /* hidden on this device, unless it is the one chosen */
  const agents = enabled.filter(
    (b) => b === chosen || !hidden.agent(deployment.nodeDid, b.agentDid),
  );
  return (
    <MountedAgentPicker
      deployment={deployment}
      agents={agents}
      chosen={chosen}
      onChange={onChange}
      onAddNode={onAddNode}
    />
  );
}

function MountedAgentPicker({
  deployment,
  agents,
  chosen,
  onChange,
  onAddNode,
}: {
  deployment: NodeView;
  agents: NodeView["agents"];
  chosen: NodeView["agents"][number];
  onChange: (agentDid: string) => void;
  onAddNode?: () => void;
}) {
  const readOnly = useNodeConfigReadOnly(deployment);
  const sessions = useFleet((s) => s.sessionsOf[nodeKeyOf(deployment)] ?? NO_SESSIONS);
  const recentIds = useMemo(() => recentAgentDids(sessions), [sessions]);
  const [query, setQuery] = useState("");
  const [creating, setCreating] = useState(false);
  // Wait for the popover's exit animation so two dialogs are never open at once.
  const createAfterClose = useRef(false);
  const popover = useExclusivePopover(() => setQuery(""));
  const input = useRef<HTMLInputElement>(null);
  const recentLabel = useId();
  /* the field takes what the person types from the moment the list opens */
  useEffect(() => {
    if (popover.open) input.current?.focus();
  }, [popover.open]);
  const describe = (id: string) =>
    deployment.agents.find((b) => b.agentDid === id)?.description ?? "";
  const readiness = (id: string) => agentReadiness(deployment, id);
  const env = (id: string) =>
    deployment.agentEnvironments.find((e) => e.agentDid === id);
  const q = query.trim().toLowerCase();
  const shown = agents.filter(
    (b) =>
      !q ||
      b.displayName.toLowerCase().includes(q) ||
      describe(b.agentDid).toLowerCase().includes(q),
  );
  /* the default leads, then the agents the person started sessions with
     lately, apart, so the rest keep their places; a search ranks by match
     alone */
  const recent = q
    ? []
    : recentIds
        .map((id) => agents.find((b) => b.agentDid === id))
        .filter((b): b is NodeView["agents"][number] => Boolean(b && !b.isDefault))
        .slice(0, RECENT);
  const lifted = new Set(recent.map((b) => b.agentDid));
  /* then the person's own agents; a pack's agents, often stages of its work
     rather than ones to talk to, under its name, folded unless none of the
     person's own show, a search is on, or the chosen agent is among them. A
     recent pack agent stays in its pack too. */
  const own = shown.filter((b) => packOrigin(b.tags) === null);
  const lead = own.filter((b) => b.isDefault);
  const rest = own.filter((b) => !b.isDefault && !lifted.has(b.agentDid));
  const packs = Array.from(
    new Set(
      shown.map((b) => packOrigin(b.tags)).filter((o): o is string => o !== null),
    ),
  ).sort();
  const packGroups = usePackGroups("agent-picker");
  const openByDefault = own.length === 0;
  /* agents that share a name show their DIDs' tails, however the list is searched */
  const shared = sharedNames(agents);
  const tail = (b: NodeView["agents"][number]) =>
    isShared(shared, b.displayName) && (
      <span className="shrink-0 text-xs text-muted-foreground">
        {didTail(b.agentDid)}
      </span>
    );
  const row = (b: NodeView["agents"][number]) => {
    const e = env(b.agentDid);
    const selected = b.agentDid === chosen.agentDid;
    const ready = readiness(b.agentDid);
    return (
      <li key={b.agentDid}>
        <button
          type="button"
          role="option"
          aria-selected={selected}
          title={
            ready.ready
              ? `${e?.modelName ?? "no backend"} · files ${shortAccess(e?.fileAccess)} · bash ${shortAccess(e?.bashAccess)} · net ${e?.networkAccess ?? "disabled"}`
              : `Unavailable: ${ready.reason}`
          }
          onClick={() => {
            onChange(b.agentDid);
            popover.onOpenChange(false);
          }}
          className={cn(
            "flex h-7 w-full min-w-0 items-center gap-2 rounded-md px-2 text-left text-xs hover:bg-accent",
            selected && "bg-muted",
          )}
        >
          <AgentInitials
            name={b.displayName}
            agentDid={b.agentDid}
            shared={isShared(shared, b.displayName)}
            className="size-5 shrink-0 text-[9px]"
          />
          <span className="shrink-0 font-medium">{b.displayName}</span>
          {tail(b)}
          {b.isDefault && (
            <span className="shrink-0 text-xs text-muted-foreground">default</span>
          )}
          {ready.ready ? (
            describe(b.agentDid) && (
              <span className="min-w-0 truncate text-xs text-muted-foreground">
                {describe(b.agentDid)}
              </span>
            )
          ) : (
            <span className="min-w-0 truncate text-xs text-destructive">
              Unavailable
            </span>
          )}
        </button>
      </li>
    );
  };
  return (
    <>
      <Popover
        open={popover.open}
        onOpenChange={(next) => {
          if (next) createAfterClose.current = false;
          popover.onOpenChange(next);
        }}
        onOpenChangeComplete={(next) => {
          const create = !next && createAfterClose.current && !popover.peerPending();
          if (!next) createAfterClose.current = false;
          popover.onOpenChangeComplete(next);
          if (create) setCreating(true);
        }}
      >
        <PopoverTrigger
          render={
            /* the same size as the folder chip beside it under the composer */
            <Button
              variant="ghost"
              size="sm"
              className="h-7 min-w-0 shrink gap-1.5 px-1.5 text-xs font-normal"
            />
          }
          aria-label="Agent"
        >
          <AgentInitials
            name={chosen.displayName}
            agentDid={chosen.agentDid}
            shared={isShared(shared, chosen.displayName)}
            className="size-5 shrink-0 text-[9px]"
          />
          <span className="truncate">{chosen.displayName}</span>
          {tail(chosen)}
          <ChevronDown className="size-3 shrink-0 text-muted-foreground" />
        </PopoverTrigger>
        <PopoverContent
          ref={popover.popupRef}
          aria-label="Choose agent"
          align="start"
          className="w-[min(28rem,calc(100vw-4rem))] gap-0 p-0"
        >
          <div className="flex items-center gap-2 border-b border-border/60 py-1 pr-1 pl-3">
            <Search aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
            <input
              ref={input}
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => {
                /* the first Escape clears a search; the next closes the list */
                if (e.key === "Escape" && query) {
                  e.stopPropagation();
                  setQuery("");
                }
              }}
              {...SEARCH_FIELD}
              placeholder="Search agents"
              aria-label="Search agents"
              className="h-8 min-w-0 flex-1 bg-transparent text-xs outline-none placeholder:text-muted-foreground"
            />
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label="Create new agent"
              title={readOnly ?? "Create new agent"}
              disabled={Boolean(readOnly)}
              onClick={() => {
                createAfterClose.current = true;
                popover.onOpenChange(false);
              }}
            >
              <Plus />
            </Button>
          </div>
          <ScrollArea className="max-h-[min(20rem,calc(var(--available-height)-8rem))] [&_[data-slot=scroll-area-viewport]]:max-h-[inherit]">
            <ul role="listbox" aria-label="Agent" className="p-1">
              {lead.map(row)}
              {recent.length > 0 && (
                <li role="group" aria-labelledby={recentLabel}>
                  <div
                    id={recentLabel}
                    className="px-2 pt-1.5 pb-0.5 text-xs text-muted-foreground"
                  >
                    Recent
                  </div>
                  <ul className="grid">{recent.map(row)}</ul>
                </li>
              )}
              {recent.length > 0 && rest.length > 0 && (
                <li
                  role="separator"
                  aria-hidden
                  className="mx-2 my-1 h-px bg-border/60"
                />
              )}
              {rest.map(row)}
              {own.length + recent.length > 0 && packs.length > 0 && (
                <li
                  role="separator"
                  aria-hidden
                  className="mx-2 my-1 h-px bg-border/60"
                />
              )}
              {packs.map((pack) => {
                const members = shown.filter((b) => packOrigin(b.tags) === pack);
                const open =
                  Boolean(q) ||
                  members.some((b) => b.agentDid === chosen.agentDid) ||
                  packGroups.isOpen(pack, openByDefault);
                return (
                  <li key={`pack:${pack}`} role="group" aria-label={`From ${pack}`}>
                    <button
                      type="button"
                      aria-expanded={open}
                      onClick={() => packGroups.toggle(pack, openByDefault)}
                      className="flex h-7 w-full min-w-0 items-center gap-1.5 rounded-md px-2 text-left text-xs text-muted-foreground hover:text-foreground"
                    >
                      <ChevronDown
                        aria-hidden
                        className={cn(
                          "size-3.5 shrink-0 transition-transform",
                          !open && "-rotate-90",
                        )}
                      />
                      <Package aria-hidden className="size-3.5 shrink-0" />
                      <span className="truncate">{pack}</span>
                      <span className="shrink-0">· {members.length}</span>
                    </button>
                    {open && <ul className="grid">{members.map(row)}</ul>}
                  </li>
                );
              })}
              {shown.length === 0 && (
                <li className="px-2 py-4 text-center text-sm text-muted-foreground">
                  No agent matches.
                </li>
              )}
            </ul>
          </ScrollArea>
          {onAddNode && (
            /* under the agents and apart from them: it picks no agent */
            <div className="border-t border-border/60 p-1">
              <button
                type="button"
                onClick={() => {
                  popover.onOpenChange(false);
                  onAddNode();
                }}
                className="flex h-7 w-full min-w-0 items-center gap-2 rounded-md px-2 text-left text-xs text-muted-foreground hover:bg-accent hover:text-foreground"
              >
                <span className="grid size-5 shrink-0 place-items-center">
                  <Plus aria-hidden className="size-3.5" />
                </span>
                Add node…
              </button>
            </div>
          )}
        </PopoverContent>
      </Popover>
      {!readOnly && (
        <AgentSheet
          deployment={deployment}
          open={creating}
          onClose={(agentDid) => {
            setCreating(false);
            if (agentDid) onChange(agentDid);
          }}
        />
      )}
    </>
  );
}
