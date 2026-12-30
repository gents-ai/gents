import { useEffect } from "react";

import { installExternalLinkGuard } from "@/lib/externalLinks";
import {
  inNativeShell,
  onZoomMenu,
  setWebviewZoom,
  setWindowTitle,
} from "@/lib/nativeShell";
import { startNativeSimulatorE2e } from "@/lib/nativeSimulatorE2e";
import { applyShellPlatform, isMacTauriShell } from "@/lib/shellPlatform";
import { useSelectedSessionValue } from "@/ui/hooks/useSelectedSession";
import { useSelectedNode } from "@/ui/hooks/useClient";
import type { Route } from "@/ui/lib/router";
import { useApp } from "./AppContext";
import {
  applyChosenAppearance,
  followOtherWindows,
  followZoom,
  preferences,
} from "@/ui/preferences";
import { followScrollbarStyle } from "@/ui/lib/scrollbar";
import { onZoomKeys, type ZoomAction } from "@/ui/lib/zoom";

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
