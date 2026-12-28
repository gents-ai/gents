/* The shell's side of a plugin's sandbox: one frame per enabled plugin,
   one MessagePort, and the port is the plugin's identity. Everything the
   frame asks for is answered through the host-side UxContext built for
   this plugin (scoped storage, the pack of its listing, the declared
   areas), so the message carries no identity and could not claim one. A
   plugin's shell-rendered contributions arrive as data and are registered
   here on its behalf; its pages draw in the frame, which the stage
   positions over the viewport that shows them. */
import { createElement } from "react";
import { toast } from "sonner";

import type {
  UxContext,
  UxEvalOpenTrialTabRequest,
  UxHost,
  UxNotificationKind,
} from "./plugin";
import { uxHost } from "./plugin";
import { onUxEvent } from "./events";
import { patchUxPlugin, type UxDeclaredContributions } from "./plugins-store";
import { unloadUxPlugin } from "./activate";
import { frameNonce, loadRuntimeAssets, sandboxDocument } from "./frame-document";
import { placeFrame, stageElement } from "./frame-stage";
import { FrameViewport } from "./react/frame-viewport";
import { parseNotificationKinds } from "./notification-kinds";
import { DirectiveChip, HeaderActionButton } from "./react/shell-widgets";
import { pluginIcon } from "./icons";
import type { NavItem } from "@/ui/app/navRegistry";
import type { Route } from "@/ui/lib/router";
import { reducedMotion } from "@/ui/motion";

/* the row lights for the route it points at: by name, and by the field
   that tells two rows of one name apart; a node is not one of them */
function routeMatches(to: Record<string, unknown>, route: Route): boolean {
  if (route.name !== to.name) return false;
  switch (route.name) {
    case "plugin":
      return route.pluginId === to.pluginId;
    case "agent":
      return route.section === to.section;
    case "session":
      return to.sessionId === undefined || route.sessionId === to.sessionId;
    default:
      return true;
  }
}
import {
  AGENT_SECTIONS_AREA,
  NAV_AREA,
  PLUGIN_PAGE_AREA,
  SESSION_HEADER_ACTIONS_AREA,
  TRANSCRIPT_DIRECTIVE_AREA,
  type AgentSectionProps,
  type DirectiveChipData,
  type HeaderActionData,
  type NavRowData,
} from "./types";
import {
  FRAME_LOAD_TIMEOUT_MS,
  isCallbackHandle,
  isRpcVerb,
  type Appearance,
  type FrameToHost,
  type HostToFrame,
  type LoadedPlugin,
  type PreviewConsoleEntry,
  type ShellSnapshot,
  type WireContribution,
} from "@/ui/sandbox/protocol";

/* ---- the transport: a real frame, or whatever a test installs ---- */

export interface FrameTransport {
  post: (message: HostToFrame) => void;
  onMessage: (handler: (message: FrameToHost) => void) => void;
  /** the frame element, for the stage; absent in-process */
  element?: HTMLIFrameElement;
  destroy: () => void;
}

export type TransportFactory = (key: string) => FrameTransport;

