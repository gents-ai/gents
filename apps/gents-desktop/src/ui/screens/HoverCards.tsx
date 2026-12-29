import { dateAndTime, useTimeFormat } from "@/ui/lib/times";
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactElement,
  type ReactNode,
} from "react";
import { NodeAvatar, nodeAvatarOf } from "./AgentAvatar";
import { ArrowUpRight, Copy, MessageSquarePlus, Play } from "lucide-react";
import { toast } from "sonner";
import type { SessionSummary } from "@source-inc/gents-desktop-client";
import { nodeOf, sessionKeyOf, type NodeView } from "@/hooks/fleetStore";
import {
  HoverCard,
  HoverCardContent,
  HoverCardTrigger,
} from "@gents/ui/components/hover-card";
import { cn } from "@gents/ui/lib/utils";
import { href, navigate, type Route } from "@/ui/lib/router";
import { useApp } from "@/ui/app/AppContext";
import { agentReadiness } from "@/ui/lib/agent-readiness";
import {
  access,
  agentName,
  bashAccess,
  didTail,
  fileAccess,
  nameShared,
  network,
} from "./behavior";
import { agentOf, backendOf } from "@/ui/lib/agents";
import { ProviderLogo } from "./ProviderLogo";
import { useProviderUsage } from "@/ui/hooks/useProviders";
import { closestWindow, resetsIn, usageLevel, UsageRing } from "./agent/ProviderUsage";
import { Skeleton } from "@gents/ui/components/skeleton";
import { SUBSCRIPTION } from "./agent/inferenceKinds";
import { InferenceSummary, OnlineStatus } from "./NodeFacts";
import {
  useHomeDid,
  useNodeCount,
  useNodeReach,
  useSelectedNodeDid,
} from "@/ui/hooks/useClient";
import { useFleet } from "@/ui/hooks/useFleet";
import { useUnansweredQuestions } from "@/ui/hooks/useSessionQuestions";
import { stateOf, turnLabel } from "@/ui/lib/live";
import { useMediaQuery } from "@/ui/lib/media";
import { useIsNew } from "@/ui/lib/seen";
import { SessionStatus } from "./SessionStatus";
import { useMinute, when } from "./time";
import { isLocalNode } from "@/ui/lib/firstRun";
import { useLocalServerRun } from "./agent/LocalServer";
import { useHomeFolder } from "@/ui/hooks/useHomeFolder";
import { shortPath } from "@/ui/lib/paths";

/* the card looks the same at rest; what leads somewhere underlines only
   while pointed at or focused */
const LINK =
  "rounded-sm underline-offset-2 outline-none hover:underline focus-visible:underline";

const ROW = "col-span-2 grid grid-cols-subgrid";

/** One fact of a card. One that leads somewhere is a single link over its
    label and value: one stop for the keyboard, and a wide target. */
function Line({
  label,
  title,
  to,
  children,
}: {
  label: string;
  title?: string;
  /** where the line leads */
  to?: Route;
  children: React.ReactNode;
}) {
  const cells = (
    <>
      <span className="text-muted-foreground transition-colors group-hover/line:text-foreground/80 group-focus-visible/line:text-foreground/80">
        {label}
      </span>
      <span
        title={title}
        className="min-w-0 truncate text-foreground underline-offset-2 group-hover/line:underline group-focus-visible/line:underline"
      >
        {children}
      </span>
    </>
  );
  return to ? (
    <a href={href(to)} className={cn(ROW, "group/line rounded-sm outline-none")}>
      {cells}
    </a>
  ) : (
    <div className={ROW}>{cells}</div>
  );
}

function Facts({ children }: { children: React.ReactNode }) {
  return (
    <div className="mt-3 grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-xs">
      {children}
    </div>
  );
}

/** A card's first line: its name, leading to its page, and its state. */
function CardTitle({
  name,
  to,
  avatar,
  children,
}: {
  name: string;
  to: Route;
  /** how the thing is recognised elsewhere, beside its name */
  avatar?: React.ReactNode;
  children?: React.ReactNode;
}) {
  return (
    <div className="flex items-center justify-between gap-3">
      <span className="flex min-w-0 items-center gap-2.5">
        {avatar}
        <a
          href={href(to)}
          className={cn(
            "min-w-0 truncate font-heading text-base font-medium text-heading",
            LINK,
          )}
        >
          {name}
        </a>
      </span>
      {children}
    </div>
  );
}

