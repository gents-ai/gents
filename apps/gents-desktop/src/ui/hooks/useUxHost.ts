/* The app's one wiring point for UX plugins. Installs the UxHost (what a
   plugin may read and call), opens every door, and feeds the update
   stream into the plugin tap. Reads go straight to the app's stores
   (`getState()`), so a plugin always sees the live snapshot and nothing
   here re-renders; the route is kept current through a ref. Called from
   App's reactions leaf. */
import { useEffect, useRef, type ReactNode } from "react";
import { useQuestion, type Ask } from "@/ui/components/useQuestion";
import type { DesktopApp, DesktopBridge } from "@/hooks/desktopApp";
import { nodeOf } from "@/hooks/fleetStore";
import { fleetNodes } from "@/ui/lib/scope";
import { href, navigate, useRoute, type Route } from "@/ui/lib/router";
import {
  confirmEvalOAuthLaunch,
  inNativeShell,
  navigateMainWindow,
  onWindowFocused,
  pickDirectory,
  revealInFolder,
} from "@/lib/nativeShell";
import { openEvalTrialTab, openEvalTrialTabs } from "@/ui/screens/eval/evalTrialTabs";
import { supportsLocalManagedServer } from "@/lib/shellPlatform";
import { errorText } from "@/lib/errorText";
import { toast } from "sonner";
import { discoverBundledUxPlugins } from "@/ui/contrib/bundled";
import { emitClientUpdated } from "@/ui/contrib/events";
import { installUxHost, type UxHost } from "@/ui/contrib/plugin";
import { createPluginNotifier, pluginNotifyDefaults } from "@/ui/lib/notify/plugins";
import { followOtherWindowsDecisions } from "@/ui/contrib/plugins-store";
import {
  configureUxDoors,
  followOtherWindowsPackChanges,
  followSelectedUxNode,
  rescanRuntimeUxPluginsSoon,
  scanRuntimeUxPlugins,
} from "@/ui/contrib/runtime-door";
import type {
  DesktopClientUpdatedEvent,
  EvalCatalogDefinitionSummary,
  EvalLaunchRequest,
  EvalProfileOption,
} from "@source-inc/gents-desktop-client";
import type { UxEvalLaunchInput } from "@/ui/sandbox/contract";

/* the gate on ctx.send and os.openExternal: a plugin posts a turn in the
   user's name, or carries data out of the app in a URL, so either must
   follow the user's own gesture (a click or a key press), never a timer,
   an effect or a directive's mount; otherwise the model could prompt itself
   through a plugin it addressed, or a shared pack send data out unasked */
function withinUserGesture(): boolean {
  const activation = (
    navigator as Navigator & { userActivation?: { isActive: boolean } }
  ).userActivation;
  return activation?.isActive === true;
}

/* route changes arrive through useUxHost's effect; stores notify on their own */
const routeListeners = new Set<() => void>();
function notifyRouteChanged() {
  routeListeners.forEach((listener) => listener());
}

/* one per window, so a plugin's rate holds across the host's rebuilds */
let pluginNotifier: ReturnType<typeof createPluginNotifier> | null = null;

/* A plugin's own window shows its page and nothing else: a place within
   that page is gone to there, and any other opens in the main window, which
   comes forward over whatever the person is using, so only from their own
   gesture (ClientShell.Security.pageWindowNavigate). */
function navigateFromPage(page: string): (to: Route) => void {
  return (to) => {
    if (to.name === "plugin" && to.pluginId === page) return navigate(to);
    if (!withinUserGesture()) {
      throw new Error(
        "ctx.shell.navigate: a place outside this page opens in the main window, only from a user gesture (a click or a key press)",
      );
    }
    void Promise.resolve()
      .then(() => navigateMainWindow(href(to)))
      .catch((error) =>
        toast.error(`Couldn't open that in the main window: ${errorText(error)}`),
      );
  };
}

const MAX_PLANNED_SLOTS_PER_RUN = 1024;
const MAX_PLANNED_SLOTS_PER_BATCH = 4096;
const MAX_EVAL_BATCH_RUNS = 32;

function requirePositiveInt(field: string, value: unknown, fallback: number): number {
  if (value === undefined) return fallback;
  if (typeof value !== "number" || !Number.isInteger(value) || value < 1) {
    throw new Error(`${field} must be a positive integer`);
  }
  return value;
}

