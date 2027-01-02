import { useEffect, useState, type ReactNode } from "react";

import { createDesktopClient } from "@source-inc/gents-desktop-client";
import {
  MemoryNavProvider,
  useNav,
  type Nav,
  type Route as ShellRoute,
} from "@gents/shell";
import { AppToaster } from "./ui/app/AppToaster";
import { RepairBanner } from "./ui/app/RepairBanner";
import { showFailure } from "@/ui/lib/failure";
import { TooltipProvider } from "@gents/ui/components/tooltip";

import { ErrorBoundary } from "./components/ErrorBoundary";
import { IncompatibleHomeScreen } from "./components/IncompatibleHomeScreen";
import { StartupScreen } from "./components/StartupScreen";
import { PluginWindowWaiting } from "./ui/app/PluginWindowWaiting";
import {
  createDesktopApp,
  type DesktopApp,
  type DesktopBridge,
} from "./hooks/desktopApp";
import { useClientRuntime } from "./hooks/useClientRuntime";
import { useManagedServerTrayControls } from "./hooks/useManagedServerTrayControls";
import { keepAwakeWhileWorking } from "./ui/hooks/keepAwake";
import { markMenuBar } from "./hooks/menuBarMark";
import { useMobileBackSwipe } from "./hooks/useMobileBackSwipe";
import { useSystemBack } from "./hooks/useSystemBack";
import { useMobileVisualViewport } from "./hooks/useMobileVisualViewport";
import { useNativeWindowReadiness } from "./hooks/useNativeWindowReadiness";
import { projectStartupGate } from "./lib/startupGate";
import {
  isMobileTauriShell,
  isWindowsTauriShell,
  supportsLocalManagedServer,
} from "./lib/shellPlatform";
import { useDocumentLanguage } from "./ui/lib/i18n";
import { AppProvider, useApp } from "./ui/app/AppContext";
import { AppShell } from "./ui/app/AppShell";
import { NodeNavigationGuard } from "./ui/app/NodeNavigationGuard";
import { useOutsideLinks } from "./ui/app/useOutsideLinks";
import { usePlatformSetup, useWindowTitle } from "./ui/app/platform";
import {
  pluginWindowStart,
  useClosesWhenPluginGone,
  useMainNavigation,
  type PluginWindowStart,
} from "./ui/app/pluginWindow";
import { useFirstRun } from "./ui/app/useFirstRun";
import { useOpenedPlaces } from "./ui/app/useOpenedPlaces";
import { WindowControls } from "./ui/app/WindowControls";
import { useDockVisit } from "./ui/app/workspace";
import { useHomeDid, useStartup } from "./ui/hooks/useClient";
import { JoinRequestAlerts } from "./ui/app/JoinRequestAlerts";
import { JoinRequestDialog } from "./ui/screens/sharing/JoinRequestDialog";
import { useFleet } from "./ui/hooks/useFleet";
import { fleetNodes } from "./ui/lib/scope";
import { useFollowRoute } from "./ui/hooks/useFollowRoute";
import { useSessionShown } from "./ui/hooks/useSessionShown";
import { defaultAgentOf } from "./ui/lib/agents";
import { isLocalNode, nodeSetUp } from "./ui/lib/firstRun";
import { useUxHost } from "./ui/hooks/useUxHost";
import { useHistoryInputs } from "./ui/lib/history-inputs";
import {
  bindNav,
  interceptNavClicks,
  navigate,
  useHistory,
  useRoute,
  type Route,
} from "./ui/lib/router";
import { useSwipeNav } from "./ui/lib/swipe-nav";
import { closeWindow } from "./lib/nativeShell";
import { AgentScreen } from "./ui/screens/agent/AgentScreen";
import { SettingsScreen } from "./ui/screens/settings/SettingsScreen";
import { AgentsScreen, LocalNodeSettings } from "./ui/screens/AgentsScreen";
import { AutomationsScreen } from "./ui/screens/AutomationsScreen";
import { PacksScreen } from "./ui/screens/PacksScreen";
import { PluginPageScreen } from "./ui/screens/PluginPageScreen";
import { StarterPacksCard } from "./ui/screens/packs/DefaultPacksReview";
import { PluginAccessPrompt } from "./ui/screens/PluginAccessPrompt";
import { SessionScreen } from "./ui/screens/SessionScreen";
import { SessionsScreen } from "./ui/screens/SessionsScreen";
import { SetupScreen } from "./ui/screens/setup/SetupScreen";
import { Shortcuts } from "./ui/screens/Shortcuts";
import { SearchPalette } from "./ui/screens/SearchPalette";
import "./ui/screens/surfaces";