/** A card's last line, the same on every card: start a session, or open
    its settings. */
function CardActions({
  nodeDid,
  agentDid,
  enabled,
  settings,
  onStart,
  lead,
}: {
  nodeDid: string;
  /** the node's default agent when none */
  agentDid: string | null;
  enabled: boolean;
  settings: Route;
  onStart: () => void;
  /** first in the row, where the card has more to offer */
  lead?: ReactNode;
}) {
  return (
    <div className="mt-3 flex items-center gap-4 text-xs">
      {lead}
      <NewSessionWith
        nodeDid={nodeDid}
        agentDid={agentDid}
        enabled={enabled}
        onStart={onStart}
      />
      <a
        href={href(settings)}
        className={cn("inline-flex items-center gap-1 text-foreground", LINK)}
      >
        Settings <ArrowUpRight className="size-3" />
      </a>
    </div>
  );
}

function CopyId({ did }: { did: string }) {
  return (
    <button
      type="button"
      aria-label="Copy node id"
      title="Copy node id"
      onClick={() =>
        void navigator.clipboard?.writeText(did).then(
          () => toast("Copied node id"),
          () => toast("Couldn’t copy the node id"),
        )
      }
      className="grid size-5 shrink-0 cursor-pointer place-items-center rounded-md text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:bg-accent focus-visible:outline-none"
    >
      <Copy className="size-3" />
    </button>
  );
}

const nodeSection = (nodeDid: string, section: string): Route => ({
  name: "agent",
  nodeDid,
  section,
});

/* the agent's provider account at its closest limit; read only while the
   card is open, since the card's content mounts with it */
function AgentLimits({
  nodeDid,
  backend,
}: {
  nodeDid: string;
  backend: { backendId: string; providerKind?: string | null };
}) {
  /* only a subscription account reports usage; other backends have no
     limits to read, so their cards keep no place for one */
  if (!SUBSCRIPTION[backend.providerKind ?? ""]) return null;
  return <AccountLimits nodeDid={nodeDid} backendId={backend.backendId} />;
}

function AccountLimits({ nodeDid, backendId }: { nodeDid: string; backendId: string }) {
  const { usage, loading } = useProviderUsage(nodeDid);
  const view = usage.find((account) => account.backendIds.includes(backendId));
  const top = closestWindow(view);
  /* the line holds its place while the first read is out, so the card opens
     at its full height; a read with nothing for this account drops it */
  if (!view || !top)
    return loading ? (
      <Line label="Limits">
        <span aria-busy="true" className="flex h-4 items-center">
          <Skeleton className="h-3 w-28 rounded-sm bg-foreground/10" />
        </span>
      </Line>
    ) : null;
  const pct = Math.round(top.usedPct);
  const now = Date.now();
  return (
    <Line
      label="Limits"
      title={view.windows
        .map((w) =>
          [`${w.label} ${Math.round(w.usedPct)}%`, resetsIn(w, now)]
            .filter(Boolean)
            .join(", "),
        )
        .join(" · ")}
    >
      <span className="flex min-w-0 items-center gap-1.5 tabular-nums">
        <UsageRing pct={pct} className="size-3" />
        <span
          className={cn(
            usageLevel(pct) === "warning" && "text-warning",
            usageLevel(pct) === "danger" && "text-destructive",
          )}
        >
          {top.label} {pct}%
        </span>
        {resetsIn(top, now) && (
          <span className="truncate text-muted-foreground">· {resetsIn(top, now)}</span>
        )}
      </span>
    </Line>
  );
}

const shortDid = (did: string) =>
  did.length > 22 ? `${did.slice(0, 12)}…${did.slice(-4)}` : did;

/* one line, and only while the agent runs something: the latest session it
   works in, and how many more. In the card's content, so it reads the app
   only once the card is open */
function WorkingOn({ nodeDid, agentDid }: { nodeDid: string; agentDid: string }) {
  const sessions = useFleet((s) => s.sessionsOf[nodeDid]);
  const running = (sessions ?? [])
    .filter((c) => c.agentDid === agentDid && stateOf(c.turnState) === "working")
    .sort((a, b) => (b.updatedAt ?? "").localeCompare(a.updatedAt ?? ""));
  const latest = running[0];
  if (!latest) return null;
  const title = latest.title ?? "Untitled session";
  const more = running.length - 1;
  return (
    <Line
      label="Working on"
      title={title}
      to={{ name: "session", sessionId: latest.sessionId, nodeDid }}
    >
      <span className="flex min-w-0 gap-1">
        <span className="truncate">{title}</span>
        {more > 0 && (
          <span className="shrink-0 text-muted-foreground">and {more} more</span>
        )}
      </span>
    </Line>
  );
}