function estimateCaseCount(
  run: UxEvalLaunchInput,
  definition: EvalCatalogDefinitionSummary | undefined,
): number | null {
  if (Array.isArray(run.case_ids) && run.case_ids.length > 0) {
    return new Set(run.case_ids).size;
  }
  if (!definition) return null;
  if (run.split === "held_out") {
    return definition.held_out_case_count;
  }
  const match = definition.splits.find((s) => s.split === run.split);
  return match ? match.count : definition.case_count;
}

function uniqueOAuthProfiles(
  profileIds: readonly string[],
  profileMap: ReadonlyMap<string, EvalProfileOption>,
) {
  const seen = new Set<string>();
  const out: Array<{
    profileId: string;
    displayName?: string | null;
    providerKind?: string | null;
    modelName: string;
    authKind?: string | null;
    oauthAccountsReady: number;
  }> = [];
  for (const profileId of profileIds) {
    if (seen.has(profileId)) continue;
    seen.add(profileId);
    const profile = profileMap.get(profileId);
    if (profile?.uses_node_oauth) {
      out.push({
        profileId: profile.profile_id,
        displayName: profile.display_name,
        providerKind: profile.provider_kind,
        modelName: profile.model_name,
        authKind: profile.auth_kind,
        oauthAccountsReady: profile.oauth_accounts_ready,
      });
    }
  }
  return out;
}