import "./App.css";

/** `start`: a UX plugin's page in a window of its own, read from the
    address the shell opened the window at unless given */
function App({
  bridge,
  start: given,
}: { bridge?: DesktopBridge; start?: PluginWindowStart | null } = {}) {
  /* the window's address never changes: navigation is memory-only */
  const start = given === undefined ? pluginWindowStart(window.location.search) : given;
  /* the kit's memory history carries the desktop's own routes as they are */
  const initial = start
    ? ({ name: "plugin", pluginId: start.pluginId } as unknown as ShellRoute)
    : undefined;
  return (
    <ErrorBoundary>
      <MemoryNavProvider initial={initial}>
        <NavBinder>
          <AppHost bridge={bridge} start={start} />
        </NavBinder>
      </MemoryNavProvider>
    </ErrorBoundary>
  );
}

function NavBinder({ children }: { children: ReactNode }) {
  const nav = useNav();
  bindNav(nav);
  useEffect(() => interceptNavClicks(), []);
  return <BackSwipe nav={nav}>{children}</BackSwipe>;
}

function BackSwipe({ nav, children }: { nav: Nav; children: ReactNode }) {
  useMobileBackSwipe(isMobileTauriShell(), () => nav.back());
  useSystemBack(isMobileTauriShell(), nav);
  return children;
}

function defaultBridge(): DesktopBridge {
  const client = createDesktopClient();
  return {
    api: client.api,
    listenToUpdates: (handler) => client.transport.listenClientUpdated(handler),
    supportsManagedServer: supportsLocalManagedServer(),
  };
}

function AppHost({
  bridge: given,
  start,
}: {
  bridge?: DesktopBridge;
  start: PluginWindowStart | null;
}) {
  const [bridge] = useState(() => given ?? defaultBridge());
  const [app] = useState(() =>
    createDesktopApp({ reportFailure: showFailure, ...bridge }),
  );
  return (
    <AppProvider value={app}>
      {start ? (
        <>
          <PluginWindowReactions app={app} bridge={bridge} start={start} />
          <PluginWindowBody pluginId={start.pluginId} />
        </>
      ) : (
        <>
          <AppReactions app={app} bridge={bridge} />
          <AppBody />
        </>
      )}
    </AppProvider>
  );
}

/* A plugin page's own window: the client, the plugin host running that one
   plugin, and the node it was opened from. Startup and recovery stay with
   the main window. */
function PluginWindowReactions({
  app,
  bridge,
  start,
}: {
  app: DesktopApp;
  bridge: DesktopBridge;
  start: PluginWindowStart;
}) {
  useClientRuntime(app, bridge.listenToUpdates);
  usePlatformSetup();
  const question = useUxHost(app, bridge.listenToUpdates, start.pluginId);
  const { selectNode } = app.actions;
  useEffect(() => {
    if (start.nodeDid) selectNode(start.nodeDid);
  }, [selectNode, start.nodeDid]);
  return question;
}

/* only the page: no Sidebar, Panel, composer or setup */
function PluginWindowBody({ pluginId }: { pluginId: string }) {
  const startup = useStartup();
  useClosesWhenPluginGone(pluginId, closeWindow);
  if (startup.phase !== "ready")
    return (
      <PluginWindowWaiting
        phase={startup.phase}
        title={document.title && document.title !== "Gents" ? document.title : null}
      />
    );
  return (
    <TooltipProvider>
      <div
        className="h-dvh min-h-0 bg-background text-foreground"
        data-testid="plugin-window"
      >
        <PluginPageScreen pluginId={pluginId} windowed />
      </div>
      <AppToaster />
    </TooltipProvider>
  );
}

function AppReactions({ app, bridge }: { app: DesktopApp; bridge: DesktopBridge }) {
  const route = useRoute();
  useClientRuntime(app, bridge.listenToUpdates);
  useFollowRoute(route);
  useSessionShown(route);
  useWindowTitle(route);
  useDockVisit(route);
  useMobileVisualViewport();
  usePlatformSetup();
  useManagedServerTrayControls(app);
  useEffect(() => markMenuBar(app.stores), [app]);
  useEffect(() => keepAwakeWhileWorking(app.stores), [app]);
  /* the UX plugin host and its doors: it draws only the question a page's
     message is confirmed in, over whatever screen is open */
  const question = useUxHost(app, bridge.listenToUpdates);
  useMainNavigation();
  useOpenedPlaces(app.actions.selectNode);
  useDocumentLanguage();
  return (
    <>
      <NodeNavigationGuard />
      {question}
    </>
  );
}

