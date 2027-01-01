/* The authoring contract, as a plugin sees it from inside its frame. A
   plugin is a module that default-exports a GentsUxPlugin and reaches the
   app only through the UxContext handed to `register`; every verb here is
   scoped to the plugin by the port the frame was built on, so what this
   interface lists is the plugin's whole reach. Shell-rendered contributions
   (a nav row, a header action, a directive chip) are data the shell draws;
   a page or a section is a render function that draws inside the frame. */
import type { ReactNode } from "react";
import type {
  EvalBatchLaunchReceipt,
  EvalCancelReceipt,
  EvalCaseDetailResponse,
  EvalCatalogResponse,
  EvalLaunchCellRequest,
  EvalLaunchReceipt,
  EvalLaunchScope,
  EvalRunDetailResponse,
  EvalRunWatchEvent,
  EvalRunsListResponse,
  EvalSplitParam,
  EvalTrialDetailResponse,
} from "@source-inc/gents-desktop-client";
import type { Route } from "@/ui/lib/router";
import type { Contribution } from "@/ui/contrib/types";

/** a contribution as an author writes it: provenance and id scoping are the
    host's job, so those fields are off limits. `render` draws in the frame
    (`plugin.pages`, and `agent.sections` through its data); the other
    areas take data only. */
export type UxContribution = Omit<Contribution, "source" | "id" | "render" | "when"> & {
  id: string;
  render?: (props: Record<string, unknown>) => ReactNode;
};

/** namespaced JSON persistence under `gents.ux.<id>.*`, mirrored from the
    shell: reads are synchronous against the mirror, writes cross the port */
export interface UxStorage {
  get<T>(key: string, fallback: T): T;
  set(key: string, value: unknown): void;
  remove(key: string): void;
}

/** the OS door: every member resolves instead of throwing when the
    capability is absent, so a caller branches on the result */
export interface UxOs {
  /** resolves false outside a click or a key press in the page */
  openExternal: (url: string) => Promise<boolean>;
  revealPath: (path: string) => Promise<boolean>;
  pickDirectory: (options?: {
    title?: string;
    defaultPath?: string | null;
  }) => Promise<string | null>;
}

/** a deployment as the shell lists it; the fields a plugin may rely on */
export interface UxDeployment {
  nodeDid: string;
  label?: string;
  [key: string]: unknown;
}

/** what a plugin reads of the app (a snapshot the shell keeps current) and
    the two verbs it may call on it */
export interface UxShell {
  route: () => Route;
  navigate: (route: Route) => void;
  deployments: () => readonly UxDeployment[];
  selectedDeployment: () => UxDeployment | null;
  selectedSessionId: () => string | null;
  /** posts `content` as the user's next turn in the selected session, in
   *  the user's name; rejects without a selected session or outside a user
   *  gesture (a click or a key press in the page) */
  send: (content: string) => Promise<void>;
}

/** one call's answer from a data surface: a query's rows, or a create's, upsert's, update's, or delete's receipt */
export interface UxDataCallResult {
  kind: "query" | "create" | "upsert" | "update" | "delete";
  output: unknown;
}

export type UxDataWatchEvent =
  | { kind: "snapshot"; value: UxDataCallResult }
  | { kind: "reconnecting"; delay_ms: number }
  | { kind: "error"; message: string };

/** one tool of a surface, as the node declares it */
export interface UxDataToolDecl {
  kind: "query" | "create" | "upsert" | "update" | "delete";
  tool_name: string;
  collection: string;
  description?: string;
  fields?: unknown;
  filter_fields?: unknown;
  [key: string]: unknown;
}

export interface UxDataSurfaceDecl {
  surface: string;
  enabled: boolean;
  tools: UxDataToolDecl[];
}

/** the data door: the surfaces the plugin declares, on its data node,
    as the node's own query/create declarations bound them.
    The shell fills the plugin and the node; the plugin names a surface, a
    tool and the tool's arguments. */
export interface UxData {
  /** The node this app's data calls reach. */
  readonly nodeDid?: string | null;
  /** The host can reject calls when the data node has changed. */
  readonly supportsExpectedNode?: boolean;
  /** run one declared tool: `args` are the tool's own (`fields`, `limit`,
      filter values, `field_page` for a long string; a create's or an upsert's
      field values) */
  call: (
    surface: string,
    tool: string,
    args?: Record<string, unknown>,
    expectedNodeDid?: string,
  ) => Promise<UxDataCallResult>;
  /** the declarations behind the plugin's surfaces, for typing a page */
  surfaces: () => Promise<UxDataSurfaceDecl[]>;
  /** Observe a declared query until the returned disposer is called. */
  watch: (
    surface: string,
    tool: string,
    args: Record<string, unknown>,
    listener: (event: UxDataWatchEvent) => void,
  ) => Promise<() => void>;
}

/** one kind of notification a plugin may raise, as its module declares it:
    the person turns each kind on in Settings, Notifications, and none is on
    until they do */
export interface UxNotificationKind {
  /** `[a-z][a-z0-9-]{0,31}`, stable: the person's switch is kept under it */
  kind: string;
  /** what the switch says, up to 60 characters */
  label: string;
  /** a sentence under the switch, up to 160 characters */
  description?: string;
}

/** a notification a plugin asks for: one of its declared kinds, a title of
    up to 80 characters and an optional body of up to 160. `target` is a
    place within the plugin's own page (`items/42`) that a click opens; the
    page itself when absent. Nothing else can be a target. */
