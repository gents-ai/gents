import {
  useDeferredValue,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type ReactNode,
  type RefObject,
} from "react";
import { createStore } from "zustand/vanilla";
import { useStore } from "zustand";
import { useShallow } from "zustand/react/shallow";
import {
  Bell,
  Command as CommandIcon,
  Play,
  Package,
  Search,
  Waypoints,
  Workflow,
  X,
} from "lucide-react";
import { Button } from "@gents/ui/components/button";
import { Dialog, DialogContent, DialogTitle } from "@gents/ui/components/dialog";
import { Kbd } from "@gents/ui/components/kbd";
import { cn } from "@gents/ui/lib/utils";
import { navigate, type Route } from "@/ui/lib/router";
import { isLocalNode } from "@/ui/lib/firstRun";
import { shownNodes, useHidden } from "@/ui/lib/hidden";
import {
  projectRuntimeConnectionStatus,
  runtimeConnectionBlocksAdmission,
  type SessionSummary,
} from "@source-inc/gents-desktop-client";
import { switchToNode } from "@/ui/app/NodeSwitcher";
import { previousNode } from "@/hooks/activeNode";
import { NodeAvatar } from "./AgentAvatar";
import { NodeActivity } from "@/ui/app/NodeActivity";
import { packOrigin } from "./agent/ListDetail";
import {
  searchEntries,
  searchGroups,
  type SearchEntry,
  type SearchFilter,
} from "@/ui/lib/search";
import {
  FILTER_KEYS,
  narrow,
  offeredFilters,
  readQuery,
  withFilter,
} from "@/ui/lib/typedFilters";
import { useApp } from "@/ui/app/AppContext";
import "@/ui/commands/app";
import {
  keysHint,
  registerCommand,
  useAriaKeys,
  useCommands,
  useKeysHint,
} from "@/ui/commands/commands";
import { useHomeDid, useSelectedNodeDid } from "@/ui/hooks/useClient";
import { useFlag } from "@/ui/preferences";
import { automationsOf } from "./automations/model";
import { useExclusivePopover } from "@/ui/hooks/useExclusivePopover";
import { useFleet } from "@/ui/hooks/useFleet";
import { isListed, useAgentSections } from "./agent/sections";
import { shownSettingsSections } from "./settings/sections";
import { KIND, openItem } from "./MailboxItem";
import { openInStack } from "./MailboxStack";
import { NodeAgentStack } from "./NodeBehaviorStack";
import { SessionStatus } from "./SessionStatus";
import { agentName } from "./behavior";
import { Hint } from "./Hint";
import { SearchPreview } from "./SearchPreview";
import { IS_MAC, isEnter } from "./shortcutKeys";
import { SEARCH_FIELD } from "@/ui/lib/textAssist";
import { readInstalledPacks, shortName, useInstalledPacks } from "./packs/model";

/** The part of the sessions a page asks search to keep to, until the person
    takes it off. */
export type SearchScope = {
  label: string;
  holds: (session: SessionSummary) => boolean;
};

const store = createStore<{
  open: boolean;
  kind: SearchFilter;
  scope: SearchScope | null;
  asked: number;
}>(() => ({
  open: false,
  kind: "all",
  scope: null,
  asked: 0,
}));
/** Opens the palette, on one kind of result if `kind` is given, and on part
    of the sessions if `scope` is. */
export const openSearch = (
  opts: { kind?: SearchFilter; scope?: SearchScope | null } = {},
) =>
  store.setState((s) => ({
    open: true,
    kind: opts.kind ?? "all",
    scope: opts.scope ?? null,
    asked: s.asked + 1,
  }));
const closeSearch = () => store.setState({ open: false });

registerCommand({
  id: "search",
  title: "Search",
  group: "Help",
  keys: { key: "k", mod: true },
  palette: false,
  run: () => openSearch(),
});
registerCommand({
  id: "node.switch",
  title: "Switch node…",
  group: "Nodes",
  keys: { key: "o", mod: true },
  desktopOnly: true,
  icon: Waypoints,
  run: () => openSearch({ kind: "node" }),
});