function createIframeTransport(key: string): FrameTransport {
  const iframe = document.createElement("iframe");
  /* scripts only: no same-origin (so the origin is opaque and the shell's
     IPC refuses it), no forms, no popups, no top navigation */
  iframe.setAttribute("sandbox", "allow-scripts");
  iframe.setAttribute("title", `plugin ${key}`);
  iframe.dataset.uxFrame = key;
  stageElement().appendChild(iframe);
  /* parked until a viewport shows a surface: an unstyled frame is a
     300x150 box at the stage's corner, painting the runtime's background
     over the shell */
  placeFrame(key, iframe, null);
  const channel = new MessageChannel();
  let handler: ((message: FrameToHost) => void) | null = null;
  const queued: HostToFrame[] = [];
  let connected = false;
  let destroyed = false;
  let runtime = "";
  channel.port1.onmessage = (event: MessageEvent<FrameToHost>) => handler?.(event.data);
  iframe.addEventListener("load", () => {
    if (destroyed || !iframe.srcdoc) return;
    /* the frame's origin is opaque, so the only target that reaches it is "*";
       the port travels with the connect message and is the channel from
       here, and the runtime's text travels with it (frame-document.ts) */
    iframe.contentWindow?.postMessage({ t: "connect", runtime }, "*", [channel.port2]);
    connected = true;
    for (const message of queued.splice(0)) channel.port1.postMessage(message);
  });
  /* the document is written by the shell: the frame fetches nothing. A
     runtime that cannot be read surfaces as the frame's load failure, on
     the plugin's row. */
  void loadRuntimeAssets().then(
    (assets) => {
      if (destroyed) return;
      runtime = assets.js;
      iframe.srcdoc = sandboxDocument(frameNonce(), assets.css);
    },
    (error: unknown) => {
      if (destroyed) return;
      handler?.({
        t: "failed",
        error: error instanceof Error ? error.message : String(error),
      });
    },
  );
  return {
    element: iframe,
    post: (message) => {
      if (connected) channel.port1.postMessage(message);
      else queued.push(message);
    },
    onMessage: (next) => {
      handler = next;
    },
    destroy: () => {
      destroyed = true;
      channel.port1.close();
      iframe.remove();
    },
  };
}

let transportFactory: TransportFactory = createIframeTransport;

const FRAME_AUDIT_TIMEOUT_MS = 8_000;

/** test seam: build frames in-process */
export function setSandboxTransportFactory(factory: TransportFactory | null): void {
  transportFactory = factory ?? createIframeTransport;
}

/* ---- the appearance and the shell snapshot, pushed to every live frame ---- */

const liveHosts = new Set<SandboxHost>();

const currentAppearance = (): Appearance =>
  typeof document === "undefined"
    ? { theme: "light", reduceMotion: false }
    : {
        theme: document.documentElement.dataset.theme === "dark" ? "dark" : "light",
        reduceMotion: reducedMotion(),
      };

let appearanceObserver: MutationObserver | null = null;
function watchAppearance() {
  if (
    appearanceObserver ||
    typeof MutationObserver === "undefined" ||
    typeof document === "undefined"
  )
    return;
  appearanceObserver = new MutationObserver(() => {
    const appearance = currentAppearance();
    for (const host of liveHosts) host.post({ t: "appearance", appearance });
  });
  appearanceObserver.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["data-theme", "data-reduce-motion"],
  });
}

function snapshot(host: UxHost): ShellSnapshot {
  return {
    route: host.shell.route(),
    deployments: host.shell.deployments() as unknown[],
    selectedDeployment: host.shell.selectedDeployment(),
    selectedSessionId: host.shell.selectedSessionId(),
  };
}

let shellSubscribed = false;
function watchShell() {
  if (shellSubscribed) return;
  const host = uxHost();
  if (!host?.onShellChange) return;
  shellSubscribed = true;
  host.onShellChange(() => {
    const shell = snapshot(host);
    const known = host.shell.knownNodes?.() ?? null;
    for (const live of liveHosts) {
      live.selectionChanged(shell, known);
      live.post({ t: "shell", shell });
    }
  });
}

/* ---- the host ---- */

export interface SandboxHostOptions {
  /** the inventory key: the listing id, or the origin a loader names */
  key: string;
  /** the id the module must export; known from the listing or the door */
  pluginId: string;
  css?: string | null;
  listing?: string;
  dataNodeDid?: string | null;
  capabilities?: readonly string[];
  declared?: UxDeclaredContributions;
  previewConsole?: (entry: PreviewConsoleEntry) => void;
  /** what the shell keeps its storage under; its id when absent */
  scope?: string;
}

/* storage as the shell keeps it, for the init message. The frame reads its
   mirror under its own plugin id, so what the shell keeps under another
   scope is handed over renamed to that id. */
function readStorage(pluginId: string, scope: string): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  const prefix = `gents.ux.${scope}.`;
  try {
    for (let i = 0; i < window.localStorage.length; i++) {
      const key = window.localStorage.key(i);
      if (!key?.startsWith(prefix)) continue;
      const raw = window.localStorage.getItem(key);
      if (raw === null) continue;
      try {
        out[`gents.ux.${pluginId}.${key.slice(prefix.length)}`] = JSON.parse(raw);
      } catch {
        /* not ours to repair */
      }
    }
  } catch {
    /* no storage: nothing mirrored */
  }
  return out;
}

