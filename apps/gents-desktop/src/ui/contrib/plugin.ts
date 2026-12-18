/* The plugin authoring contract. A plugin is a module that default-exports a
   GentsUxPlugin; it never touches the registry directly. It receives a
   scoped UxContext whose `register` stamps provenance (`source:
   'plugin:<id>'`) and namespaces the contribution id (`<id>:<localId>`), so
   authors write plain contributions and two plugins cannot collide. Every
   effect taken through the context is tracked and torn down on
   disable/reload/uninstall; a bare global is the author's leak. After
   hermes-agent's contrib/plugin.ts. */
import type {
  EvalBatchLaunchReceipt,
  EvalCancelReceipt,
  EvalCaseDetailResponse,
  EvalCatalogResponse,
  EvalLaunchReceipt,
  EvalRunDetailResponse,
  EvalRunWatchEvent,
  EvalRunsListResponse,
  EvalTrialDetailResponse,
} from "@source-inc/gents-desktop-client";
import type { Route } from "@/lib/router";
import type { NodeView } from "../../hooks/fleetStore";
import { onUxEvent, type UxEventListener } from "./events";
import { registry } from "./registry";
import { TRANSCRIPT_DIRECTIVE_AREA, type Contribution } from "./types";
import type { UxDeclaredContributions } from "./plugins-store";
import type {
  UxEval,
  UxEvalLaunchBatchInput,
  UxEvalLaunchInput,
  UxEvalOpenTrialTabRequest,
  UxNotificationKind,
  UxNotifyOutcome,
  UxNotifyRequest,
} from "@/sandbox/contract";

export type {
  UxEval,
  UxEvalLaunchBatchInput,
  UxEvalLaunchInput,
  UxEvalOpenTrialTabRequest,
  UxNotificationKind,
  UxNotifyOutcome,
  UxNotifyRequest,
};

/** a contribution as an author writes it: provenance and id scoping are the
    host's job, so those fields are off limits */
export type UxContribution = Omit<Contribution, "source" | "id"> & { id: string };

/** namespaced JSON persistence under `gents.ux.<id>.*` */
export interface UxStorage {
  get<T>(key: string, fallback: T): T;
  set(key: string, value: unknown): void;
  remove(key: string): void;
}

/** the OS door: every member resolves instead of throwing when the
    capability is absent (plain browser, older shell), so a caller branches
    on the result */
export interface UxOs {
  openExternal: (url: string) => Promise<boolean>;
  revealPath: (path: string) => Promise<boolean>;
  pickDirectory: (options?: {
    title?: string;
    defaultPath?: string | null;
  }) => Promise<string | null>;
}

/** what a plugin may read of the app, and the two verbs it may call on it.
    A node is the fleet store's view of a deployment: everything but its
    sessions and mailbox, which have their own stores. */
export interface UxShell {
  route: () => Route;
  navigate: (route: Route) => void;
  deployments: () => readonly NodeView[];
  selectedDeployment: () => NodeView | null;
  selectedSessionId: () => string | null;
  /** posts `content` as the user's next turn in the selected session, in
   *  the user's name (the app records no plugin provenance yet); rejects
   *  without a selected session, a user gesture and confirmation of the text */
  send: (content: string) => Promise<void>;
}

/** the app installs these once; a plugin reaches them only through ctx.
    No raw bridge verb: a plugin reaches the runtime through these names
    alone, so what a plugin may do is what this interface lists. */
/** one data call's answer, as the bridge gives it */
export interface UxDataCallResult {
  kind: "query" | "create" | "upsert";
  output: unknown;
}

export type UxDataWatchEvent =
  | { kind: "snapshot"; value: UxDataCallResult }
  | { kind: "reconnecting"; delay_ms: number }
  | { kind: "error"; message: string };

/** the plugin a host verb acts for: its id and the name the inventory shows */
export interface UxCaller {
  id: string;
  name: string;
}

/** the plugin a notification is from: `key` is what the person's switches
    are kept under (the pack's listing for a pack plugin, so another pack
    reusing the id inherits nothing), `kinds` what its module declared, and
    `pack` the pack it shipped in, which a notification names as its sender */