const FILTERS: { id: SearchFilter; label: string }[] = [
  { id: "all", label: "All" },
  { id: "session", label: "Sessions" },
  { id: "agent", label: "Agents" },
  { id: "node", label: "Nodes" },
  { id: "setting", label: "Settings" },
  { id: "action", label: "Actions" },
];

/* the kinds whose results say more beside the list than a row can */
const PREVIEWED: ReadonlySet<SearchFilter> = new Set(["session", "node"]);
const PLACEHOLDER: Partial<Record<SearchFilter, string>> = {
  session: "Search sessions",
  node: "Search nodes",
};

/** The title bar's way in, beside the history it shares a scope with: search
    covers every node the app holds, not the one selected in the rail. */
export function SearchButton({ className }: { className?: string }) {
  const keys = useKeysHint("search");
  const aria = useAriaKeys("search");
  return (
    <Hint label="Search" keys={keys}>
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label="Search"
        aria-keyshortcuts={aria}
        className={className}
        onClick={() => openSearch()}
      >
        <Search />
      </Button>
    </Hint>
  );
}

/** Search sessions, agents, settings and actions from anywhere. */
export function SearchPalette() {
  const wanted = useStore(store, (s) => s.open);
  const searchInput = useRef<HTMLInputElement | null>(null);
  const palette = useExclusivePopover(closeSearch);
  const { open, onOpenChange } = palette;
  useEffect(() => {
    if (wanted !== open) onOpenChange(wanted);
  }, [wanted, open, onOpenChange]);
  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      onOpenChangeComplete={palette.onOpenChangeComplete}
    >
      <DialogContent
        ref={palette.popupRef}
        initialFocus={searchInput}
        showCloseButton={false}
        className="flex flex-col gap-0 overflow-hidden p-0 sm:max-w-[min(56rem,calc(100%-4rem))]"
        style={{
          top: "calc(var(--viewport-top) + var(--viewport-height) * 0.12)",
          /* a steady frame: results scroll inside it, so the field doesn't
             move as they change */
          height: "min(calc(var(--viewport-height) * 0.76), 34rem)",
          translate: "-50% 0",
        }}
        data-testid="search-palette"
      >
        <DialogTitle className="sr-only">Search</DialogTitle>
        {open && <PaletteBody searchInput={searchInput} />}
      </DialogContent>
    </Dialog>
  );
}