function validateTrialTabRequest(raw: unknown): UxEvalOpenTrialTabRequest {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    throw new Error("eval trial tab descriptor must be an object");
  }
  const rec = raw as Record<string, unknown>;
  const reqStr = (field: string): string => {
    const value = rec[field];
    if (typeof value !== "string" || !value.trim()) {
      throw new Error(`eval trial tab ${field} must be a non-empty string`);
    }
    return value.trim();
  };
  const optStr = (field: string): string | undefined => {
    const value = rec[field];
    if (value === undefined || value === null) return undefined;
    if (typeof value !== "string") {
      throw new Error(`eval trial tab ${field} must be a string`);
    }
    const trimmed = value.trim();
    return trimmed || undefined;
  };
  const out: UxEvalOpenTrialTabRequest = {
    runId: reqStr("runId"),
    trialId: reqStr("trialId"),
  };
  const caseId = optStr("caseId");
  const definitionId = optStr("definitionId");
  const cellId = optStr("cellId");
  if (caseId !== undefined) out.caseId = caseId;
  if (definitionId !== undefined) out.definitionId = definitionId;
  if (cellId !== undefined) out.cellId = cellId;
  return out;
}

const EVAL_GESTURE_VERBS = new Set([
  "eval.launch",
  "eval.launchBatch",
  "eval.cancel",
  "eval.openTrialTab",
  "eval.openTrialTabs",
]);

export class SandboxHost {
  private transport: FrameTransport | null = null;
  private ctx: UxContext | null = null;
  private readonly disposersByHandle = new Map<string, () => void>();
  private readonly anchors = new Map<string, HTMLElement>();
  private readonly offEvents: Array<() => void> = [];
  private readonly watches = new Map<
    string,
    { node: string; cancelled: boolean; stop?: () => void }
  >();
  private readonly evalWatches = new Map<
    string,
    { node: string; cancelled: boolean; completed: boolean; stop?: () => void }
  >();
  private lastConsumedEvalGesture = 0;
  private evalMutationInFlight = false;
  private dataNodeAvailable: boolean | null = null;
  private loadedMeta: LoadedPlugin | null = null;
  private kinds: UxNotificationKind[] = [];
  private nextAuditId = 0;
  private pendingAudit?: {
    id: number;
    resolve: (value: unknown) => void;
    reject: (error: Error) => void;
  };
  private waiting: {
    loaded?: { resolve: (p: LoadedPlugin) => void; reject: (e: Error) => void };
    registered?: { resolve: () => void; reject: (e: Error) => void };
  } = {};

  constructor(
    private readonly source: string,
    readonly options: SandboxHostOptions,
  ) {}

  get live(): boolean {
    return this.transport !== null;
  }

  post(message: HostToFrame): void {
    this.transport?.post(message);
  }

  private closeWatch(id: string, reason?: string): void {
    const watch = this.watches.get(id);
    if (!watch) return;
    this.watches.delete(id);
    watch.cancelled = true;
    try {
      watch.stop?.();
    } catch (error) {
      console.error(
        `[ux-plugins] ${this.options.pluginId}: data watch cleanup failed`,
        error,
      );
    }
    this.post(
      reason ? { t: "data-watch-closed", id, reason } : { t: "data-watch-closed", id },
    );
  }

  private closeEvalWatch(id: string, reason?: string): void {
    const watch = this.evalWatches.get(id);
    if (!watch) return;
    this.evalWatches.delete(id);
    watch.cancelled = true;
    try {
      watch.stop?.();
    } catch (error) {
      console.error(
        `[ux-plugins] ${this.options.pluginId}: eval watch cleanup failed`,
        error,
      );
    }
    this.post(
      reason ? { t: "eval-watch-closed", id, reason } : { t: "eval-watch-closed", id },
    );
  }