export interface UxNotifyCaller extends UxCaller {
  key: string;
  kinds: readonly UxNotificationKind[];
  pack?: string;
}

/** the host's shell: `send` takes the caller, which the plugin's context
    binds, so a plugin never names its own sender */
export type UxHostShell = Omit<UxShell, "send"> & {
  send: (content: string, caller: UxCaller) => Promise<void>;
  /** the nodes this desktop keeps (its saved runtimes), or null before they
      are read. A page's watches on a node no longer kept are closed even
      while no node is selected. Absent: no node is ever taken as gone. */
  knownNodes?: () => readonly string[] | null;
};

export interface UxHost {
  shell: UxHostShell;
  /** the calling plugin's declared tool and surface on its data node */
  data?: {
    call: (
      listing: string,
      nodeDid: string,
      surface: string,
      tool: string,
      args: Record<string, unknown>,
    ) => Promise<UxDataCallResult>;
    surfaces: (listing: string, nodeDid: string) => Promise<unknown[]>;
    watch?: (
      listing: string,
      nodeDid: string,
      surface: string,
      tool: string,
      args: Record<string, unknown>,
      listener: (event: UxDataWatchEvent) => void,
    ) => Promise<() => void>;
  };
  os: UxOs;

  /** capability-gated eval operations (`Page.capabilities: ["eval"]`) */
  eval?: {
    catalog: (listing: string, nodeDid: string) => Promise<EvalCatalogResponse>;
    caseDetail: (
      listing: string,
      nodeDid: string,
      definitionId: string,
      caseId: string,
    ) => Promise<EvalCaseDetailResponse>;
    launch: (
      listing: string,
      nodeDid: string,
      caller: UxCaller,
      request: UxEvalLaunchInput,
    ) => Promise<EvalLaunchReceipt>;
    launchBatch: (
      listing: string,
      nodeDid: string,
      caller: UxCaller,
      request: UxEvalLaunchBatchInput,
    ) => Promise<EvalBatchLaunchReceipt>;
    cancel: (
      listing: string,
      nodeDid: string,
      caller: UxCaller,
      runId: string,
    ) => Promise<EvalCancelReceipt>;
    listRuns: (listing: string, nodeDid: string) => Promise<EvalRunsListResponse>;
    runDetail: (
      listing: string,
      nodeDid: string,
      runId: string,
    ) => Promise<EvalRunDetailResponse>;
    streamRun: (
      listing: string,
      nodeDid: string,
      runId: string,
      listener: (event: EvalRunWatchEvent) => void,
    ) => Promise<() => void>;
    trialDetail: (
      listing: string,
      nodeDid: string,
      runId: string,
      trialId: string,
    ) => Promise<EvalTrialDetailResponse>;
    openTrialTab: (nodeDid: string, trial: UxEvalOpenTrialTabRequest) => Promise<void>;
    openTrialTabs: (
      nodeDid: string,
      trials: UxEvalOpenTrialTabRequest[],
    ) => Promise<void>;
  };

  notify?: (caller: UxNotifyCaller, request: unknown) => Promise<UxNotifyOutcome>;
  /** a change of the route, the selection or the fleet: what a frame's
      mirror of the shell follows */
  onShellChange?: (listener: () => void) => () => void;
}

