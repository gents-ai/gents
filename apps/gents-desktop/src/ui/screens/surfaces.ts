import {
  FileDiff,
  Globe,
  Route,
  SquareStack,
  SquareTerminal,
  Terminal,
} from "lucide-react";
import { registerSurface } from "@/ui/app/surfaces";
import { dockScopeOf, workspace } from "@/ui/app/workspace";
import { flag } from "@/ui/preferences";
import { isMacTauriShell } from "@/lib/shellPlatform";
import { startedUnderId } from "@/ui/hooks/useFleet";
import { BackgroundSurface } from "./BackgroundCalls";
import { BrowserSurface, resetBrowser } from "./browser/BrowserSurface";
import { ChangesSurface } from "./ChangesSurface";
import {
  closeShellsWithoutTab,
  disallowShells,
  hasShells,
  resetShells,
} from "./shells";
import { startedCount } from "./StartedCount";
import { TerminalSurface } from "./TerminalSurface";
import { WorkersSurface } from "./WorkersSurface";
import { WORKFLOWS_SURFACE, WorkflowsSurface } from "./WorkflowsSurface";

registerSurface({
  id: "workers",
  title: "Started sessions",
  tab: "Started",
  icon: SquareStack,
  placements: ["dock", "sheet"],
  routes: ["session"],
  render: WorkersSurface,
  badge: (fleet, sessionId) => {
    const counts = startedUnderId(fleet, sessionId);
    return counts.started === 0
      ? null
      : {
          count: counts.started,
          label: startedCount(counts),
          mark: counts.failed > 0 ? "alert" : counts.running > 0 ? "active" : null,
        };
  },
});

registerSurface({
  id: "background",
  title: "Background",
  icon: Terminal,
  placements: ["dock", "sheet"],
  routes: ["session"],
  render: BackgroundSurface,
});

if (flag("workflow-panel"))
  registerSurface({
    id: WORKFLOWS_SURFACE,
    title: "Workflows",
    icon: Route,
    placements: ["dock", "sheet"],
    routes: ["session"],
    render: WorkflowsSurface,
  });

registerSurface({
  id: "changes",
  title: "Changes",
  icon: FileDiff,
  placements: ["dock", "sheet"],
  routes: ["session"],
  render: ChangesSurface,
});

/* the page is a native view only the macOS app has; the flag applies at
   launch, so the panel is there for this run or not at all */
if (flag("browser") && isMacTauriShell()) {
  resetBrowser();
  registerSurface({
    id: "browser",
    title: "Browser",
    icon: Globe,
    placements: ["dock"],
    render: BrowserSurface,
  });
}

if (!flag("terminal")) {
  if (hasShells()) disallowShells();
} else if (hasShells()) {
  resetShells();
  registerSurface({
    id: "terminal",
    title: "Terminal",
    icon: SquareTerminal,
    placements: ["dock"],
    routes: ["session"],
    render: TerminalSurface,
    onClose: () =>
      closeShellsWithoutTab((sessionId) =>
        workspace.dock(dockScopeOf("session", sessionId)).tabs.includes("terminal"),
      ),
  });
}