  /** A fixed data source outlives a selection change. A temporarily empty
      selection also keeps watches on nodes the desktop still knows. */
  selectionChanged(
    shell: ShellSnapshot,
    knownNodes: readonly string[] | null = null,
  ): void {
    const node = (shell.selectedDeployment as { nodeDid?: string } | null)?.nodeDid;
    for (const [id, watch] of this.watches) {
      const gone =
        this.options.dataNodeDid === undefined && node
          ? watch.node !== node
          : knownNodes !== null && !knownNodes.includes(watch.node);
      if (gone) {
        this.closeWatch(
          id,
          this.options.dataNodeDid !== undefined
            ? "this app’s data node is unavailable"
            : undefined,
        );
      }
    }
    for (const [id, watch] of this.evalWatches) {
      const gone =
        this.options.dataNodeDid === undefined && node
          ? watch.node !== node
          : knownNodes !== null && !knownNodes.includes(watch.node);
      if (gone) {
        this.closeEvalWatch(
          id,
          this.options.dataNodeDid !== undefined
            ? "this app’s node is unavailable"
            : undefined,
        );
      }
    }
    if (typeof this.options.dataNodeDid === "string" && knownNodes !== null) {
      const available = knownNodes.includes(this.options.dataNodeDid);
      if (this.dataNodeAvailable === false && available) {
        this.post({
          t: "event",
          type: "data-node-available",
          payload: { nodeDid: this.options.dataNodeDid },
        });
      }
      this.dataNodeAvailable = available;
    }
  }

