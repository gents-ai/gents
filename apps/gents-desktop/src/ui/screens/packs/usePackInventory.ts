import { useCallback, useEffect } from "react";
import { useApp } from "@/ui/app/AppContext";
import { useHomeDid } from "@/ui/hooks/useClient";
import { isLocalNode } from "@/ui/lib/firstRun";
import type { NodeView } from "@/hooks/fleetStore";
import { readInstalledPacks, useNodeInstalledPacks } from "./model";

export function usePackInventory(node: NodeView | null) {
  const { actions } = useApp();
  const homeDid = useHomeDid();
  const local = node !== null && isLocalNode(node, homeDid);
  const remoteDid = local ? undefined : node?.nodeDid;
  const listing = useNodeInstalledPacks(remoteDid);
  const refresh = useCallback(async () => {
    if (local || remoteDid) await readInstalledPacks(actions, remoteDid);
  }, [actions, local, remoteDid]);
  useEffect(() => {
    void refresh();
  }, [refresh]);
  return { local, listing, refresh };
}