export interface UxNotifyRequest {
  kind: string;
  title: string;
  body?: string;
  target?: string;
}

export type UxNotifyOutcome =
  | { status: "sent"; via: "system" | "app" }
  | { status: "blocked" };

/** Request to launch a single eval run on the active connected node. */
export interface UxEvalLaunchInput {
  run_id?: string | null;
  definition_id: string;
  split: EvalSplitParam;
  case_ids?: string[] | null;
  cells: EvalLaunchCellRequest[];
  scope?: EvalLaunchScope;
  trials_per_case?: number;
  concurrency?: number;
  seed_base?: number;
}

/** Request to launch a multi-suite eval batch on the active connected node. */
export interface UxEvalLaunchBatchInput {
  batch_id: string;
  runs: UxEvalLaunchInput[];
}

/** Descriptor for opening a trial in a native Desktop tab backed by Session View. */
export interface UxEvalOpenTrialTabRequest {
  runId: string;
  trialId: string;
  caseId?: string;
  definitionId?: string;
  cellId?: string;
}

/** Capability-gated eval port (`Page.capabilities: ["eval"]`) targeting the
    active connected node. Absent on pages that do not declare `"eval"`. */
export interface UxEval {
  /** The node this page's eval calls target. */
  readonly nodeDid: string | null;
  catalog: () => Promise<EvalCatalogResponse>;
  caseDetail: (definitionId: string, caseId: string) => Promise<EvalCaseDetailResponse>;
  /** Requires an explicit user gesture; prompts natively when targeting node_oauth. */
  launch: (request: UxEvalLaunchInput) => Promise<EvalLaunchReceipt>;
  /** Requires an explicit user gesture; prompts natively when targeting node_oauth. */
  launchBatch: (request: UxEvalLaunchBatchInput) => Promise<EvalBatchLaunchReceipt>;
  /** Requires an explicit user gesture. */
  cancel: (runId: string) => Promise<EvalCancelReceipt>;
  listRuns: () => Promise<EvalRunsListResponse>;
  runDetail: (runId: string) => Promise<EvalRunDetailResponse>;
  /** Subscribe to live SSE snapshots for `runId`; returns a disposer. */
  streamRun: (
    runId: string,
    listener: (event: EvalRunWatchEvent) => void,
  ) => Promise<() => void>;
  trialDetail: (runId: string, trialId: string) => Promise<EvalTrialDetailResponse>;
  /** Open one trial in a native Desktop tab backed by Session View (requires a user gesture). */
  openTrialTab: (trial: UxEvalOpenTrialTabRequest) => Promise<void>;
  /** Fan out trials into native Desktop tabs (requires a user gesture; capped at 8 total open tabs). */
  openTrialTabs: (trials: UxEvalOpenTrialTabRequest[]) => Promise<{ opened: number }>;
}

export interface UxContext {
  /** the resolved source tag, `'plugin:<id>'` */
  readonly source: string;
  readonly pluginId: string;
  register: (c: UxContribution) => () => void;
  registerMany: (cs: UxContribution[]) => () => void;
  /** a cleanup that is not a contribution (a store subscription) */
  onDispose: (fn: () => void) => void;
  /** the desktop update stream by type (`client-updated`); `'*'` for everything */
  onEvent: (
    type: string,
    listener: (event: { type: string; payload: unknown }) => void,
  ) => () => void;
  setTimeout: (fn: () => void, ms: number) => () => void;
  setInterval: (fn: () => void, ms: number) => () => void;
  addEventListener: (
    target: EventTarget,
    type: string,
    listener: EventListenerOrEventListenerObject,
    options?: AddEventListenerOptions | boolean,
  ) => () => void;
  /** see UxShell.send */
  send: (content: string) => Promise<void>;

  notify: (request: UxNotifyRequest) => Promise<UxNotifyOutcome>;
  shell: UxShell;
  storage: UxStorage;
  os: UxOs;
  data: UxData;
  /** Present only when the Page declares `"eval"` in `capabilities` and is enabled. */
  eval?: UxEval;
}

export interface GentsUxPlugin {
  /** stable slug; the `plugin:<id>` source and the id namespace */
  id: string;
  name?: string;
  description?: string;
  /** registers on load when the user has not chosen; false ships opt-in */
  defaultEnabled?: boolean;
  /** the kinds of notification `ctx.notify` may raise */
  notifications?: UxNotificationKind[];
  register: (ctx: UxContext) => void | Promise<void>;
}

/** a plugin id: a snake_case name, the rule a pack and a dev folder follow
    (`is_valid_pack_name` in Rust). It prefixes storage keys, contribution
    ids and routes, so no `.`, `:`, `/` or whitespace. */
export const UX_PLUGIN_ID_RE = /^[a-z][a-z0-9_]{0,63}$/;

export function isValidUxPluginId(id: unknown): id is string {
  return typeof id === "string" && UX_PLUGIN_ID_RE.test(id);
}

/** what every loader checks before trusting a module's default export */
export function isGentsUxPlugin(value: unknown): value is GentsUxPlugin {
  return (
    typeof value === "object" &&
    value !== null &&
    isValidUxPluginId((value as { id?: unknown }).id) &&
    typeof (value as { register?: unknown }).register === "function"
  );
}