function useEntries(): SearchEntry[] {
  const homeDid = useHomeDid();
  const selected = useSelectedNodeDid();
  const sections = useAgentSections();
  const commands = useCommands();
  const automationsOn = useFlag("automations");
  const hidden = useHidden();
  const { actions } = useApp();
  const installed = useInstalledPacks().packs;
  const fleet = useFleet(
    useShallow((s) => ({
      nodes: s.nodes,
      sessions: s.sessions,
      sessionsOf: s.sessionsOf,
      mailboxOf: s.mailboxOf,
      nodeKeys: s.nodeKeys,
    })),
  );
  const selectedNode = fleet.nodes[selected ?? fleet.nodeKeys[0] ?? ""];
  const packsHere = selectedNode !== undefined && isLocalNode(selectedNode, homeDid);
  useEffect(() => {
    if (packsHere && installed === null) void readInstalledPacks(actions);
  }, [packsHere, installed, actions]);
  return useMemo(() => {
    const nodes = fleet.nodeKeys.flatMap((key) => fleet.nodes[key] ?? []);
    const nodeName = (nodeDid: string) => {
      const n = fleet.nodes[nodeDid];
      return n?.node.displayName ?? n?.label ?? "Node";
    };
    const nodeDid = selected ?? nodes[0]?.nodeDid ?? null;
    const last = previousNode() !== selected ? previousNode() : null;
    const rank = (did: string) => (did === selected ? 0 : did === last ? 1 : 2);
    return searchEntries({
      sessions: Object.values(fleet.sessions),
      attention: nodes.flatMap((n) =>
        (fleet.mailboxOf[n.nodeDid] ?? []).filter(
          (m) => m.status === "open" && m.kind !== "finished",
        ),
      ),
      /* the hidden ones are left out, and so is a hidden node's agents */
      agents: nodes
        .filter((n) => !hidden.node(n.nodeDid))
        .flatMap((n) =>
          n.agents
            .filter((a) => !hidden.agent(n.nodeDid, a.agentDid))
            .map((a) => ({
              agentDid: a.agentDid,
              nodeDid: n.nodeDid,
              name: a.displayName ?? a.agentDid,
              node: nodeName(n.nodeDid),
              pack: packOrigin(a.tags),
            })),
        ),
      /* the node in use, then the one used before it, then this machine's
         and the remote ones, as the switcher has them; hidden ones left out */
      nodes: [...shownNodes(nodes, hidden, null)]
        .sort(
          (a, b) =>
            rank(a.nodeDid) - rank(b.nodeDid) ||
            Number(!isLocalNode(a, homeDid)) - Number(!isLocalNode(b, homeDid)),
        )
        .map((n) => ({
          nodeDid: n.nodeDid,
          name: nodeName(n.nodeDid),
          avatar: n.nodeConfig?.avatar ?? null,
          place: isLocalNode(n, homeDid) ? "Local" : "Remote",
          connection: runtimeConnectionBlocksAdmission(n.runtimeConnection)
            ? projectRuntimeConnectionStatus(n.runtimeConnection).shortLabel
            : null,
          current: n.nodeDid === selected,
          last: n.nodeDid === last,
        })),
      /* the page shows the active node's, so search finds those */
      automations:
        automationsOn && nodeDid && fleet.nodes[nodeDid]
          ? automationsOf(fleet.nodes[nodeDid]!).map((a) => ({
              id: a.id,
              name: a.name,
              when: a.when,
              icon: Play,
            }))
          : [],
      agentName: (s) => agentName(s.agentDid, fleet.nodes[s.nodeDid] ?? null),
      nodeName,
      places: [
        ...(nodeDid
          ? sections.filter(isListed).map((s) => ({
              key: `setting:node:${s.id}`,
              title: s.label,
              group: `${nodeName(nodeDid)} · ${s.group}`,
              route: { name: "agent", nodeDid, section: s.id } as Route,
              icon: s.icon,
            }))
          : []),
        ...shownSettingsSections().map((s) => ({
          key: `setting:app:${s.id}`,
          title: s.label,
          group: "App settings",
          route: { name: "settings", section: s.id } as Route,
          icon: s.icon,
        })),
        ...(packsHere && nodeDid
          ? (installed ?? []).map((p) => ({
              key: `setting:pack:${p.pack}`,
              title: shortName(p.pack),
              group: `${nodeName(nodeDid)} · Packs`,
              route: { name: "packs", item: p.pack } as Route,
              icon: Package,
            }))
          : []),
      ],
      /* every command that can run here, as the palette opens */
      actions: commands
        .filter((c) => c.palette !== false && (c.when?.() ?? true))
        .map((c) => ({
          key: `command:${c.id}`,
          title: c.title,
          icon: c.icon ?? CommandIcon,
          keys: keysHint(c.id),
          run: () => void c.run(0),
        })),
    });
  }, [
    fleet,
    selected,
    sections,
    homeDid,
    commands,
    automationsOn,
    hidden,
    packsHere,
    installed,
  ]);
}

