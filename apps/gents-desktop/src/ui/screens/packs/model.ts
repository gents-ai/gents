import { useStore } from "zustand";
import { useShallow } from "zustand/react/shallow";
import { createStore } from "zustand/vanilla";
import type { InstalledPack, PackInfo } from "@source-inc/gents-desktop-client";
import type { UxPluginRecord } from "@/ui/contrib/plugins-store";
import type { Contribution } from "@/ui/contrib/types";
import type { NodeView } from "@/hooks/fleetStore";
import type { ScrollPlace } from "@/ui/hooks/useKeptScroll";
import { errorText } from "@/lib/errorText";
import { newestWins } from "@/lib/reads";
import type { RegistryPage } from "@/ui/screens/agent/useRegistrySearch";
import {
  kindOf,
  PACK_KINDS,
  packContents,
  SETTING_KINDS,
  type PackItem,
} from "@/ui/screens/agent/packContents";

type PackApi = {
  listInstalledPacks: (nodeDid?: string) => Promise<{ packs: InstalledPack[] }>;
  packInfo: (pack: string) => Promise<PackInfo>;
};

export type InstalledPackList = {
  packs: InstalledPack[] | null;
  unread: string | null;
};

const UNREAD_PACKS: InstalledPackList = { packs: null, unread: null };
const reads = new Map<string | undefined, symbol>();

const installed = createStore<
  InstalledPackList & {
    byNode: Record<string, InstalledPackList>;
    info: Record<string, PackInfo | "unread">;
  }
>(() => ({ ...UNREAD_PACKS, byNode: {}, info: {} }));

export async function readInstalledPacks(api: PackApi, nodeDid?: string) {
  const read = Symbol();
  reads.set(nodeDid, read);
  let result: InstalledPackList;
  try {
    const report = await api.listInstalledPacks(nodeDid);
    result = { packs: report.packs, unread: null };
  } catch (error) {
    result = { packs: [], unread: errorText(error) };
  }
  if (reads.get(nodeDid) !== read) return;
  reads.delete(nodeDid);
  if (nodeDid) {
    installed.setState((s) => ({ byNode: { ...s.byNode, [nodeDid]: result } }));
  } else {
    installed.setState(result);
  }
}

export const useInstalledPacks = () => useStore(installed);
export const useNodeInstalledPacks = (nodeDid: string | undefined) =>
  useStore(
    installed,
    useShallow((s) =>
      nodeDid
        ? (s.byNode[nodeDid] ?? UNREAD_PACKS)
        : { packs: s.packs, unread: s.unread },
    ),
  );

/* the registry account this device is signed in as: undefined until read,
   null when signed out or unreadable */
const account = createStore<{ username: string | null | undefined }>(() => ({
  username: undefined,
}));

const accountReads = newestWins();

/** Reads the account once for the app; `again` reads it anew, where signing
    in or out may have changed it. */
export async function readRegistryAccount(
  api: { readPackAccount: () => Promise<{ account: { username: string } }> },
  again = false,
) {
  if (!again && account.getState().username !== undefined) return;
  const newest = accountReads.begin();
  let username: string | null;
  try {
    username = (await api.readPackAccount()).account.username;
  } catch {
    username = null;
  }
  if (newest()) account.setState({ username });
}

export const useRegistryAccount = () => useStore(account, (s) => s.username);

/** Who published a pack, as the registry says: you, someone else by name,
    or unknown when the registry has no word on it. */
export function publisherOf(
  info: PackInfo | "unread" | undefined,
  me: string | null | undefined,
): { name: string; yours: boolean } | null {
  if (!info || info === "unread") return null;
  const owner = text(info.owner);
  if (!owner) return null;
  return { name: owner, yours: Boolean(me) && owner === me };
}

export function publisherBadge(
  info: PackInfo | "unread" | undefined,
  me: string | null | undefined,
): string | null {
  const publisher = publisherOf(info, me);
  if (!publisher || !me) return null;
  return publisher.yours ? "Yours" : `By ${publisher.name}`;
}