function NodeReach({ deployment }: { deployment: NodeView }) {
  const { local, root, ceiling, env } = useNodeReach(deployment);
  const home = useHomeFolder();
  return (
    <>
      <Line
        label="Can touch"
        title={root ?? undefined}
        to={nodeSection(deployment.nodeDid, "folders")}
      >
        {root ? shortPath(root, { home: local ? home : null, max: 40 }) : "—"}
      </Line>
      <Line label="At most" to={nodeSection(deployment.nodeDid, "agent")}>
        {ceiling ? access(ceiling) : env ? access(env.fileAccess) : "—"}
        {env ? `, ${network(env.networkAccess)}` : ""}
      </Line>
    </>
  );
}

/** What a node is, in brief: its hover card, and its preview in search. */
export function NodeCard({
  deployment,
  onStart,
}: {
  deployment: NodeView;
  onStart: () => void;
}) {
  const page = nodeSection(deployment.nodeDid, "agent");
  return (
    <>
      <CardTitle
        name={deployment.node.displayName ?? deployment.label}
        to={page}
        avatar={
          <NodeAvatar
            name={deployment.node.displayName ?? deployment.label}
            {...nodeAvatarOf(deployment)}
            className="size-8 shrink-0"
          />
        }
      >
        <OnlineStatus deployment={deployment} />
      </CardTitle>
      <Facts>
        <NodeReach deployment={deployment} />
        <Line label="Agents" to={nodeSection(deployment.nodeDid, "agents")}>
          {deployment.agents.length}
        </Line>
        <Line label="Tasks" to={nodeSection(deployment.nodeDid, "tasks")}>
          {deployment.tasks.length}
        </Line>
        <Line label="Inference" to={nodeSection(deployment.nodeDid, "inference")}>
          <InferenceSummary backends={deployment.inferenceBackends} />
        </Line>
        <Line label="ID" title={deployment.nodeDid}>
          <span className="inline-flex max-w-full items-center gap-1 align-middle">
            <span className="truncate font-mono text-[11px] text-muted-foreground">
              {shortDid(deployment.nodeDid)}
            </span>
            <CopyId did={deployment.nodeDid} />
          </span>
        </Line>
      </Facts>
      <CardActions
        nodeDid={deployment.nodeDid}
        agentDid={null}
        enabled={deployment.node.enabled !== false}
        settings={page}
        onStart={onStart}
        lead={<StartLocalNode deployment={deployment} />}
      />
    </>
  );
}

export function NodeHoverCard({
  deployment,
  side = "right",
  children,
}: {
  deployment: NodeView;
  /** where the card opens; a neighbor that must stay hoverable wants 'bottom' */
  side?: "right" | "bottom" | "top" | "left";
  children: ReactElement;
}) {
  const [open, setOpen] = useState(false);
  /* a link followed with a mouse or pen leaves that pointer resting on it, and
     the card must not open over the page it led to, where it covers the
     controls below the trigger, until the pointer leaves and returns. Keyboard
     activation (click detail 0) and touch (whose pointerleave precedes its
     click) park no pointer, so they keep the card's focus and hover opening */
  const followed = useRef(false);
  const pressedBy = useRef<string | null>(null);
  return (
    <HoverCard open={open} onOpenChange={(next) => setOpen(next && !followed.current)}>
      <HoverCardTrigger
        delay={500}
        render={children}
        onPointerDown={(event) => {
          pressedBy.current = event.pointerType;
        }}
        onClick={(event) => {
          /* touch has no hover: a tap on a trigger that isn't a link shows the card */
          if (
            pressedBy.current === "touch" &&
            !event.currentTarget.hasAttribute("href")
          ) {
            pressedBy.current = null;
            setOpen((shown) => !shown);
            return;
          }
          const parked =
            event.detail > 0 &&
            pressedBy.current !== null &&
            pressedBy.current !== "touch";
          pressedBy.current = null;
          if (!parked || !event.currentTarget.hasAttribute("href")) return;
          followed.current = true;
          setOpen(false);
        }}
        onPointerLeave={() => {
          followed.current = false;
        }}
      />
      <HoverCardContent side={side} align="start" className="w-80">
        <NodeCard deployment={deployment} onStart={() => setOpen(false)} />
      </HoverCardContent>
    </HoverCard>
  );
}