function PaletteBody({
  searchInput,
}: {
  searchInput: RefObject<HTMLInputElement | null>;
}) {
  const { actions } = useApp();
  const selected = useSelectedNodeDid();
  const entries = useEntries();
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<SearchFilter>(() => store.getState().kind);
  const [scope, setScope] = useState(() => store.getState().scope);
  /* asked again while open, as the node key does, it turns to that kind */
  const asked = useStore(store, (s) => s.asked);
  useEffect(() => {
    setFilter(store.getState().kind);
    setScope(store.getState().scope);
  }, [asked]);
  /* a scope is of sessions, so it holds only while they are the kind listed */
  const scoped = filter === "session" ? scope : null;
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(() => new Set());
  const deferred = useDeferredValue(query);
  /* filters are of sessions: typed under All they list only sessions, and
     under another kind they are plain text */
  const filterable = filter === "session" || filter === "all";
  const groups = useMemo(() => {
    const { filters, text } = filterable
      ? readQuery(deferred)
      : { filters: [], text: deferred };
    const within = scoped
      ? entries.filter((e) => e.kind === "session" && scoped.holds(e.session))
      : entries;
    const found = searchGroups(
      narrow(within, filters),
      text,
      filters.length ? "session" : filter,
      expanded,
    );
    return filters.length ? found.filter((g) => g.entries.length > 0) : found;
  }, [entries, deferred, filter, filterable, expanded, scoped]);
  const offers = useMemo(() => {
    if (!filterable) return [];
    const named = (kind: SearchEntry["kind"]) =>
      entries.filter((e) => e.kind === kind).map((e) => e.title);
    return offeredFilters(deferred, { agents: named("agent"), nodes: named("node") });
  }, [entries, deferred, filterable]);
  /* every row the arrows reach: what completes a filter being typed, then a
     group's entries, then its "more" */
  const flat = useMemo(
    () => [
      ...offers.map((offer): Item => ({ key: `filter:${offer}`, offer })),
      ...groups.flatMap((g): Item[] => [
        ...g.entries,
        ...(g.more > 0 ? [{ key: `more:${g.kind}`, more: g.more, group: g.kind }] : []),
      ]),
    ],
    [offers, groups],
  );
  const [choice, setChoice] = useState<{ key: string; index: number } | null>(null);
  const found = choice ? flat.findIndex((item) => item.key === choice.key) : -1;
  const active = found >= 0 ? found : Math.min(choice?.index ?? 0, flat.length - 1);
  const current = flat[active];
  const activeKey = current?.key;
  /* Follow an explicit choice across reorders. If the row goes away (notably
     Show more), its replacement at the same position becomes the choice. */
  if (choice && (choice.index !== active || choice.key !== activeKey))
    setChoice(current ? { key: current.key, index: active } : null);
  const setActive = (index: number) => {
    const item = flat[index];
    if (item && item.key !== choice?.key) setChoice({ key: item.key, index });
  };
  const scopeOff = useRef<HTMLButtonElement>(null);
  const listId = useId();
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => {
    setChoice(null);
    setExpanded((was) => (was.size ? new Set() : was));
  }, [deferred, filter, scoped]);
  useEffect(() => {
    if (!activeKey) return;
    list.current
      ?.querySelector(`[data-key="${CSS.escape(activeKey)}"]`)
      ?.scrollIntoView({ block: "nearest" });
  }, [activeKey, active]);

  const addFilter = (offer: string) => {
    setQuery(withFilter(query, offer));
    searchInput.current?.focus();
  };
  const run = (e: Item) => {
    if ("offer" in e) return addFilter(e.offer);
    if ("more" in e) {
      setExpanded((was) => new Set([...was, e.group]));
      return;
    }
    closeSearch();
    /* an item on the active node opens in the mailbox's dialog over this
       page; one on another node is reached through its session, which
       carries the switch to that node */
    if (e.kind === "node") {
      if (e.nodeDid !== selected) switchToNode(e.nodeDid, actions.selectNode);
    } else if (e.kind === "attention") {
      if (e.item.nodeDid === selected) openInStack(e.item);
      else void openItem(e.item, actions.openMailboxItem);
    } else if (e.kind === "session")
      navigate({
        name: "session",
        sessionId: e.session.sessionId,
        nodeDid: e.session.nodeDid,
      });
    else if (e.kind === "action") e.run();
    else navigate(e.route);
  };

  /* a node's sessions: the list shows the node in use, so it changes with it */
  const openSessionsOf = (nodeDid: string) => {
    closeSearch();
    if (nodeDid === selected) navigate({ name: "sessions" });
    else switchToNode(nodeDid, actions.selectNode, { name: "sessions" });
  };
  const previewed =
    current && "kind" in current && PREVIEWED.has(filter) ? current : null;

  const caretAt = (at: number) => {
    const field = searchInput.current;
    return field?.selectionStart === at && field.selectionEnd === at;
  };
  const preview = useRef<HTMLDivElement>(null);
  /* A control focused in the preview can go away as its node changes, which
     leaves focus on the dialog or, in WebKit, on the page: the next key typed
     goes to the field. Esc and Tab are the dialog's, and Shift selects text. */
  useEffect(() => {
    const onKey = (ev: KeyboardEvent) => {
      const adrift =
        ev.target === document.body ||
        (ev.target instanceof Element && ev.target.matches('[role="dialog"]'));
      if (!adrift || ev.metaKey || ev.ctrlKey || ev.altKey) return;
      if (!["Escape", "Tab", "Shift"].includes(ev.key)) searchInput.current?.focus();
    };
    /* capture: the dialog stops the arrows it gets itself */
    document.addEventListener("keydown", onKey, true);
    return () => document.removeEventListener("keydown", onKey, true);
  }, [searchInput]);
  const previewControls = () => [
    ...(preview.current?.querySelectorAll<HTMLElement>(
      'a[href], button:not(:disabled):not([tabindex="-1"])',
    ) ?? []),
  ];
  /* → from the end of the field goes into the preview, and ← from the
     left end to the scope's button. In the preview the arrows and
     Tab step through its controls, and ← or stepping off either end comes
     back. Focus is moved here rather than left to Tab: the webview's own Tab
     passes over links. */
  const onPreviewKeyDown = (ev: React.KeyboardEvent) => {
    const step =
      ev.key === "ArrowDown" || (ev.key === "Tab" && !ev.shiftKey)
        ? 1
        : ev.key === "ArrowUp" || (ev.key === "Tab" && ev.shiftKey)
          ? -1
          : 0;
    if (step === 0 && ev.key !== "ArrowLeft") return;
    ev.preventDefault();
    const controls = previewControls();
    const at = controls.indexOf(document.activeElement as HTMLElement);
    const next = step === 0 || at < 0 ? undefined : controls[at + step];
    (next ?? searchInput.current)?.focus();
  };

  const onKeyDown = (ev: React.KeyboardEvent) => {
    /* an input method's own while it composes; WebKit's last one is known
       only by its key code */
    if (ev.nativeEvent.isComposing || ev.nativeEvent.keyCode === 229) return;
    if (preview.current?.contains(ev.target as Node)) return onPreviewKeyDown(ev);
    /* on the scope's button, Enter and Space press it; any other key goes on
       from the field */
    if (scopeOff.current && ev.target === scopeOff.current) {
      if (isEnter(ev) || ev.key === " ") return;
      searchInput.current?.focus();
      if (ev.key === "Backspace") {
        ev.preventDefault();
        setScope(null);
        return;
      }
      if (ev.key === "ArrowRight" || ev.key === "ArrowLeft") {
        ev.preventDefault();
        return;
      }
    }
    const plain = !ev.metaKey && !ev.ctrlKey && !ev.altKey && !ev.shiftKey;
    if (plain && ev.target === searchInput.current) {
      const beside =
        ev.key === "ArrowRight" && caretAt(query.length)
          ? previewControls()[0]
          : ev.key === "ArrowLeft" && caretAt(0)
            ? scopeOff.current
            : null;
      if (beside) {
        ev.preventDefault();
        beside.focus();
        return;
      }
    }
    if (ev.key === "Backspace" && !query && scoped) setScope(null);
    if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
      ev.preventDefault();
      const step = ev.key === "ArrowDown" ? 1 : -1;
      if (flat.length) setActive((active + step + flat.length) % flat.length);
    } else if (isEnter(ev) && current) {
      ev.preventDefault();
      if ((ev.metaKey || ev.ctrlKey) && "kind" in current && current.kind === "node")
        return openSessionsOf(current.nodeDid);
      run(current);
    } else if (ev.key === "Tab") {
      ev.preventDefault();
      const at = FILTERS.findIndex((f) => f.id === filter);
      const next = (at + (ev.shiftKey ? -1 : 1) + FILTERS.length) % FILTERS.length;
      setFilter(FILTERS[next]!.id);
    }
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col" onKeyDown={onKeyDown}>
      <div className="flex items-center gap-2 px-4 pt-4 pb-3">
        <Search className="size-4 shrink-0 text-muted-foreground" />
        {scoped && (
          <span className="flex h-6 max-w-56 shrink-0 items-center gap-1 rounded-md bg-accent pr-1 pl-2 text-xs">
            <span className="truncate">{scoped.label}</span>
            <button
              ref={scopeOff}
              type="button"
              aria-label={`Search every session, not only ${scoped.label}`}
              onClick={() => {
                setScope(null);
                searchInput.current?.focus();
              }}
              className="grid size-4 shrink-0 cursor-pointer place-items-center rounded text-muted-foreground hover:text-foreground"
            >
              <X className="size-3" />
            </button>
          </span>
        )}
        <input
          ref={searchInput}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          {...SEARCH_FIELD}
          placeholder={PLACEHOLDER[filter] ?? "Search sessions, agents and settings"}
          role="combobox"
          aria-expanded
          aria-controls={listId}
          aria-activedescendant={current ? `${listId}-${current.key}` : undefined}
          aria-label="Search"
          aria-describedby={previewed ? `${listId}-to-preview` : undefined}
          className="min-w-0 flex-1 bg-transparent text-base outline-none placeholder:text-muted-foreground"
        />
        {/* what can be typed to filter, until something is */}
        {filterable && !query && (
          <span className="flex shrink-0 gap-3 font-mono text-xs text-muted-foreground max-md:hidden">
            {FILTER_KEYS.map((key) => (
              <button
                key={key}
                type="button"
                tabIndex={-1}
                aria-label={`Filter sessions by ${key}`}
                onClick={() => addFilter(`${key}:`)}
                className="cursor-pointer hover:text-foreground"
              >
                {key}:
              </button>
            ))}
          </span>
        )}
      </div>
      <div role="radiogroup" aria-label="Kind" className="flex gap-1 px-3 pb-2">
        {FILTERS.map((f) => (
          <button
            key={f.id}
            type="button"
            role="radio"
            aria-checked={filter === f.id}
            tabIndex={-1}
            onClick={() => setFilter(f.id)}
            className={cn(
              "rounded-md px-2 py-1 text-xs text-muted-foreground hover:text-foreground",
              filter === f.id && "bg-accent text-foreground",
            )}
          >
            {f.label}
          </button>
        ))}
      </div>
      <div className="flex min-h-0 flex-1 border-t border-border">
        <div
          ref={list}
          id={listId}
          role="listbox"
          aria-label="Results"
          className="min-h-0 min-w-0 flex-1 overflow-y-auto px-2 py-2"
        >
          {offers.length > 0 && (
            <div role="group" aria-label="Filters" className="pb-1">
              <p className="px-3 pt-2 pb-1 text-xs text-muted-foreground">Filters</p>
              {offers.map((offer) => (
                <SmallRow
                  key={offer}
                  id={`${listId}-filter:${offer}`}
                  itemKey={`filter:${offer}`}
                  active={current?.key === `filter:${offer}`}
                  onHover={() =>
                    setActive(flat.findIndex((i) => i.key === `filter:${offer}`))
                  }
                  onRun={() => addFilter(offer)}
                >
                  <span className="truncate font-mono">{offer}</span>
                </SmallRow>
              ))}
            </div>
          )}
          {flat.length === 0 && (
            <p className="px-3 py-8 text-center text-sm text-muted-foreground">
              {deferred.trim()
                ? `Nothing matches “${deferred.trim()}”`
                : "Nothing here yet"}
            </p>
          )}
          {groups.map((g) => (
            <div key={g.kind} role="group" aria-label={g.label} className="pb-1">
              <p className="px-3 pt-2 pb-1 text-xs text-muted-foreground">{g.label}</p>
              {g.entries.map((e) => (
                <Row
                  key={e.key}
                  id={`${listId}-${e.key}`}
                  entry={e}
                  active={e === current}
                  onHover={() => setActive(flat.indexOf(e))}
                  onRun={() => run(e)}
                />
              ))}
              {g.more > 0 && (
                <SmallRow
                  id={`${listId}-more:${g.kind}`}
                  itemKey={`more:${g.kind}`}
                  active={current?.key === `more:${g.kind}`}
                  onHover={() =>
                    setActive(flat.findIndex((i) => i.key === `more:${g.kind}`))
                  }
                  onRun={() => setExpanded((was) => new Set([...was, g.kind]))}
                >
                  Show {g.more} more
                </SmallRow>
              )}
            </div>
          ))}
        </div>
        {/* the kinds with a preview keep its place while nothing is chosen,
            so the list doesn't change width under the pointer */}
        {PREVIEWED.has(filter) && (
          <div
            ref={preview}
            role="group"
            aria-label="Preview"
            /* a button pressed may go away or stop taking focus, as Start node
               does, so the field takes it back */
            onClick={(ev) => {
              if ((ev.target as Element).closest("button"))
                searchInput.current?.focus();
            }}
            data-testid="search-preview"
            className="w-84 shrink-0 overflow-y-auto border-l border-border p-4 max-md:hidden"
          >
            {previewed && <SearchPreview entry={previewed} onLeave={closeSearch} />}
          </div>
        )}
      </div>
      <div className="flex items-center gap-4 border-t border-border px-4 py-2 text-xs text-muted-foreground">
        <span className="flex items-center gap-1.5">
          {current && "offer" in current
            ? "Filter"
            : previewed?.kind === "node"
              ? "Switch"
              : "Open"}{" "}
          <Kbd>↵</Kbd>
        </span>
        {previewed?.kind === "node" && (
          <span className="flex items-center gap-1.5">
            Its sessions <Kbd>{IS_MAC ? "⌘↵" : "Ctrl ↵"}</Kbd>
          </span>
        )}
        <span className="flex items-center gap-1.5">
          Move <Kbd>↑</Kbd>
          <Kbd>↓</Kbd>
        </span>
        <span className="flex items-center gap-1.5">
          Kind <Kbd>⇥</Kbd>
        </span>
        {previewed && (
          <span
            id={`${listId}-to-preview`}
            className="flex items-center gap-1.5 max-md:hidden"
          >
            Preview <Kbd>→</Kbd>
          </span>
        )}
        <span className="ml-auto flex items-center gap-1.5">
          Close <Kbd>Esc</Kbd>
        </span>
      </div>
    </div>
  );
}

