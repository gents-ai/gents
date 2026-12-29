/* The person's own shell, beside a session. An experiment: it runs on this
   computer only, so a session on another computer's node has none. */
import { useEffect, useRef, useState } from "react";
import { SquareTerminal, Terminal } from "lucide-react";
import { Button } from "@gents/ui/components/button";
import { nodeOf } from "@/hooks/fleetStore";
import { useApp } from "@/ui/app/AppContext";
import type { SurfaceContext } from "@/ui/app/surfaces";
import {
  useChatFolder,
  useHomeDid,
  useSelectedNodeDid,
  useToolAuthority,
} from "@/ui/hooks/useClient";
import { useFleet } from "@/ui/hooks/useFleet";
import { useHomeFolder } from "@/ui/hooks/useHomeFolder";
import { isWorkingNode } from "@/ui/lib/nodes";
import { shortPath } from "@/ui/lib/paths";
import { PanelEmpty } from "./PanelEmpty";
import { closeShell, showShell, useShellState } from "./shells";

export function TerminalSurface({ sessionId }: SurfaceContext) {
  const nodeDid = useSelectedNodeDid();
  const homeDid = useHomeDid();
  const node = useFleet((fleet) => (nodeDid ? nodeOf(fleet, nodeDid) : null));
  if (!sessionId)
    return (
      <PanelEmpty icon={SquareTerminal} title="No terminal yet">
        Send the first message, then open a terminal in this session's folder.
      </PanelEmpty>
    );
  if (!node)
    return (
      <PanelEmpty icon={SquareTerminal} title="Not connected">
        A terminal opens here once the app knows which computer this session is on.
      </PanelEmpty>
    );
  if (!isWorkingNode(node, homeDid))
    return (
      <PanelEmpty icon={SquareTerminal} title="Not on other computers yet">
        This session is on {node.node.displayName ?? node.label}. A terminal opens only
        for sessions on this computer.
      </PanelEmpty>
    );
  return <SessionShell key={sessionId} sessionId={sessionId} />;
}

function SessionShell({ sessionId }: { sessionId: string }) {
  const { actions } = useApp();
  const state = useShellState(sessionId);
  const home = useHomeFolder();
  const picked = useChatFolder();
  const { root } = useToolAuthority();
  const host = useRef<HTMLDivElement>(null);
  /* where a shell starts; one that runs stays where it is */
  const start = useRef<Parameters<typeof showShell>[2]>(null!);
  start.current = {
    folder: picked ?? root ?? null,
    onLink: (url) => void actions.openExternalUrl(url),
  };
  const [turn, setTurn] = useState(0);
  useEffect(
    () => showShell(sessionId, host.current!, start.current),
    [sessionId, turn],
  );
  const again = () => {
    closeShell(sessionId);
    setTurn((n) => n + 1);
  };
  const { program, cwd } = "cwd" in state ? state : { program: null, cwd: null };
  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex h-9 shrink-0 items-center gap-2 px-4 text-xs text-muted-foreground">
        <Terminal className="size-3.5 shrink-0" />
        <span className="max-w-1/2 shrink-0 truncate font-medium text-foreground">
          {program ?? "Terminal"}
        </span>
        {cwd && (
          <span className="min-w-0 truncate font-mono" title={cwd}>
            {shortPath(cwd, { home, max: 48 })}
          </span>
        )}
      </div>
      {(state.kind === "ended" || state.kind === "failed") && (
        <div
          role="status"
          className="flex shrink-0 items-center gap-2 px-4 pb-2 text-xs"
        >
          <span className="min-w-0 flex-1">
            {state.kind === "failed"
              ? state.error
              : state.code === 0
                ? "The shell ended."
                : `The shell ended with code ${state.code}.`}
          </span>
          <Button size="sm" variant="outline" onClick={again}>
            {state.kind === "failed" ? "Try again" : "New shell"}
          </Button>
        </div>
      )}
      <div className="min-h-0 flex-1 overflow-hidden pt-1 pb-3 pl-4">
        <div ref={host} data-testid="terminal" className="size-full" />
      </div>
    </div>
  );
}