export function AgentHoverCard({
  deployment,
  agentDid,
  description,
  side = "right",
  children,
}: {
  deployment: NodeView | null;
  agentDid: string | null;
  description?: string;
  side?: "right" | "bottom" | "top" | "left";
  children: ReactElement;
}) {
  const [open, setOpen] = useState(false);
  const b = agentOf(deployment, agentDid);
  const env = deployment?.agentEnvironments.find((e) => e.agentDid === agentDid);
  if (!deployment || !b) return children;
  const backend = backendOf(deployment, b);
  const readiness = agentReadiness(deployment, b.agentDid);
  const hasInstructions = Boolean(
    b.contextId &&
    deployment.contexts.some((context) => context.context_id === b.contextId),
  );
  const sharing = hasInstructions
    ? deployment.agents.filter(
        (agent) => agent.contextId === b.contextId && agent.agentDid !== b.agentDid,
      )
    : [];
  const summary = description || b.description || undefined;
  const tasks = deployment.tasks.filter((t) => t.agentDid === b.agentDid).length;
  const sharesName = nameShared(b.agentDid, deployment);
  const settings: Route = {
    name: "agent",
    nodeDid: deployment.nodeDid,
    section: "agents",
    item: b.agentDid,
  };
  return (
    <HoverCard open={open} onOpenChange={setOpen}>
      <HoverCardTrigger
        delay={500}
        render={children}
        onFocus={() => setOpen(true)}
        onPointerDown={(event) => {
          /* touch has no hover: a tap shows or hides the card */
          if (event.pointerType === "touch") setOpen((shown) => !shown);
        }}
      />
      <HoverCardContent
        side={side}
        align="start"
        className="w-80"
        data-testid="agent-hover-card"
      >
        <CardTitle name={agentName(agentDid, deployment)} to={settings}>
          {(sharesName || b.isDefault) && (
            <span className="flex shrink-0 gap-2 text-xs text-muted-foreground">
              {sharesName && <span>{didTail(b.agentDid)}</span>}
              {b.isDefault && <span>Default</span>}
            </span>
          )}
        </CardTitle>
        {summary && (
          <p
            title={summary}
            className="mt-1.5 line-clamp-2 text-xs leading-snug text-muted-foreground"
          >
            {summary}
          </p>
        )}
        <Facts>
          <Line label="Status">
            {!b.enabled
              ? "Disabled"
              : readiness.ready
                ? "Enabled"
                : `Enabled, can’t run: ${readiness.reason}`}
          </Line>
          <Line
            label="Runs on"
            to={
              backend
                ? {
                    name: "agent",
                    nodeDid: deployment.nodeDid,
                    section: "inference",
                    item: backend.backendId,
                  }
                : undefined
            }
          >
            {env?.modelName ? (
              <span className="flex min-w-0 items-center gap-1.5">
                {backend && (
                  <ProviderLogo
                    kind={backend.providerKind}
                    endpoint={backend.endpoint}
                    className="size-3"
                  />
                )}
                <span className="truncate">{env.modelName}</span>
              </span>
            ) : (
              "no backend"
            )}
          </Line>
          {backend && <AgentLimits nodeDid={deployment.nodeDid} backend={backend} />}
          <Line label="Files">{fileAccess(env?.fileAccess ?? "off")}</Line>
          <Line label="Commands">{bashAccess(env?.bashAccess ?? "off")}</Line>
          <Line label="Network">{network(env?.networkAccess)}</Line>
          {(!hasInstructions || sharing.length > 0) && (
            <Line label="Instructions">
              {!hasInstructions
                ? "None yet"
                : `Shared with ${
                    sharing.length <= 2
                      ? sharing.map((agent) => agent.displayName).join(" and ")
                      : `${sharing[0]!.displayName} and ${sharing.length - 1} more`
                  }`}
            </Line>
          )}
          <WorkingOn nodeDid={deployment.nodeDid} agentDid={b.agentDid} />
          <Line label="Sessions">{env?.sessionCount ?? 0}</Line>
          {tasks > 0 && (
            <Line label="Tasks" to={nodeSection(deployment.nodeDid, "tasks")}>
              {tasks}
            </Line>
          )}
        </Facts>
        <CardActions
          nodeDid={deployment.nodeDid}
          agentDid={b.agentDid}
          enabled={b.enabled}
          settings={settings}
          onStart={() => setOpen(false)}
        />
      </HoverCardContent>
    </HoverCard>
  );
}