type PacksView = "installed" | "registry";

/* Which list the Packs page shows, what it searches, the registry's page it
   last showed and where each list was scrolled to, kept while the app runs
   so a pack opened and closed returns to the same place. */
const listView = createStore<{
  view: PacksView;
  query: string;
  /** the publisher (namespace) the registry list is narrowed to */
  author: string | null;
  authors: readonly string[];
  registry: RegistryPage | null;
  scroll: Record<PacksView, number>;
}>(() => ({
  view: "installed",
  query: "",
  author: null,
  authors: [],
  registry: null,
  scroll: { installed: 0, registry: 0 },
}));

/* what the page draws from; the registry's page and the scroll are read
   when the list mounts, so a scroll doesn't draw the page again */
export const usePacksListView = () =>
  useStore(
    listView,
    useShallow(({ view, query, author }) => ({ view, query, author })),
  );
export const packsListView = () => listView.getState();
export const rememberPacksView = (view: PacksView) => listView.setState({ view });
export const rememberPacksQuery = (query: string) => listView.setState({ query });
export const rememberPacksAuthor = (author: string | null) =>
  listView.setState({ author });
export const keepRegistryPage = (registry: RegistryPage) =>
  listView.setState((s) => {
    const named = new Set(s.authors);
    for (const p of registry.found) named.add(p.namespace);
    return named.size === s.authors.length
      ? { registry }
      : { registry, authors: [...named].sort((a, b) => a.localeCompare(b)) };
  });
export const usePacksAuthors = () => useStore(listView, (s) => s.authors);
export const packsScroll: ScrollPlace<PacksView> = {
  read: (view) => listView.getState().scroll[view],
  keep: (view, top) =>
    listView.setState((s) => ({ scroll: { ...s.scroll, [view]: top } })),
};
/** the registry's packs from one publisher, on the Packs page */
export const showPublisher = (author: string) =>
  listView.setState({ view: "registry", query: "", author });

/** The registry's page for a pack: its description and versions. Read once
    per pack; a pack the registry can't answer for is shown without them. */
export async function readPackInfo(api: PackApi, pack: string) {
  if (pack in installed.getState().info) return;
  installed.setState((s) => ({ info: { ...s.info, [pack]: "unread" } }));
  try {
    const info = await api.packInfo(pack);
    installed.setState((s) => ({ info: { ...s.info, [pack]: info } }));
  } catch {
    /* stays unread: the pack shows without the registry's words */
  }
}

/** forgets what was read, and the registry page and places the lists kept */
/* Which rows of a pack's page are open or shut and how far down it was, kept
   while the app runs so coming back from one of its items finds it as it was. */
type PackPlace = { shut: Record<string, boolean>; other: boolean; top: number };
const NO_PLACE: PackPlace = { shut: {}, other: false, top: 0 };
const packPlaces = createStore<Record<string, PackPlace>>(() => ({}));
export const usePackPlace = (place: string) =>
  useStore(packPlaces, (s) => s[place] ?? NO_PLACE);
export const packPlaceTop = (place: string) => packPlaces.getState()[place]?.top ?? 0;
export const keepPackPlace = (place: string, patch: Partial<PackPlace>) =>
  packPlaces.setState((s) => ({
    ...s,
    [place]: { ...NO_PLACE, ...s[place], ...patch },
  }));

export function resetInstalledPacks() {
  reads.clear();
  installed.setState({ ...UNREAD_PACKS, byNode: {}, info: {} }, true);
  accountReads.supersede();
  account.setState({ username: undefined });
  listView.setState({ registry: null, scroll: { installed: 0, registry: 0 } });
  packPlaces.setState({}, true);
}

export const shortName = (pack: string) => pack.slice(pack.lastIndexOf("/") + 1);
export const namespaceOf = (pack: string) =>
  pack.includes("/") ? pack.slice(0, pack.indexOf("/")) : "";

export const text = (value: unknown): string | null =>
  typeof value === "string" && value.trim() ? value : null;