/** `page`: the plugin whose page fills this window, in a window of its own */
export function buildUxHost(
  app: DesktopApp,
  route: () => Route,
  page?: string,
  /** asks the person; a host given no way to ask takes that as a no */
  ask: Ask = async () => false,
): UxHost {
  let confirmingMessage = false;
  let confirmingEvalOAuth = false;
  const activeEvalMutations = new Set<string>();
  const selection = () => app.stores.selection.getState();
  const fleet = () => app.stores.fleet.getState();
  /* the selected node, or the first while nothing is selected: the same
     rule useSelectedNode applies */
  const selectedNode = () =>
    nodeOf(fleet(), selection().nodeDid) ?? fleetNodes(fleet())[0] ?? null;
  const knownNodes = () =>
    app.stores.client
      .getState()
      .snapshot?.bootstrap.savedRuntimes.map((runtime) => runtime.nodeDid) ?? null;

  const withEvalGesture = async <T>(
    verb: string,
    listing: string,
    run: () => Promise<T>,
  ): Promise<T> => {
    if (!withinUserGesture()) {
      throw new Error(
        `ctx.eval.${verb}: only from a user gesture (a click or a key press)`,
      );
    }
    if (activeEvalMutations.has(listing)) {
      throw new Error(`ctx.eval.${verb}: another eval action is already in progress`);
    }
    activeEvalMutations.add(listing);
    try {
      return await run();
    } finally {
      activeEvalMutations.delete(listing);
    }
  };

  const prepareAndConfirmEvalRuns = async (
    verb: "launch" | "launchBatch",
    listing: string,
    nodeDid: string,
    inputs: readonly UxEvalLaunchInput[],
  ): Promise<{ runs: EvalLaunchRequest[]; confirmedOauth: boolean }> => {
    if (inputs.length === 0 || inputs.length > MAX_EVAL_BATCH_RUNS) {
      throw new Error(
        `ctx.eval.${verb}: must specify between 1 and ${MAX_EVAL_BATCH_RUNS} runs`,
      );
    }
    const validated = inputs.map((run, idx) => {
      if (!run || typeof run !== "object") {
        throw new Error(`ctx.eval.${verb}: run[${idx}] must be an object`);
      }
      if (typeof run.definition_id !== "string" || !run.definition_id.trim()) {
        throw new Error(`ctx.eval.${verb}: definition_id must be a non-empty string`);
      }
      if (!Array.isArray(run.cells) || run.cells.length === 0) {
        throw new Error(`ctx.eval.${verb}: cells must be a non-empty array`);
      }
      const trialsPerCase = requirePositiveInt(
        `ctx.eval.${verb}: trials_per_case`,
        run.trials_per_case,
        1,
      );
      const concurrency = requirePositiveInt(
        `ctx.eval.${verb}: concurrency`,
        run.concurrency,
        1,
      );
      return { run, trialsPerCase, concurrency };
    });

    const catalog = await app.actions.evalCatalog({
      nodeDid,
      pageContext: { ux: listing, userGesture: true, confirmedOauth: false },
    });
    const profileMap = new Map<string, EvalProfileOption>(
      catalog.profiles.map((p) => [p.profile_id, p]),
    );
    const defMap = new Map<string, EvalCatalogDefinitionSummary>(
      catalog.definitions.map((d) => [d.definition_id, d]),
    );

    let totalPlannedSlots: number | null = 0;
    const runSummaries = validated.map(({ run, trialsPerCase, concurrency }) => {
      const caseCount = estimateCaseCount(run, defMap.get(run.definition_id));
      const plannedSlots =
        caseCount !== null ? caseCount * run.cells.length * trialsPerCase : null;
      if (plannedSlots !== null && plannedSlots > MAX_PLANNED_SLOTS_PER_RUN) {
        throw new Error(
          `ctx.eval.${verb}: planned trial slots (${plannedSlots}) exceed limit (${MAX_PLANNED_SLOTS_PER_RUN})`,
        );
      }
      if (plannedSlots === null) totalPlannedSlots = null;
      else if (totalPlannedSlots !== null) totalPlannedSlots += plannedSlots;
      return {
        definitionId: run.definition_id,
        split: run.split,
        caseCount,
        cellCount: run.cells.length,
        trialsPerCase,
        concurrency,
        plannedSlots,
      };
    });
    if (totalPlannedSlots !== null && totalPlannedSlots > MAX_PLANNED_SLOTS_PER_BATCH) {
      throw new Error(
        `ctx.eval.${verb}: total planned trial slots (${totalPlannedSlots}) exceed batch limit (${MAX_PLANNED_SLOTS_PER_BATCH})`,
      );
    }

    const oauthProfiles = uniqueOAuthProfiles(
      validated.flatMap(({ run }) => run.cells.map((c) => c.inference_profile_id)),
      profileMap,
    );
    let confirmedOauth = false;
    if (oauthProfiles.length > 0) {
      if (confirmingEvalOAuth) {
        throw new Error(
          `ctx.eval.${verb}: an OAuth launch is already awaiting confirmation`,
        );
      }
      confirmingEvalOAuth = true;
      try {
        const node = nodeOf(fleet(), nodeDid);
        const nodeLabel = node?.node.displayName ?? node?.label ?? nodeDid;
        const approved = await confirmEvalOAuthLaunch({
          pageListing: listing,
          nodeLabel,
          nodeDid,
          profiles: oauthProfiles,
          runs: runSummaries,
          totalPlannedSlots,
        });
        if (!approved) {
          throw new Error(`ctx.eval.${verb}: OAuth launch was not confirmed`);
        }
        confirmedOauth = true;
      } finally {
        confirmingEvalOAuth = false;
      }
    }

    const runs: EvalLaunchRequest[] = validated.map(
      ({ run, trialsPerCase, concurrency }) => {
        const runUsesOAuth = run.cells.some(
          (cell) => profileMap.get(cell.inference_profile_id)?.uses_node_oauth === true,
        );
        return {
          node_did: nodeDid,
          run_id: run.run_id ?? null,
          definition_id: run.definition_id,
          split: run.split,
          case_ids: run.case_ids ?? null,
          cells: run.cells,
          scope: run.scope ?? "auto",
          trials_per_case: trialsPerCase,
          concurrency,
          seed_base: run.seed_base ?? 0,
          allow_node_oauth: confirmedOauth && runUsesOAuth,
          allow_host_bash: false,
        };
      },
    );
    return { runs, confirmedOauth };
  };
  return {
    shell: {
      route,
      navigate: page === undefined ? navigate : navigateFromPage(page),
      deployments: () => fleetNodes(fleet()),
      selectedDeployment: selectedNode,
      selectedSessionId: () => selection().sessionId,
      knownNodes,
      send: async (content, caller) => {
        const target = selection();
        if (target.sessionId === null) {
          throw new Error("ctx.send: no session is selected");
        }
        if (!withinUserGesture()) {
          throw new Error(
            "ctx.send: only from a user gesture (a click or a key press)",
          );
        }
        if (confirmingMessage)
          throw new Error("ctx.send: a message is already awaiting confirmation");
        confirmingMessage = true;
        try {
          const sure = await ask({
            title: "Send this message?",
            description: `${caller.name} wants to send this to the selected chat, as you:`,
            pageText: content,
            yes: "Send message",
            no: "Don't send",
          });
          if (!sure) {
            throw new Error("ctx.send: message was not confirmed");
          }
          const current = selection();
          if (
            current.nodeDid !== target.nodeDid ||
            current.sessionId !== target.sessionId ||
            current.agentDid !== target.agentDid
          ) {
            throw new Error(
              "ctx.send: the selected chat changed; request the message again",
            );
          }
          await app.actions.sendMessage(content, target.agentDid);
        } finally {
          confirmingMessage = false;
        }
      },
    },
    data: {
      call: (listing, nodeDid, surface, tool, args) =>
        app.actions.callUxData({ ux: listing, nodeDid, surface, tool, args }),
      watch: (listing, nodeDid, surface, tool, args, listener) =>
        app.actions.watchUxData(
          { ux: listing, nodeDid, surface, tool, args },
          listener,
        ),
      surfaces: (listing, nodeDid) =>
        app.actions
          .listUxDataSurfaces({ ux: listing, nodeDid })
          .then((r) => r.surfaces),
    },
    eval: {
      catalog: (listing, nodeDid) =>
        app.actions.evalCatalog({
          nodeDid,
          pageContext: { ux: listing, userGesture: false, confirmedOauth: false },
        }),
      caseDetail: (listing, nodeDid, definitionId, caseId) =>
        app.actions.evalCaseDetail({
          nodeDid,
          definitionId,
          caseId,
          pageContext: { ux: listing, userGesture: false, confirmedOauth: false },
        }),
      launch: (listing, nodeDid, request) =>
        withEvalGesture("launch", listing, async () => {
          const { runs, confirmedOauth } = await prepareAndConfirmEvalRuns(
            "launch",
            listing,
            nodeDid,
            [request],
          );
          return app.actions.evalLaunch({
            nodeDid,
            payload: runs[0]!,
            pageContext: { ux: listing, userGesture: true, confirmedOauth },
          });
        }),
      launchBatch: (listing, nodeDid, request) =>
        withEvalGesture("launchBatch", listing, async () => {
          if (!request || !Array.isArray(request.runs)) {
            throw new Error("ctx.eval.launchBatch: runs must be an array");
          }
          const { runs, confirmedOauth } = await prepareAndConfirmEvalRuns(
            "launchBatch",
            listing,
            nodeDid,
            request.runs,
          );
          return app.actions.evalLaunchBatch({
            nodeDid,
            payload: { batch_id: request.batch_id, runs },
            pageContext: { ux: listing, userGesture: true, confirmedOauth },
          });
        }),
      cancel: (listing, nodeDid, runId) =>
        withEvalGesture("cancel", listing, () =>
          app.actions.evalCancel({
            nodeDid,
            runId,
            pageContext: { ux: listing, userGesture: true, confirmedOauth: false },
          }),
        ),
      listRuns: (listing, nodeDid) =>
        app.actions.evalListRuns({
          nodeDid,
          pageContext: { ux: listing, userGesture: false, confirmedOauth: false },
        }),
      runDetail: (listing, nodeDid, runId) =>
        app.actions.evalRunDetail({
          nodeDid,
          runId,
          pageContext: { ux: listing, userGesture: false, confirmedOauth: false },
        }),
      streamRun: (listing, nodeDid, runId, listener) =>
        app.actions.watchEvalRun(
          {
            nodeDid,
            runId,
            pageContext: { ux: listing, userGesture: false, confirmedOauth: false },
          },
          listener,
        ),
      trialDetail: (listing, nodeDid, runId, trialId) =>
        app.actions.evalTrialDetail({
          nodeDid,
          runId,
          trialId,
          pageContext: { ux: listing, userGesture: false, confirmedOauth: false },
        }),
      openTrialTab: (listing, nodeDid, trial) =>
        withEvalGesture("openTrialTab", listing, async () => {
          if (page !== undefined) {
            throw new Error(
              "ctx.eval.openTrialTab is only available in the main Desktop window",
            );
          }
          await app.actions.evalCatalog({
            nodeDid,
            pageContext: { ux: listing, userGesture: true, confirmedOauth: false },
          });
          openEvalTrialTab(nodeDid, trial, app);
        }),
      openTrialTabs: (listing, nodeDid, trials) =>
        withEvalGesture("openTrialTabs", listing, async () => {
          if (page !== undefined) {
            throw new Error(
              "ctx.eval.openTrialTabs is only available in the main Desktop window",
            );
          }
          await app.actions.evalCatalog({
            nodeDid,
            pageContext: { ux: listing, userGesture: true, confirmedOauth: false },
          });
          const opened = openEvalTrialTabs(nodeDid, trials, app);
          return { opened: opened.length };
        }),
    },
    onShellChange: (listener) => {
      /* the fleet is published before the saved runtimes, so a node's
         removal can empty the fleet while it is still listed as kept: the
         shell changes again once the kept nodes do */
      let known = knownNodes()?.join("\n") ?? null;
      const offs = [
        app.stores.selection.subscribe(listener),
        app.stores.fleet.subscribe(listener),
        app.stores.client.subscribe(() => {
          const next = knownNodes()?.join("\n") ?? null;
          if (next === known) return;
          known = next;
          listener();
        }),
      ];
      routeListeners.add(listener);
      return () => {
        offs.forEach((off) => off());
        routeListeners.delete(listener);
      };
    },
    os: {
      openExternal: async (url) => {
        if (!withinUserGesture()) return false;
        try {
          await app.actions.openExternalUrl(url);
          return true;
        } catch {
          return false;
        }
      },
      revealPath: async (path) => {
        try {
          await revealInFolder(path);
          return true;
        } catch {
          return false;
        }
      },
      pickDirectory: (options) => pickDirectory(options ?? {}).catch(() => null),
    },
    notify: (caller, request) =>
      (pluginNotifier ??= createPluginNotifier(
        pluginNotifyDefaults(() => selection().nodeDid),
      ))(caller, request),
  };
}