/** a row of the list: an entry, a group's "Show N more", or a filter that
    completes the one being typed */
type Item =
  | SearchEntry
  | { key: string; more: number; group: string }
  | { key: string; offer: string };

/* a row that acts on the list itself, quieter than a result */
function SmallRow({
  id,
  itemKey,
  active,
  onHover,
  onRun,
  children,
}: {
  id: string;
  itemKey: string;
  active: boolean;
  onHover: () => void;
  onRun: () => void;
  children: ReactNode;
}) {
  return (
    <div
      id={id}
      data-key={itemKey}
      role="option"
      aria-selected={active}
      onMouseMove={onHover}
      onClick={onRun}
      className={cn(
        "flex h-8 cursor-default items-center gap-3 rounded-lg px-3 text-xs text-muted-foreground",
        active && "bg-accent text-foreground",
      )}
    >
      <span className="size-4 shrink-0" aria-hidden="true" />
      {children}
    </div>
  );
}

function Row({
  id,
  entry: e,
  active,
  onHover,
  onRun,
}: {
  id: string;
  entry: SearchEntry;
  active: boolean;
  onHover: () => void;
  onRun: () => void;
}) {
  return (
    <div
      id={id}
      data-key={e.key}
      role="option"
      aria-selected={active}
      onMouseMove={onHover}
      onClick={onRun}
      className={cn(
        "flex h-8 cursor-default items-center gap-3 rounded-lg px-3 text-sm",
        active && "bg-accent",
      )}
    >
      {e.kind === "node" ? (
        <NodeResult entry={e} />
      ) : (
        <>
          <EntryIcon entry={e} />
          <span className="min-w-0 flex-1 truncate">
            {e.title}
            {/* a session's agent and node are its badge at the row's end */}
            {e.subtitle && (
              <span
                className={
                  e.kind === "session" ? "sr-only" : "ml-2 text-muted-foreground"
                }
              >
                {e.subtitle}
              </span>
            )}
          </span>
        </>
      )}
      {e.kind === "action" && e.keys && (
        <Kbd className="shrink-0 bg-transparent text-muted-foreground">{e.keys}</Kbd>
      )}
      {e.kind === "session" && (
        <NodeAgentStack
          nodeDid={e.session.nodeDid}
          agentDid={e.session.agentDid}
          size="sm"
        />
      )}
    </div>
  );
}