/** a version's size, as the registry lists it */
export function sizeOf(
  info: { versions?: unknown } | undefined | null,
  version: string | null,
) {
  if (!info || !Array.isArray(info.versions)) return null;
  const v = info.versions.find(
    (x) =>
      typeof x === "object" &&
      x !== null &&
      (x as { version?: unknown }).version === version,
  ) as { size_bytes?: unknown } | undefined;
  return typeof v?.size_bytes === "number" ? v.size_bytes : null;
}

export function bytes(n: number) {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}

export type PackVersion = { version: string; publishedAt: string | null };

/** the versions the registry offers, newest first, leaving out yanked ones */
export function versionsOf(info: PackInfo | undefined): PackVersion[] {
  if (!info || !Array.isArray(info.versions)) return [];
  return info.versions
    .filter(
      (v): v is { version: string; published_at?: string | null; yanked?: boolean } =>
        typeof v === "object" &&
        v !== null &&
        typeof (v as { version?: unknown }).version === "string" &&
        !(v as { yanked?: boolean }).yanked,
    )
    .map((v) => ({ version: v.version, publishedAt: v.published_at ?? null }))
    .reverse();
}

/** The pages a pack installed, as this window lists them. */
export function pluginsOf(
  records: Readonly<Record<string, UxPluginRecord>>,
  pack: string,
): UxPluginRecord[] {
  return Object.values(records)
    .filter((r) => r.pack === pack)
    .sort((a, b) => a.name.localeCompare(b.name));
}

export const pageOf = (pages: readonly Contribution[], pluginId: string) =>
  pages.find((c) => c.source === `plugin:${pluginId}` && c.render);

export type PackPart = {
  one: string;
  many: string;
  count: number;
  /** the configuration section that lists them; pages have none */
  section: string | null;
  /** each one, by its id in that section and its name */
  items: PackItem[];
};

/** What a pack added to the node, by kind, in the words people use: its
    documents (each kind listed in the node's configuration), then the pages
    its plugins draw. */
export function partsOf(
  node: NodeView,
  pack: string,
  records: Readonly<Record<string, UxPluginRecord>>,
  pages: readonly Contribution[],
): PackPart[] {
  const shown = pluginsOf(records, pack)
    .filter((r) => pageOf(pages, r.id))
    .map((r) => ({ id: r.id, name: pageOf(pages, r.id)?.title ?? r.name }));
  return [
    ...packContents(node, pack).map(({ one, many, count, section, items }) => ({
      one,
      many,
      count,
      section,
      items,
    })),
    ...(shown.length
      ? [
          {
            one: "page",
            many: "pages",
            count: shown.length,
            section: null,
            items: shown,
          },
        ]
      : []),
  ];
}

/** One thing a pack added, with what it's tied to nested under it. */
export type Resource = {
  section: string;
  /** the collection a review reports it in, where it came from a review */
  collection?: string;
  /** its kind, as a word */
  kind: string;
  id: string;
  name: string;
  /** how it relates to what it's nested under */
  relation: string | null;
  children: Resource[];
};

/** How a pack's documents are tied together: the agent a task runs, the
    context an agent runs with (its tool set, skills and compaction), the
    targets a tool set calls, and the agent a target reaches. */
export type ResourceLinks = {
  agentOfTask: (taskId: string) => string | null | undefined;
  contextOfAgent: (agentDid: string) =>
    | {
        context_id?: string | null;
        tools_id?: string | null;
        skill_ids?: readonly string[] | null;
        compaction_id?: string | null;
      }
    | undefined;
  targetsOfTools: (toolsId: string) => readonly string[];
  agentOfTarget: (targetId: string) => string | null | undefined;
};