export interface UxContext {
  /** the resolved source tag, `'plugin:<id>'` */
  readonly source: string;
  readonly pluginId: string;
  register: (c: UxContribution) => () => void;
  registerMany: (cs: UxContribution[]) => () => void;
  /** a cleanup that is not a contribution (a store subscription) */
  onDispose: (fn: () => void) => void;
  /** the desktop update stream by type; `'*'` for everything */
  onEvent: (type: string, listener: UxEventListener) => () => void;
  setTimeout: (fn: () => void, ms: number) => () => void;
  setInterval: (fn: () => void, ms: number) => () => void;
  addEventListener: (
    target: EventTarget,
    type: string,
    listener: EventListenerOrEventListenerObject,
    options?: AddEventListenerOptions | boolean,
  ) => () => void;
  /** posts `content` as the user's next turn in the selected session,
   *  visibly and in the user's name; the reverse channel of a transcript
   *  directive. Rejects without a selected session or outside a user
   *  gesture (a click or a key press): never from a timer, an effect or a
   *  directive's mount. */
  send: (content: string) => Promise<void>;
  /** a notification of one of the kinds the plugin declared; see the
      frame's contract */
  notify: (request: UxNotifyRequest) => Promise<UxNotifyOutcome>;
  shell: UxShell;
  storage: UxStorage;
  os: UxOs;
  /** the data door, scoped to this plugin's listing and data node */
  data: {
    readonly nodeDid: string | null;
    readonly supportsExpectedNode: boolean;
    call: (
      surface: string,
      tool: string,
      args?: Record<string, unknown>,
      expectedNodeDid?: string,
    ) => Promise<UxDataCallResult>;
    surfaces: () => Promise<unknown[]>;
    watch: (
      surface: string,
      tool: string,
      args: Record<string, unknown>,
      listener: (event: UxDataWatchEvent) => void,
    ) => Promise<() => void>;
  };
  /** capability-gated eval port, present only when the page declares `"eval"` */
  eval?: UxEval;
}

export interface GentsUxPlugin {
  /** stable slug; the `plugin:<id>` source and the id namespace */
  id: string;
  name?: string;
  description?: string;
  /** registers on load when the user has not chosen; false ships opt-in */
  defaultEnabled?: boolean;
  /** the kinds of notification it may raise, checked when it loaded */
  notifications?: readonly UxNotificationKind[];
  register: (ctx: UxContext) => void | Promise<void>;
}

/* ------------------------------------------------------------------------ */

let installedHost: UxHost | null = null;

/** the app's one call, before any plugin loads */
export function installUxHost(host: UxHost): void {
  installedHost = host;
}

export function uxHost(): UxHost | null {
  return installedHost;
}

function hostOrThrow(): UxHost {
  if (!installedHost) throw new Error("the UX plugin host is not installed yet");
  return installedHost;
}

function createStorage(scope: string): UxStorage {
  const scoped = (key: string) => `gents.ux.${scope}.${key}`;
  return {
    get(key, fallback) {
      try {
        const raw = window.localStorage.getItem(scoped(key));
        return raw === null ? fallback : (JSON.parse(raw) as typeof fallback);
      } catch {
        return fallback;
      }
    },
    set(key, value) {
      try {
        window.localStorage.setItem(scoped(key), JSON.stringify(value));
      } catch {
        /* nonfatal */
      }
    },
    remove(key) {
      try {
        window.localStorage.removeItem(scoped(key));
      } catch {
        /* nonfatal */
      }
    },
  };
}

/* timers and listeners a plugin takes out, retired as one disposer; a fired
   timeout drops out on its own so a long-lived plugin does not accumulate */
function createLifetime(track: (dispose: () => void) => void) {
  const cleanups = new Set<() => void>();
  let tracked = false;
  let disposed = false;
  const scoped = (cleanup: () => void) => {
    let active = true;
    const close = () => {
      if (!active) return;
      active = false;
      cleanups.delete(close);
      cleanup();
    };
    if (disposed) {
      close();
      return close;
    }
    cleanups.add(close);
    if (!tracked) {
      tracked = true;
      track(() => {
        disposed = true;
        let failed = false;
        let firstError: unknown;
        for (const pending of [...cleanups]) {
          try {
            pending();
          } catch (error) {
            if (!failed) firstError = error;
            failed = true;
          }
        }
        if (failed) throw firstError;
      });
    }
    return close;
  };
  return {
    scoped,
    setTimeout: (fn: () => void, ms: number) => {
      const id = globalThis.setTimeout(() => {
        close();
        fn();
      }, ms);
      const close = scoped(() => globalThis.clearTimeout(id));
      return close;
    },
    setInterval: (fn: () => void, ms: number) => {
      const id = globalThis.setInterval(fn, ms);
      return scoped(() => globalThis.clearInterval(id));
    },
    addEventListener: (
      target: EventTarget,
      type: string,
      listener: EventListenerOrEventListenerObject,
      options?: AddEventListenerOptions | boolean,
    ) => {
      target.addEventListener(type, listener, options);
      return scoped(() => target.removeEventListener(type, listener, options));
    },
  };
}