let opened = false;
let following: Array<() => void> = [];

/* idempotent: the doors open once per webview, however often the shell
   re-renders or HMR re-evaluates the caller. `page`: the plugin whose page
   this window is, the only one it runs. */
export function openUxDoors(app: DesktopApp, page?: string): void {
  if (opened) return;
  opened = true;
  /* page documents are read from the selected node, by the same rule the
     plugin host's selectedDeployment applies */
  const nodeDid = () => {
    const fleet = app.stores.fleet.getState();
    const selected =
      nodeOf(fleet, app.stores.selection.getState().nodeDid) ?? fleetNodes(fleet)[0];
    return selected?.nodeDid ?? null;
  };
  configureUxDoors({
    list: (node) => app.actions.listUxPlugins(node),
    source: (id, node) => app.actions.readUxPluginSource(id, node),
    node: nodeDid,
    only: page,
  });
  discoverBundledUxPlugins(page);
  void scanRuntimeUxPlugins();
  /* another node's pages replace this one's when the selection moves */
  const followNode = () => void followSelectedUxNode().catch(() => undefined);
  following = [
    followOtherWindowsDecisions(),
    followOtherWindowsPackChanges(),
    app.stores.selection.subscribe(followNode),
    app.stores.fleet.subscribe(followNode),
  ];
}