function EntryIcon({ entry: e }: { entry: SearchEntry }) {
  const box = "grid size-4 shrink-0 place-items-center text-muted-foreground";
  if (e.kind === "session") return <SessionStatus turnState={e.session.turnState} />;
  if (e.kind === "attention") {
    const k = KIND[e.item.kind];
    const Icon = k?.icon ?? Bell;
    return (
      <Icon className={cn("size-4 shrink-0", k?.tone ?? "text-muted-foreground")} />
    );
  }
  if (e.kind === "agent") return <Workflow className={box} />;
  if (e.kind === "node")
    return (
      <NodeAvatar
        name={e.name}
        avatar={e.avatar}
        rollId={e.nodeDid}
        className="size-4 shrink-0"
      />
    );
  const Icon = e.icon;
  return <Icon className={box} />;
}

/* a node's row: its portrait, name, where it is and what it has going on;
   the one in use is marked, and the one before it names the key that goes
   back to it */
function NodeResult({ entry: e }: { entry: Extract<SearchEntry, { kind: "node" }> }) {
  const lastKeys = useKeysHint("node.last");
  return (
    <>
      <NodeAvatar
        name={e.name}
        avatar={e.avatar}
        rollId={e.nodeDid}
        className="size-4 shrink-0"
      />
      <span className="min-w-0 flex-1 truncate">
        {e.title}
        {e.subtitle && <span className="ml-2 text-muted-foreground">{e.subtitle}</span>}
      </span>
      <NodeActivity nodeDid={e.nodeDid} />
      {e.current && (
        <span className="shrink-0 text-xs text-muted-foreground">Current</span>
      )}
      {e.last && lastKeys && (
        <Kbd className="shrink-0 bg-transparent text-muted-foreground">{lastKeys}</Kbd>
      )}
    </>
  );
}