/* this machine's node while it is stopped: starting it is safe from a
   glance, so the card offers it; stopping stays on the node's page, since
   it ends the node's running sessions */
function StartLocalNode({ deployment }: { deployment: NodeView }) {
  const homeDid = useHomeDid();
  const node = useLocalServerRun();
  if (!isLocalNode(deployment, homeDid) || !node.offered || !node.known || node.running)
    return null;
  const busy = node.busy || node.starting;
  return (
    <button
      type="button"
      disabled={busy}
      onClick={node.start}
      className={cn(
        "inline-flex cursor-pointer items-center gap-1 text-foreground disabled:cursor-default disabled:text-muted-foreground disabled:no-underline",
        LINK,
      )}
    >
      <Play className="size-3" /> {busy ? "Starting…" : "Start node"}
    </button>
  );
}

/* in the card's content, so it reads the app only once the card is open */
function NewSessionWith({
  nodeDid,
  agentDid,
  enabled,
  onStart,
}: {
  nodeDid: string;
  agentDid: string | null;
  enabled: boolean;
  onStart: () => void;
}) {
  const { actions } = useApp();
  return (
    <button
      type="button"
      disabled={!enabled}
      onClick={() => {
        onStart();
        actions.selectNode(nodeDid);
        actions.selectAgent(agentDid);
        navigate({ name: "session", sessionId: null });
      }}
      className={cn(
        "inline-flex cursor-pointer items-center gap-1 text-foreground disabled:cursor-default disabled:text-muted-foreground disabled:no-underline",
        LINK,
      )}
    >
      <MessageSquarePlus className="size-3" /> New session
    </button>
  );
}

const OPEN_AFTER = 500;
/* once a card of a list shows, its neighbor's opens this soon: long enough
   that a row crossed on the way to the card doesn't take it */
const NEXT_AFTER = 80;

/** Whether cards open here at all: not where nothing hovers, as on a touch
    layout, where a row's tap goes to its session. */
const useHoverCards = () => !useMediaQuery("(hover: none)");

type CardGroup = {
  /** the session whose card shows */
  open: string | null;
  suspended: boolean;
  /** bumps when the group closes, remounting triggers to drop pending delays */
  epoch: number;
  show: (key: string, shown: boolean) => void;
};
const SessionCardGroup = createContext<CardGroup | null>(null);

/** The session cards of one list. One shows at a time, and while one shows
    the next row's opens without the wait, so the pointer moving down the
    list reads each. */
export function SessionHoverCards({
  suspended = false,
  children,
}: {
  suspended?: boolean;
  children: ReactNode;
}) {
  const [open, setOpen] = useState<string | null>(null);
  const [epoch, setEpoch] = useState(0);
  const wasSuspended = useRef(suspended);
  useEffect(() => {
    if (!wasSuspended.current && suspended) {
      setOpen(null);
      setEpoch((n) => n + 1);
    }
    wasSuspended.current = suspended;
  }, [suspended]);
  const show = useCallback(
    (key: string, shown: boolean) =>
      setOpen((now) => (shown ? key : now === key ? null : now)),
    [],
  );
  const group = useMemo(
    () => ({ open, suspended, epoch, show }),
    [open, suspended, epoch, show],
  );
  return (
    <SessionCardGroup.Provider value={group}>{children}</SessionCardGroup.Provider>
  );
}

/** A session's details beside its row, once the pointer rests on it or it
    has the keyboard's focus. */