export function AppBody() {
  const { actions, stores } = useApp();
  const route = useRoute();
  const history = useHistory();
  useHistoryInputs(history);
  useSwipeNav(history);

  const startup = useStartup();
  const firstRun = useFirstRun(startup.phase === "ready");
  const homeDid = useHomeDid();
  const hasLocalNode = useFleet((state) =>
    fleetNodes(state).some((node) => isLocalNode(node, homeDid)),
  );
  const localNode = stores.localServer.use.status();
  const gate = projectStartupGate(
    firstRun.settled,
    firstRun.initConfigStatus,
    localNode,
  );
  /* a first run waiting on the node's configuration watches the node, so a
     desktop the node does not know is offered the connect */
  const waitsOnNode =
    startup.phase === "ready" &&
    !firstRun.settled &&
    firstRun.initConfigStatus === "configured";
  const { watchLocalServer } = actions;
  useEffect(
    () => (waitsOnNode ? watchLocalServer() : undefined),
    [waitsOnNode, watchLocalServer],
  );
  const shellShown = startup.phase === "ready" && gate === "shell";
  useNativeWindowReadiness(shellShown);
  useOutsideLinks(shellShown && firstRun.phase !== "active");

  const titlebar = (
    <div className="titlebar-drag-region" data-tauri-drag-region>
      {isWindowsTauriShell() && <WindowControls />}
    </div>
  );

  if (startup.incompatibleHome.report) {
    return (
      <>
        {titlebar}
        <IncompatibleHomeScreen error={startup.error} home={startup.incompatibleHome} />
      </>
    );
  }

  if (firstRun.phase === "active") {
    return (
      <>
        {titlebar}
        <TooltipProvider>
          <SetupScreen
            initialStep={hasLocalNode ? "inference" : "welcome"}
            onDone={(done, nodeDid) => {
              if (!firstRun.finish()) return;
              const deployment = nodeDid
                ? done.client?.deployments.find((node) => node.nodeDid === nodeDid)
                : nodeSetUp(done);
              if (deployment) {
                actions.selectNode(deployment.nodeDid);
                const agent = defaultAgentOf(deployment) ?? deployment.agents[0];
                if (agent) actions.selectAgent(agent.agentDid);
              }
              void actions.refreshSnapshot().then(() => {
                if (firstRun.isCurrent())
                  navigate({ name: "session", sessionId: null });
              });
            }}
          />
        </TooltipProvider>
      </>
    );
  }

  if (startup.phase !== "ready") {
    return (
      <>
        {titlebar}
        <StartupScreen />
      </>
    );
  }

  if (gate !== "shell") {
    return (
      <>
        {titlebar}
        <StartupScreen gate={gate} />
      </>
    );
  }

  return (
    <TooltipProvider>
      <AppShell route={route} history={history}>
        <div className="relative flex h-full min-h-0 flex-col">
          <RepairBanner />
          <div className="relative min-h-0 flex-1">
            <RouteScreen route={route} />
          </div>
        </div>
      </AppShell>
      <AppToaster />
      {hasLocalNode && <PluginAccessPrompt />}
      {hasLocalNode && <JoinRequestAlerts route={route} />}
      {hasLocalNode && <JoinRequestDialog />}
      {hasLocalNode && <StarterPacksCard />}
      <Shortcuts />
      <SearchPalette />
    </TooltipProvider>
  );
}

function RouteScreen({ route }: { route: Route }) {
  switch (route.name) {
    case "sessions":
      return <SessionsScreen entry={route} />;
    case "sessionsUnder":
      return <SessionsScreen under={route.session} entry={route} />;
    case "sessionsArchived":
      return <SessionsScreen archived entry={route} />;
    case "session":
      return <SessionScreen nodeDid={route.nodeDid} sessionId={route.sessionId} />;
    case "automations":
      return <AutomationsScreen item={route.item} />;
    case "packs":
      return <PacksScreen item={route.item} review={route.review} doc={route.doc} />;
    case "agents":
    case "nodes":
      return <AgentsScreen />;
    case "localNodeSetup":
      return <AgentsScreen setUpLocal />;
    case "nodeAdd":
      return <AgentsScreen addNode />;
    case "localNodeSettings":
      return <LocalNodeSettings item={route.item} />;
    case "agent":
      return (
        <AgentScreen
          nodeDid={route.nodeDid}
          section={route.section}
          item={route.item}
        />
      );
    case "plugin":
      return <PluginPageScreen pluginId={route.pluginId} />;
    case "settings":
      return <SettingsScreen section={route.section} />;
  }
}

export default App;