export class UndeclaredContributionError extends Error {}

/* the declared-contributions gate: a plugin may only register into areas
   its manifest named, and only claim directive names it named. A bundled
   plugin declares nothing and is not gated. */
function assertDeclared(
  pluginId: string,
  c: UxContribution,
  declared?: UxDeclaredContributions,
) {
  if (!declared) return;
  if (!declared.areas.includes(c.area)) {
    throw new UndeclaredContributionError(
      `${pluginId}: contribution "${c.id}" targets area "${c.area}", which the manifest does not declare (declared: ${declared.areas.join(", ") || "none"})`,
    );
  }
  if (c.area === TRANSCRIPT_DIRECTIVE_AREA) {
    const name = (c.data as { name?: unknown } | undefined)?.name;
    if (typeof name !== "string" || !declared.directives.includes(name)) {
      throw new UndeclaredContributionError(
        `${pluginId}: directive "${String(name)}" is not declared in the manifest (declared: ${declared.directives.join(", ") || "none"})`,
      );
    }
  }
}

/* a directive name has one owner: the first live registration. A second
   claim is refused here, when it is made, so neither `order` nor a later
   reload can move the name; it frees when the owner's registration is
   disposed. */
function assertUnclaimed(pluginId: string, id: string, c: UxContribution) {
  const name = (c.data as { name?: unknown } | undefined)?.name;
  if (typeof name !== "string" || name.length === 0) {
    throw new Error(`${pluginId}: a transcript directive needs a name`);
  }
  const owner = registry.find(
    TRANSCRIPT_DIRECTIVE_AREA,
    (e) => (e.data as { name?: unknown } | undefined)?.name === name,
  );
  if (owner && owner.id !== id) {
    throw new Error(
      `${pluginId}: directive "${name}" is already claimed by ${owner.source ?? owner.id}`,
    );
  }
}

export interface CreateContextOptions {
  /** every registration's disposer lands here; the loader runs them on unload */
  onDispose?: (dispose: () => void) => void;
  /** the manifest's declared contributions; absent means ungated (bundled) */
  declared?: UxDeclaredContributions;
  /** the runtime listing id (`<ns>/<pack>/<name>`) of a pack-shipped
      plugin: the key ctx.plugin calls under, which the bridge resolves to
      the pack; absent for a plugin outside a pack */
  listing?: string;
  dataNodeDid?: string | null;
  /** host capabilities declared on the page document (e.g. `["eval"]`) */
  capabilities?: readonly string[];
  /** the display name the send confirmation shows; the id when absent */
  name?: string;
  /** what the person's notification switches for it are kept under */
  notifier?: string;
  /** the kinds of notification its module declared */
  notifications?: readonly UxNotificationKind[];
  /** the pack it shipped in (`<ns>/<pack>`); absent outside a pack */
  pack?: string;
  /** what its storage is kept under; its id when absent */
  storage?: string;
}