/** the ties among what a node has */
export function nodeLinks(node: NodeView): ResourceLinks {
  return {
    agentOfTask: (taskId) => node.tasks.find((x) => x.taskId === taskId)?.agentDid,
    contextOfAgent: (agentDid) => {
      const agent = node.agents.find((x) => x.agentDid === agentDid);
      return agent?.contextId
        ? node.contexts.find((c) => c.context_id === agent.contextId)
        : undefined;
    },
    targetsOfTools: (toolsId) => {
      const tools = node.tools.find((t) => t.tools_id === toolsId);
      return [
        ...(tools?.agents?.target_ids ?? []),
        /* a tool set also reaches agents through its plugins' background jobs */
        ...(tools?.integrations?.plugins ?? []).flatMap(
          (plugin) => plugin.job?.agent_targets ?? [],
        ),
      ];
    },
    agentOfTarget: (targetId) =>
      node.agentTargets?.find((t) => t.target_id === targetId)?.agent_did,
  };
}

/** What a pack added, the way it fits together. */
export type ResourceTree = {
  /** each agent with the tasks that run it, the tool sets and skills its
      context gives it and the targets that reach it, then whatever else
      people look for, each tool set with the targets it calls */
  tree: Resource[];
  /** the settings that belong to nothing else it added */
  other: Resource[];
};

const capital = (word: string) => word.charAt(0).toUpperCase() + word.slice(1);

/** What a pack added, the way it fits together. An agent's context, and the
    compaction that context uses, are part of the agent: its page shows them.
    A target is listed under the tool set that calls it, or else under the
    agent it reaches. A setting none of that ties to anything is listed in
    `other`, never left out. */
export function resourceTree(
  parts: readonly PackPart[],
  settings: readonly PackItem[],
  links: ResourceLinks,
): ResourceTree {
  const listed = parts.filter(
    (p): p is PackPart & { section: string } => p.section !== null,
  );
  const of = (section: string) =>
    listed.find((p) => p.section === section)?.items ?? [];
  const resource = (
    section: string,
    item: PackItem,
    relation: string | null = null,
  ): Resource => {
    const one = listed.find((p) => p.section === section)?.one ?? section;
    return {
      section,
      ...(item.collection ? { collection: item.collection } : {}),
      kind: capital(one),
      id: item.id,
      name: item.name,
      relation,
      children: [],
    };
  };
  const folded = new Set<PackItem>();
  const setting = (collection: string, id: string | null | undefined) => {
    const found = id
      ? settings.find((s) => s.collection === collection && s.id === id)
      : undefined;
    if (found) folded.add(found);
    return found;
  };
  const asSetting = (item: PackItem, relation: string | null = null): Resource => {
    const known = SETTING_KINDS.find((k) => k.collection === item.collection);
    return {
      section: known?.section ?? "",
      ...(item.collection ? { collection: item.collection } : {}),
      kind: capital(kindOf(item.collection ?? "")),
      id: item.id,
      name: item.name,
      relation,
      children: [],
    };
  };
  const agentName = (id: string | null | undefined) =>
    of("agents").find((a) => a.id === id)?.name;
  const called = new Set(of("tools").flatMap((t) => links.targetsOfTools(t.id)));
  const toolSet = (item: PackItem, relation: string | null = null): Resource => ({
    ...resource("tools", item, relation),
    children: links.targetsOfTools(item.id).flatMap((id) => {
      const target = setting("AgentTarget", id);
      if (!target) return [];
      const agent = agentName(links.agentOfTarget(id));
      return [asSetting(target, agent ? `calls ${agent}` : "it calls")];
    }),
  });
  const tied = new Set<string>();
  const agents = of("agents").map((a) => {
    const context = links.contextOfAgent(a.id);
    if (setting("AgentContext", context?.context_id)) {
      setting("CompactionConfig", context?.compaction_id);
    }
    const tools = of("tools").filter((t) => context?.tools_id === t.id);
    const children = [
      ...of("tasks")
        .filter((t) => links.agentOfTask(t.id) === a.id)
        .map((t) => resource("tasks", t, "runs it")),
      ...tools.map((t) => toolSet(t, "it uses")),
      ...of("skills")
        .filter((k) => context?.skill_ids?.includes(k.id))
        .map((k) => resource("skills", k, "it uses")),
    ];
    for (const c of children) tied.add(`${c.section}:${c.id}`);
    const reaching = settings
      .filter(
        (s) =>
          s.collection === "AgentTarget" &&
          !called.has(s.id) &&
          links.agentOfTarget(s.id) === a.id,
      )
      .map((s) => {
        folded.add(s);
        return asSetting(s, "reaches it");
      });
    return { ...resource("agents", a), children: [...children, ...reaching] };
  });
  const rest = listed
    .filter((p) => p.section !== "agents")
    .flatMap((p) =>
      p.items
        .filter((i) => !tied.has(`${p.section}:${i.id}`))
        .map((i) => (p.section === "tools" ? toolSet(i) : resource(p.section, i))),
    );
  return {
    tree: [...agents, ...rest],
    other: settings.filter((s) => !folded.has(s)).map((s) => asSetting(s)),
  };
}