const showsPages = (route: Route): boolean =>
  route.name === "plugin" || route.name === "packs";

/** `page`: the plugin whose page fills this window, in a window of its own.
    Returns the dialog a page's request is confirmed in, for the window to
    show. */
export function useUxHost(
  app: DesktopApp,
  listenToUpdates: DesktopBridge["listenToUpdates"],
  page?: string,
): ReactNode {
  const [ask, question] = useQuestion();
  const route = useRoute();
  const routeRef = useRef(route);
  routeRef.current = route;
  useEffect(() => {
    notifyRouteChanged();
    if (showsPages(route)) rescanRuntimeUxPluginsSoon();
  }, [route]);
  useEffect(() => {
    installUxHost(buildUxHost(app, () => routeRef.current, page, ask));
    openUxDoors(app, page);
  }, [app, page, ask]);
  /* A pack reinstalled from the CLI changes nothing this window hears of;
     coming back to the window is when its user expects the new pages. Only a
     shell with a local home has packs to reinstall, so mobile adds no bridge
     call per foreground. */
  useEffect(() => {
    if (!inNativeShell() || !supportsLocalManagedServer()) return;
    return onWindowFocused(rescanRuntimeUxPluginsSoon);
  }, []);
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    void Promise.resolve(
      listenToUpdates((event: DesktopClientUpdatedEvent) => {
        emitClientUpdated(event);
        /* An agent editing a page document is client activity, and so is
           every streamed token. Only a screen that shows pages follows it, so
           a chat turn adds no bridge calls (the mobile performance gate). */
        if (showsPages(routeRef.current)) rescanRuntimeUxPluginsSoon();
      }),
    ).then((stop: () => void) => {
      if (cancelled) stop();
      else unlisten = stop;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [listenToUpdates]);
  return question;
}

/** test seam */
export function resetUxDoors(): void {
  opened = false;
  following.splice(0).forEach((stop) => stop());
}