export function createUxContext(
  pluginId: string,
  options: CreateContextOptions = {},
): UxContext {
  const source = `plugin:${pluginId}`;
  const scope = (c: UxContribution): Contribution => {
    if (typeof c.id !== "string" || !CONTRIBUTION_ID_RE.test(c.id)) {
      throw new Error(
        `${pluginId}: contribution id ${JSON.stringify(c.id)} must be one segment without whitespace, "/", "?", "#" or ":"`,
      );
    }
    assertDeclared(pluginId, c, options.declared);
    const id = `${pluginId}:${c.id}`;
    if (c.area === TRANSCRIPT_DIRECTIVE_AREA) assertUnclaimed(pluginId, id, c);
    /* the registry keeps its own frozen snapshot of the payload: what was
       checked is what is served, whatever the plugin does to its object
       afterwards */
    const data =
      typeof c.data === "object" && c.data !== null && !Array.isArray(c.data)
        ? Object.freeze({ ...(c.data as Record<string, unknown>) })
        : c.data;
    return { ...c, id, source, data };
  };
  const track = (dispose: () => void) => {
    options.onDispose?.(dispose);
    return dispose;
  };
  const { scoped: trackLifetime, ...lifetime } = createLifetime(track);
  const host = () => hostOrThrow();
  const dataNodeDid = (h: UxHost) =>
    options.dataNodeDid === undefined
      ? (h.shell.selectedDeployment()?.nodeDid ?? null)
      : options.dataNodeDid;
  const caller: UxCaller = { id: pluginId, name: options.name ?? pluginId };
  const send = (content: string) => host().shell.send(content, caller);
  const notify = (request: UxNotifyRequest) => {
    const h = host();
    if (!h.notify || !options.notifier)
      return Promise.reject(new Error(`${pluginId}: ctx.notify is unavailable here`));
    return h.notify(
      {
        ...caller,
        key: options.notifier,
        kinds: options.notifications ?? [],
        ...(options.pack ? { pack: options.pack } : {}),
      },
      request,
    );
  };
  return {
    source,
    pluginId,
    register: (c) => track(registry.register(scope(c))),
    registerMany: (cs) => track(registry.registerMany(cs.map(scope))),
    onDispose: (fn) => void track(fn),
    onEvent: (type, listener) => track(onUxEvent(type, listener)),
    ...lifetime,
    send,
    notify,
    get shell(): UxShell {
      return { ...host().shell, send };
    },
    storage: createStorage(options.storage ?? pluginId),
    get os() {
      return host().os;
    },
    data: {
      get nodeDid() {
        return dataNodeDid(host());
      },
      watch: async (surface, tool, args, listener) => {
        const h = host();
        const nodeDid = dataNodeDid(h);
        if (!options.listing || !h.data?.watch || !nodeDid)
          throw new Error(`${pluginId}: live data is unavailable`);
        const stop = await h.data.watch(
          options.listing,
          nodeDid,
          surface,
          tool,
          args,
          listener,
        );
        return trackLifetime(stop);
      },

      supportsExpectedNode: true,
      call: (surface, tool, args, expectedNodeDid) => {
        const h = host();
        const nodeDid = dataNodeDid(h);
        if (!options.listing || !h.data) {
          return Promise.reject(
            new Error(`${pluginId}: ctx.data needs a pack; this plugin ships in none`),
          );
        }
        if (!nodeDid)
          return Promise.reject(
            new Error(`${pluginId}: this app’s data node is unavailable`),
          );
        if (expectedNodeDid !== undefined && nodeDid !== expectedNodeDid)
          return Promise.reject(new Error(`${pluginId}: the app’s data node changed`));
        return h.data.call(options.listing, nodeDid, surface, tool, args ?? {});
      },
      surfaces: () => {
        const h = host();
        const nodeDid = dataNodeDid(h);
        if (!options.listing || !h.data) {
          return Promise.reject(
            new Error(`${pluginId}: ctx.data needs a pack; this plugin ships in none`),
          );
        }
        if (!nodeDid)
          return Promise.reject(
            new Error(`${pluginId}: this app’s data node is unavailable`),
          );
        return h.data.surfaces(options.listing, nodeDid);
      },
    },
    ...(options.capabilities?.includes("eval")
      ? {
          eval: {
            get nodeDid() {
              return dataNodeDid(host());
            },
            catalog: () => {
              const h = host();
              const nodeDid = dataNodeDid(h);
              if (!options.listing || !h.eval) {
                return Promise.reject(
                  new Error(`${pluginId}: ctx.eval is unavailable`),
                );
              }
              if (!nodeDid) {
                return Promise.reject(
                  new Error(`${pluginId}: no node is selected for eval operations`),
                );
              }
              return h.eval.catalog(options.listing, nodeDid);
            },
            caseDetail: (definitionId, caseId) => {
              const h = host();
              const nodeDid = dataNodeDid(h);
              if (!options.listing || !h.eval) {
                return Promise.reject(
                  new Error(`${pluginId}: ctx.eval is unavailable`),
                );
              }
              if (!nodeDid) {
                return Promise.reject(
                  new Error(`${pluginId}: no node is selected for eval operations`),
                );
              }
              return h.eval.caseDetail(options.listing, nodeDid, definitionId, caseId);
            },
            launch: (request) => {
              const h = host();
              const nodeDid = dataNodeDid(h);
              if (!options.listing || !h.eval) {
                return Promise.reject(
                  new Error(`${pluginId}: ctx.eval is unavailable`),
                );
              }
              if (!nodeDid) {
                return Promise.reject(
                  new Error(`${pluginId}: no node is selected for eval operations`),
                );
              }
              return h.eval.launch(options.listing, nodeDid, caller, request);
            },
            launchBatch: (request) => {
              const h = host();
              const nodeDid = dataNodeDid(h);
              if (!options.listing || !h.eval) {
                return Promise.reject(
                  new Error(`${pluginId}: ctx.eval is unavailable`),
                );
              }
              if (!nodeDid) {
                return Promise.reject(
                  new Error(`${pluginId}: no node is selected for eval operations`),
                );
              }
              return h.eval.launchBatch(options.listing, nodeDid, caller, request);
            },
            cancel: (runId) => {
              const h = host();
              const nodeDid = dataNodeDid(h);
              if (!options.listing || !h.eval) {
                return Promise.reject(
                  new Error(`${pluginId}: ctx.eval is unavailable`),
                );
              }
              if (!nodeDid) {
                return Promise.reject(
                  new Error(`${pluginId}: no node is selected for eval operations`),
                );
              }
              return h.eval.cancel(options.listing, nodeDid, caller, runId);
            },
            listRuns: () => {
              const h = host();
              const nodeDid = dataNodeDid(h);
              if (!options.listing || !h.eval) {
                return Promise.reject(
                  new Error(`${pluginId}: ctx.eval is unavailable`),
                );
              }
              if (!nodeDid) {
                return Promise.reject(
                  new Error(`${pluginId}: no node is selected for eval operations`),
                );
              }
              return h.eval.listRuns(options.listing, nodeDid);
            },
            runDetail: (runId) => {
              const h = host();
              const nodeDid = dataNodeDid(h);
              if (!options.listing || !h.eval) {
                return Promise.reject(
                  new Error(`${pluginId}: ctx.eval is unavailable`),
                );
              }
              if (!nodeDid) {
                return Promise.reject(
                  new Error(`${pluginId}: no node is selected for eval operations`),
                );
              }
              return h.eval.runDetail(options.listing, nodeDid, runId);
            },
            streamRun: async (runId, listener) => {
              const h = host();
              const nodeDid = dataNodeDid(h);
              if (!options.listing || !h.eval || !nodeDid) {
                throw new Error(`${pluginId}: live eval stream is unavailable`);
              }
              const stop = await h.eval.streamRun(
                options.listing,
                nodeDid,
                runId,
                listener,
              );
              return trackLifetime(stop);
            },
            trialDetail: (runId, trialId) => {
              const h = host();
              const nodeDid = dataNodeDid(h);
              if (!options.listing || !h.eval) {
                return Promise.reject(
                  new Error(`${pluginId}: ctx.eval is unavailable`),
                );
              }
              if (!nodeDid) {
                return Promise.reject(
                  new Error(`${pluginId}: no node is selected for eval operations`),
                );
              }
              return h.eval.trialDetail(options.listing, nodeDid, runId, trialId);
            },
            openTrialTab: (trial) => {
              const h = host();
              const nodeDid = dataNodeDid(h);
              if (!h.eval || !nodeDid) {
                return Promise.reject(
                  new Error(`${pluginId}: ctx.eval.openTrialTab is unavailable`),
                );
              }
              return h.eval.openTrialTab(nodeDid, trial);
            },
            openTrialTabs: (trials) => {
              const h = host();
              const nodeDid = dataNodeDid(h);
              if (!h.eval || !nodeDid) {
                return Promise.reject(
                  new Error(`${pluginId}: ctx.eval.openTrialTabs is unavailable`),
                );
              }
              return h.eval.openTrialTabs(nodeDid, trials);
            },
          } satisfies UxEval,
        }
      : {}),
  };
}

export { UX_PLUGIN_ID_RE, isValidUxPluginId } from "@/sandbox/contract";

/** a contribution's local id: one segment, legal in a route */
const CONTRIBUTION_ID_RE = /^[^\s/?#:]{1,128}$/;

export { isGentsUxPlugin } from "@/sandbox/contract";