/** what's nested under one thing a pack added, counted by kind */
export function summaryOf(children: readonly Resource[]): string[] {
  const counts = new Map<string, number>();
  for (const c of children) counts.set(c.section, (counts.get(c.section) ?? 0) + 1);
  return [...counts].map(([section, n]) => {
    const known = [...PACK_KINDS, ...SETTING_KINDS].find((k) => k.section === section);
    const one = known?.one ?? children.find((c) => c.section === section)!.kind;
    return `${n} ${n === 1 ? one.toLowerCase() : (known?.many ?? `${one.toLowerCase()}s`)}`;
  });
}

/** the settings that belong to nothing else, counted */
export const otherLabel = (n: number) =>
  `${n} other ${n === 1 ? "setting" : "settings"}`;

export const partLabel = (p: PackPart) =>
  `${p.count} ${p.count === 1 ? p.one : p.many}`;

/** what an installed pack's card says under its name */
/** The versions the node's pack store holds beside the installed one,
    newest first; none when the store is out of reach (a remote node). */
export const storedVersionsOf = (pack: InstalledPack) =>
  pack.other_stored_versions ?? [];

/** The newest stored version, when it isn't the one installed: it can be
    installed with no download. */
export function storedBeside(pack: InstalledPack): string | null {
  const newest = pack.available_version;
  if (!newest || newest === pack.installed) return null;
  return storedVersionsOf(pack).some((v) => v.version === newest) ? newest : null;
}

export function statusOf(pack: InstalledPack): { text: string; warn: boolean } {
  /* an install with no archive can't be repaired or reinstalled from the
     store, which matters more than a newer version */
  if (pack.archive_missing) {
    return { text: `${pack.installed} · archive missing`, warn: true };
  }
  if (pack.outdated && pack.latest) {
    return { text: `${pack.installed} · ${pack.latest} available`, warn: true };
  }
  const stored = storedBeside(pack);
  if (stored) {
    return { text: `${pack.installed} installed · ${stored} stored`, warn: false };
  }
  /* a failed check says so on the pack's own page, not in every row */
  return { text: pack.installed, warn: false };
}

export function sourceOf(pack: InstalledPack): string | null {
  const source = pack.source;
  switch (source?.kind) {
    case "local":
      return source.file_name ? `From ${source.file_name}` : "From a file";
    case "store":
      return "From this node's pack store";
    case "registry":
      return "From the registry";
    case "workspace":
      return "Built from a source workspace";
    default:
      return null;
  }
}

/** installed packs in a steady order: ones with an update first, then by
    the name the row shows */
export function byAttention(a: InstalledPack, b: InstalledPack) {
  const due = (p: InstalledPack) => (p.outdated && p.latest ? 0 : 1);
  return (
    due(a) - due(b) ||
    shortName(a.pack).localeCompare(shortName(b.pack)) ||
    a.pack.localeCompare(b.pack)
  );
}

export const matches = (pack: string, query: string) =>
  query
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean)
    .every((word) => pack.toLowerCase().includes(word));

/** why a pack can't be changed from here, or null when it can: packs
    install on the desktop's own node, and another node's on that machine */
export const elsewhere = (local: boolean, name: string) =>
  local ? null : `Packs on ${name} are installed on that machine`;
