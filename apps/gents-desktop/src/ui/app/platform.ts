import { useEffect } from "react";

import { installExternalLinkGuard } from "../../lib/externalLinks";
import {
  inNativeShell,
  onZoomMenu,
  setWebviewZoom,
  setWindowTitle,
} from "../../lib/nativeShell";
import { startNativeSimulatorE2e } from "../../lib/nativeSimulatorE2e";
import { applyShellPlatform, isMacTauriShell } from "../../lib/shellPlatform";
import { useSelectedSessionValue } from "../hooks/useSelectedSession";
import { useSelectedNode } from "../hooks/useClient";
import type { Route } from "../lib/router";
import { useApp } from "./AppContext";
import {
  applyChosenAppearance,
  followOtherWindows,
  followZoom,
  preferences,
} from "../preferences";
import { onZoomKeys, type ZoomAction } from "../lib/zoom";
import { followScrollbarStyle } from "../lib/scrollbar";

export function usePlatformSetup() {
  const { openExternalUrl } = useApp().actions;
  useEffect(() => {
    applyChosenAppearance();
    applyShellPlatform();
  }, []);
  useEffect(
    () => installExternalLinkGuard(document, openExternalUrl),
    [openExternalUrl],
  );
  useEffect(() => {
    void startNativeSimulatorE2e();
  }, []);
  useEffect(() => followOtherWindows(), []);
  useEffect(() => followScrollbarStyle(), []);
  useEffect(() => {
    if (!inNativeShell()) return;
    const step = (action: ZoomAction) => preferences.zoom(action);
    const stopFollowing = followZoom(setWebviewZoom);
    const stopListening = isMacTauriShell()
      ? onZoomMenu(step)
      : onZoomKeys(window, step);
    return () => {
      stopFollowing();
      stopListening();
    };
  }, []);
}

const TITLES: Partial<Record<Route["name"], string>> = {
  sessions: "Sessions",
  agents: "Nodes",
  mailbox: "Mailbox",
  automations: "Automations",
  packs: "Packs",
};

export function useWindowTitle(route: Route) {
  const agent = useSelectedNode()?.node.displayName ?? null;
  const sessionTitle = useSelectedSessionValue((s) => s?.title ?? null);
  useEffect(() => {
    if (!isMacTauriShell()) return;
    const title =
      route.name === "session"
        ? sessionTitle || "New Session"
        : (TITLES[route.name] ?? "Configuration");
    setWindowTitle(agent ? `${title} — ${agent}` : `${title} — Gents`);
  }, [agent, route.name, sessionTitle]);
}