export function SessionHoverCard({
  session,
  suspended = false,
  side = "right",
  sideOffset,
  children,
}: {
  session: SessionSummary;
  /** how far from the row the card opens, where the row sits inside
      something the card should clear */
  sideOffset?: number;
  /** while something else of the row's is open, as its menu: the card
      closes and stays closed */
  suspended?: boolean;
  side?: "right" | "bottom" | "top" | "left";
  children: ReactElement;
}) {
  const group = useContext(SessionCardGroup);
  const offered = useHoverCards();
  const [own, setOwn] = useState(false);
  const key = sessionKeyOf(session);
  const suppressed = suspended || Boolean(group?.suspended);
  const open = (group ? group.open === key : own) && !suppressed;
  const show = group?.show;
  const setOpen = useCallback(
    (shown: boolean) => (show ? show(key, shown) : setOwn(shown)),
    [show, key],
  );
  const actionsRef = useRef<{ close: () => void; unmount: () => void }>(null);
  /* as on a node's card: a row followed with a mouse leaves the pointer on
     it, and the card must not open over the session it led to until the
     pointer leaves and returns */
  const followed = useRef(false);
  const pressedBy = useRef<string | null>(null);
  useEffect(() => {
    if (suppressed || !offered) {
      setOpen(false);
      actionsRef.current?.close();
    }
  }, [suppressed, offered, setOpen]);
  useEffect(() => () => show?.(key, false), [show, key]);
  if (!offered) return children;
  return (
    <HoverCard
      key={group?.epoch}
      actionsRef={actionsRef}
      open={open}
      onOpenChange={(next) => setOpen(next && !suppressed && !followed.current)}
    >
      <HoverCardTrigger
        delay={group?.open ? NEXT_AFTER : OPEN_AFTER}
        render={children}
        onPointerDown={(event) => {
          pressedBy.current = event.pointerType;
        }}
        onClick={(event) => {
          const parked =
            event.detail > 0 &&
            pressedBy.current !== null &&
            pressedBy.current !== "touch";
          pressedBy.current = null;
          if (!parked) return;
          followed.current = true;
          setOpen(false);
        }}
        onPointerLeave={() => {
          followed.current = false;
        }}
      />
      <HoverCardContent
        side={side}
        align="start"
        sideOffset={sideOffset}
        /* its top at the row's */
        alignOffset={0}
        className="w-80"
        data-testid="session-hover-card"
      >
        <SessionFacts session={session} />
      </HoverCardContent>
    </HoverCard>
  );
}

const fullDate = (iso: string | null) =>
  iso
    ? dateAndTime(iso, {
        dateStyle: "medium",
        timeStyle: "short",
      })
    : null;

/* in the card's content, so it reads the app only once the card is open */
export function SessionFacts({ session: c }: { session: SessionSummary }) {
  useTimeFormat();
  const node = useFleet((s) => nodeOf(s, c.nodeDid));
  const nodes = useNodeCount();
  const selected = useSelectedNodeDid();
  const fresh = useIsNew(c);
  const asked = useUnansweredQuestions(c).length > 0;
  const now = useMinute();
  const title = c.title ?? "Untitled session";
  const agent = agentOf(node, c.agentDid);
  const state = asked
    ? "Waiting on your answer"
    : (turnLabel(c.turnState) ?? "Finished") + (fresh ? " · new since you looked" : "");
  const started = fullDate(c.createdAt);
  const active = fullDate(c.updatedAt);
  return (
    <>
      <a
        href={href({ name: "session", sessionId: c.sessionId, nodeDid: c.nodeDid })}
        className={cn(
          /* the row's own size: the card is the row read in full, not a page's heading */
          "line-clamp-4 text-xs leading-snug font-medium wrap-anywhere text-foreground",
          LINK,
        )}
      >
        {title}
      </a>
      <Facts>
        <Line
          label="Agent"
          to={
            agent
              ? {
                  name: "agent",
                  nodeDid: c.nodeDid,
                  section: "agents",
                  item: agent.agentDid,
                }
              : undefined
          }
        >
          {agentName(c.agentDid, node)}
        </Line>
        {/* one node, the active one, is no news */}
        {(nodes > 1 || c.nodeDid !== selected) && (
          <Line
            label="Node"
            title={c.nodeDid}
            to={node ? nodeSection(c.nodeDid, "agent") : undefined}
          >
            {node ? (node.node.displayName ?? node.label) : shortDid(c.nodeDid)}
          </Line>
        )}
        <Line label="State">
          <span className="flex min-w-0 items-center gap-1.5">
            {/* the words beside it say the same */}
            <span aria-hidden className="grid shrink-0">
              <SessionStatus turnState={c.turnState} fresh={fresh} />
            </span>
            <span className="truncate">{state}</span>
          </span>
        </Line>
        {(started || active) && (
          <Line
            label={started ? "Started" : "Active"}
            title={[started && `Started ${started}`, active && `Last active ${active}`]
              .filter(Boolean)
              .join(" · ")}
          >
            {[
              started && when(c.createdAt, now),
              active && `${started ? "last active " : ""}${when(c.updatedAt, now)}`,
            ]
              .filter(Boolean)
              .join(" · ")}
          </Line>
        )}
      </Facts>
    </>
  );
}