  /** build the frame and evaluate the module; the plugin's own meta */
  load(): Promise<LoadedPlugin> {
    if (this.transport) this.dispose();
    const host = uxHost();
    if (!host)
      return Promise.reject(new Error("the UX plugin host is not installed yet"));
    watchAppearance();
    watchShell();
    const transport = transportFactory(this.options.key);
    this.transport = transport;
    liveHosts.add(this);
    transport.onMessage((message) => this.receive(message));
    return new Promise<LoadedPlugin>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.waiting.loaded = undefined;
        this.dispose();
        reject(
          new Error(
            `the plugin's frame did not load within ${FRAME_LOAD_TIMEOUT_MS / 1000}s`,
          ),
        );
      }, FRAME_LOAD_TIMEOUT_MS);
      this.waiting.loaded = {
        resolve: (meta) => {
          clearTimeout(timer);
          if (meta.id !== this.options.pluginId) {
            this.dispose();
            reject(
              new Error(
                `${this.options.key} exports a plugin with id "${meta.id}"; its listing declares "${this.options.pluginId}"`,
              ),
            );
            return;
          }
          const declared = parseNotificationKinds(meta.notifications);
          if ("error" in declared) {
            this.dispose();
            reject(new Error(`${this.options.key}: ${declared.error}`));
            return;
          }
          this.kinds = declared.kinds;
          this.loadedMeta = meta;
          resolve(meta);
        },
        reject: (error) => {
          clearTimeout(timer);
          this.dispose();
          reject(error);
        },
      };
      transport.post({
        t: "init",
        source: this.source,
        css: this.options.css,
        storage: readStorage(
          this.options.pluginId,
          this.options.scope ?? this.options.pluginId,
        ),
        shell: snapshot(host),
        dataNodeDid: this.options.dataNodeDid,
        capabilities: this.options.capabilities
          ? [...this.options.capabilities]
          : undefined,
        appearance: currentAppearance(),
        captureConsole: !!this.options.previewConsole,
      });
    });
  }

  /** run register(ctx) in the frame; what it registers lands in `ctx` */
  async activate(ctx: UxContext): Promise<void> {
    if (!this.transport) await this.load();
    this.ctx = ctx;
    this.offEvents.push(
      onUxEvent("*", (event) =>
        this.post({ t: "event", type: event.type, payload: event.payload }),
      ),
    );
    await new Promise<void>((resolve, reject) => {
      this.waiting.registered = { resolve, reject };
      this.post({ t: "activate" });
    });
  }

  show(surface: string, props: Record<string, unknown>): void {
    this.post({ t: "show", surface, props });
  }

  hide(surface: string): void {
    this.post({ t: "hide", surface });
  }

  async captureAudit(surface: string): Promise<unknown> {
    if (!this.transport) throw new Error("the plugin's frame is not loaded");
    if (this.pendingAudit)
      throw new Error("the plugin's frame is already being audited");
    const id = ++this.nextAuditId;
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      return await new Promise((resolve, reject) => {
        this.pendingAudit = { id, resolve, reject };
        timer = setTimeout(
          () => reject(new Error("the plugin's frame did not return its audit")),
          FRAME_AUDIT_TIMEOUT_MS,
        );
        this.post({ t: "audit", id, surface });
      });
    } finally {
      clearTimeout(timer);
      this.takeAudit(id);
    }
  }

  private takeAudit(id: number) {
    const audit = this.pendingAudit;
    if (audit?.id !== id) return;
    this.pendingAudit = undefined;
    return audit;
  }

  /** where the frame draws: the viewport element showing `surface`, or none */
  attach(surface: string, anchor: HTMLElement | null): void {
    if (anchor) this.anchors.set(surface, anchor);
    else this.anchors.delete(surface);
    const element = this.transport?.element;
    if (element)
      placeFrame(this.options.key, element, [...this.anchors.values()][0] ?? null);
  }

  dispose(): void {
    for (const id of this.watches.keys()) this.closeWatch(id);
    for (const id of this.evalWatches.keys()) this.closeEvalWatch(id);
    for (const off of this.offEvents.splice(0)) off();
    for (const dispose of this.disposersByHandle.values()) {
      try {
        dispose();
      } catch {
        /* a disposer with a bug must not block the rest */
      }
    }
    this.disposersByHandle.clear();
    this.anchors.clear();
    const transport = this.transport;
    this.transport = null;
    this.ctx = null;
    this.loadedMeta = null;
    this.kinds = [];
    liveHosts.delete(this);
    if (transport?.element) placeFrame(this.options.key, null, null);
    transport?.destroy();
    const waiting = this.waiting;
    this.waiting = {};
    waiting.loaded?.reject(new Error("the plugin was unloaded"));
    waiting.registered?.reject(new Error("the plugin was unloaded"));
    const audit = this.pendingAudit;
    this.pendingAudit = undefined;
    audit?.reject(new Error("the plugin was unloaded"));
  }

  get meta(): LoadedPlugin | null {
    return this.loadedMeta;
  }

  /** the notification kinds the loaded module declared, as checked */
  get notificationKinds(): readonly UxNotificationKind[] {
    return this.kinds;
  }

  /* ---- messages from the frame ---- */

  private receive(message: FrameToHost): void {
    switch (message.t) {
      case "loaded": {
        const waiter = this.waiting.loaded;
        this.waiting.loaded = undefined;
        waiter?.resolve(message.plugin);
        return;
      }
      case "failed": {
        const waiter = this.waiting.loaded;
        this.waiting.loaded = undefined;
        waiter?.reject(new Error(message.error));
        return;
      }
      case "registered": {
        const waiter = this.waiting.registered;
        this.waiting.registered = undefined;
        if (message.ok) waiter?.resolve();
        else waiter?.reject(new Error(message.error));
        return;
      }
      case "preview-console":
        this.options.previewConsole?.(message.entry);
        return;
      case "audit-result": {
        const waiter = this.takeAudit(message.id);
        if (!waiter) return;
        if (message.ok) waiter.resolve(message.value);
        else waiter.reject(new Error(message.error));
        return;
      }
      case "register":
        this.registerAll(message.contributions);
        return;
      case "unregister":
        for (const handle of message.handles) {
          const dispose = this.disposersByHandle.get(handle);
          this.disposersByHandle.delete(handle);
          dispose?.();
        }
        return;
      case "call":
        void this.call(message.id, message.verb, message.args, message.gesture);
        return;
      case "render-error":
        console.error(
          `[ux-plugins] ${this.options.pluginId}: page ${message.surface} failed`,
          message.error,
        );
        return;
      case "log":
        console[message.level](
          `[ux-plugins] ${this.options.pluginId}: ${message.message}`,
        );
        return;
    }
  }

  /* a refused contribution (an undeclared area, a claimed directive name,
     a bad id) fails the plugin, as it did when register() threw in the
     shell: during the activation the round trip rejects; afterwards the
     row turns to error and the frame goes */
  private refuse(error: unknown): void {
    const waiter = this.waiting.registered;
    if (waiter) {
      this.waiting.registered = undefined;
      waiter.reject(error instanceof Error ? error : new Error(String(error)));
      return;
    }
    console.error(
      `[ux-plugins] ${this.options.pluginId}: refused after activation`,
      error,
    );
    patchUxPlugin(this.options.pluginId, {
      status: "error",
      error: error instanceof Error ? error.message : String(error),
    });
    unloadUxPlugin(this.options.pluginId);
  }

  private registerAll(contributions: WireContribution[]): void {
    const ctx = this.ctx;
    if (!ctx) return;
    for (const c of contributions) {
      try {
        const dispose = ctx.register(this.hostContribution(c));
        this.disposersByHandle.set(c.handle, dispose);
      } catch (error) {
        this.refuse(error);
        return;
      }
    }
  }

  /* a callback handle in shell-rendered data invokes the plugin's function
     in its frame; nothing of the plugin runs here */
  private invoke(handle: unknown, args: unknown[]): void {
    if (isCallbackHandle(handle))
      this.post({ t: "invoke", callback: handle.$cb, args });
  }

  private hostContribution(c: WireContribution): Parameters<UxContext["register"]>[0] {
    const base = {
      id: c.id,
      area: c.area,
      order: c.order,
      title: c.title,
      enabled: c.enabled,
    };
    const surface = `${this.options.pluginId}:${c.id}`;
    const data = (c.data ?? {}) as Record<string, unknown>;
    switch (c.area) {
      case PLUGIN_PAGE_AREA:
        return {
          ...base,
          render: () =>
            createElement(FrameViewport, {
              host: this,
              surface,
              props: {},
              fill: true,
            }),
        };
      case AGENT_SECTIONS_AREA:
        return {
          ...base,
          data: {
            group: data.group,
            label: data.label,
            icon: createElement(pluginIcon(data.icon), { className: "size-4" }),
            render: (props: AgentSectionProps) =>
              createElement(FrameViewport, {
                host: this,
                surface,
                props: props as unknown as Record<string, unknown>,
              }),
          },
        };
      case NAV_AREA: {
        const row = data as unknown as NavRowData;
        const to =
          typeof row.to === "object" && row.to !== null
            ? (row.to as Record<string, unknown>)
            : {};
        const item: NavItem = {
          id: typeof row.id === "string" ? row.id : c.id,
          label: typeof row.label === "string" ? row.label : c.id,
          icon: createElement(pluginIcon(row.icon), { className: "size-4" }),
          /* an agent section without a node means the selected node's;
             the row waits while there is none */
          to: (ctx) =>
            to.name === "agent" && typeof to.nodeDid !== "string"
              ? ctx.selectedNodeDid
                ? ({ ...to, nodeDid: ctx.selectedNodeDid } as Route)
                : null
              : (to as unknown as Route),
          active: (route) => routeMatches(to, route),
          placement: row.placement === "primary" ? "primary" : "footer",
          order: typeof row.order === "number" ? row.order : c.order,
        };
        return { ...base, data: item };
      }
      case SESSION_HEADER_ACTIONS_AREA: {
        const action = data as unknown as HeaderActionData;
        return {
          ...base,
          render: () =>
            createElement(HeaderActionButton, {
              label: String(action.label ?? c.id),
              title: action.title,
              icon: action.icon ?? null,
              onClick: () => this.invoke(action.onClick, []),
            }),
        };
      }
      case TRANSCRIPT_DIRECTIVE_AREA: {
        const chip = data as unknown as DirectiveChipData;
        return {
          ...base,
          data: {
            name: chip.name,
            render: (props: { attrs: Readonly<Record<string, string>> }) =>
              createElement(DirectiveChip, {
                label: String(chip.label ?? chip.name),
                icon: chip.icon ?? null,
                attrs: props.attrs,
                onClick: () => this.invoke(chip.onClick, [props.attrs]),
              }),
          },
        };
      }
      default:
        return { ...base, data: c.data };
    }
  }

  private consumeEvalFrameGesture(verb: string, gesture: number | undefined): void {
    const element = this.transport?.element;
    if (element) {
      if (this.anchors.size === 0 || document.activeElement !== element) {
        throw new Error(
          `ctx.${verb}: requires an active user gesture inside this page`,
        );
      }
      if (
        typeof gesture !== "number" ||
        !Number.isInteger(gesture) ||
        gesture <= this.lastConsumedEvalGesture
      ) {
        throw new Error(`ctx.${verb}: requires a fresh user gesture inside this page`);
      }
      this.lastConsumedEvalGesture = gesture;
    } else if (typeof gesture === "number") {
      if (!Number.isInteger(gesture) || gesture <= this.lastConsumedEvalGesture) {
        throw new Error(`ctx.${verb}: requires a fresh user gesture inside this page`);
      }
      this.lastConsumedEvalGesture = gesture;
    }
    if (this.evalMutationInFlight) {
      throw new Error(`ctx.${verb}: another eval action is already in progress`);
    }
  }

  private async call(
    id: number,
    verb: string,
    args: unknown[],
    gesture?: number,
  ): Promise<void> {
    const reply = (value: unknown) => this.post({ t: "reply", id, ok: true, value });
    const refuse = (error: unknown) =>
      this.post({
        t: "reply",
        id,
        ok: false,
        error: error instanceof Error ? error.message : String(error),
      });
    const ctx = this.ctx;
    if (!ctx) return refuse(new Error("the plugin is not active"));
    if (!isRpcVerb(verb)) return refuse(new Error(`unknown verb "${verb}"`));
    try {
      switch (verb) {
        case "send":
          await ctx.send(String(args[0]));
          return reply(undefined);
        case "notify":
          return reply(await ctx.notify(args[0] as Parameters<UxContext["notify"]>[0]));
        case "navigate":
          ctx.shell.navigate(args[0] as Parameters<UxContext["shell"]["navigate"]>[0]);
          return reply(undefined);
        case "toast": {
          const kind = String(args[0]);
          const text = String(args[1] ?? "");
          if (kind === "success") toast.success(text);
          else if (kind === "error") toast.error(text);
          else if (kind === "info") toast.info(text);
          else if (kind === "warning") toast.warning(text);
          else toast(text);
          return reply(undefined);
        }
        case "storage.set":
          ctx.storage.set(String(args[0]), args[1]);
          return reply(undefined);
        case "storage.remove":
          ctx.storage.remove(String(args[0]));
          return reply(undefined);
        case "os.openExternal":
          return reply(await ctx.os.openExternal(String(args[0])));
        case "os.revealPath":
          return reply(await ctx.os.revealPath(String(args[0])));
        case "os.pickDirectory":
          return reply(
            await ctx.os.pickDirectory(
              (args[0] ?? undefined) as Parameters<UxContext["os"]["pickDirectory"]>[0],
            ),
          );
        case "data.call":
          return reply(
            await ctx.data.call(
              String(args[0]),
              String(args[1]),
              (args[2] ?? {}) as Record<string, unknown>,
              args[3] === undefined ? undefined : String(args[3]),
            ),
          );
        case "data.surfaces":
          return reply(await ctx.data.surfaces());
        case "data.watch": {
          const watchId = args[0];
          if (
            typeof watchId !== "string" ||
            !watchId ||
            watchId.length > 128 ||
            this.watches.has(watchId)
          )
            throw new Error("invalid data watch id");
          const node = ctx.data.nodeDid;
          if (!node) throw new Error("this app’s data node is unavailable");
          const watch = {
            node,
            cancelled: false,
            stop: undefined as (() => void) | undefined,
          };
          this.watches.set(watchId, watch);
          try {
            const stop = await ctx.data.watch(
              String(args[1]),
              String(args[2]),
              (args[3] ?? {}) as Record<string, unknown>,
              (value) => {
                if (!watch.cancelled && this.watches.get(watchId) === watch) {
                  this.post({ t: "data-watch", id: watchId, value });
                  if (value.kind === "error") this.closeWatch(watchId);
                }
              },
            );
            if (watch.cancelled) {
              stop();
              throw new Error("data watch closed");
            } else watch.stop = stop;
          } catch (error) {
            this.closeWatch(watchId);
            throw error;
          }
          return reply(undefined);
        }
        case "data.unwatch":
          this.closeWatch(String(args[0]));
          return reply(undefined);
        default: {
          if (!verb.startsWith("eval.")) break;
          if (verb === "eval.unstreamRun") {
            this.closeEvalWatch(String(args[0]));
            return reply(undefined);
          }
          if (!ctx.eval) {
            throw new Error('this page does not declare the "eval" capability');
          }
          const needsGesture = EVAL_GESTURE_VERBS.has(verb);
          if (needsGesture) {
            this.consumeEvalFrameGesture(verb, gesture);
            this.evalMutationInFlight = true;
          }
          try {
            switch (verb) {
              case "eval.catalog":
                return reply(await ctx.eval.catalog());
              case "eval.caseDetail":
                return reply(
                  await ctx.eval.caseDetail(String(args[0]), String(args[1])),
                );
              case "eval.launch":
                return reply(
                  await ctx.eval.launch(
                    args[0] as Parameters<NonNullable<UxContext["eval"]>["launch"]>[0],
                  ),
                );
              case "eval.launchBatch":
                return reply(
                  await ctx.eval.launchBatch(
                    args[0] as Parameters<
                      NonNullable<UxContext["eval"]>["launchBatch"]
                    >[0],
                  ),
                );
              case "eval.cancel":
                return reply(await ctx.eval.cancel(String(args[0])));
              case "eval.listRuns":
                return reply(await ctx.eval.listRuns());
              case "eval.runDetail":
                return reply(await ctx.eval.runDetail(String(args[0])));
              case "eval.streamRun": {
                const watchId = args[0];
                if (
                  typeof watchId !== "string" ||
                  !watchId ||
                  watchId.length > 128 ||
                  this.evalWatches.has(watchId)
                ) {
                  throw new Error("invalid eval watch id");
                }
                const node = ctx.eval.nodeDid;
                if (!node) throw new Error("no node is selected for eval operations");
                const watch = {
                  node,
                  cancelled: false,
                  completed: false,
                  stop: undefined as (() => void) | undefined,
                };
                this.evalWatches.set(watchId, watch);
                try {
                  const stop = await ctx.eval.streamRun(String(args[1]), (event) => {
                    if (
                      !watch.cancelled &&
                      !watch.completed &&
                      this.evalWatches.get(watchId) === watch
                    ) {
                      this.post({ t: "eval-watch", id: watchId, value: event });
                      if (event.kind === "complete" || event.kind === "error") {
                        watch.completed = true;
                        this.evalWatches.delete(watchId);
                        try {
                          watch.stop?.();
                        } catch (error) {
                          console.error(
                            `[ux-plugins] ${this.options.pluginId}: eval watch cleanup failed`,
                            error,
                          );
                        }
                        this.post({ t: "eval-watch-closed", id: watchId });
                      }
                    }
                  });
                  if (watch.completed) {
                    stop();
                    return reply(undefined);
                  }
                  if (watch.cancelled) {
                    stop();
                    throw new Error("eval watch closed");
                  }
                  watch.stop = stop;
                } catch (error) {
                  this.closeEvalWatch(watchId);
                  throw error;
                }
                return reply(undefined);
              }
              case "eval.trialDetail":
                return reply(
                  await ctx.eval.trialDetail(String(args[0]), String(args[1])),
                );
              case "eval.openTrialTab":
                await ctx.eval.openTrialTab(validateTrialTabRequest(args[0]));
                return reply(undefined);
              case "eval.openTrialTabs": {
                if (!Array.isArray(args[0])) {
                  throw new Error("eval.openTrialTabs expects an array of trials");
                }
                const validated = args[0].map((item) => validateTrialTabRequest(item));
                return reply(await ctx.eval.openTrialTabs(validated));
              }
            }
          } finally {
            if (needsGesture) this.evalMutationInFlight = false;
          }
        }
      }
    } catch (error) {
      refuse(error);
    }
  }
}
