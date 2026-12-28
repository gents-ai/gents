import { useEffect, useState } from "react";
import { Waypoints } from "lucide-react";

import { devicesOf } from "@/hooks/deviceAccess";
import type { NodeView } from "@/hooks/fleetStore";
import { useApp } from "@/ui/app/AppContext";
import { useThisAppDid } from "@/ui/hooks/useClient";
import { showsOperatorAccess } from "@/ui/lib/nodeConnection";
import { href } from "@/ui/lib/router";
import { SHARING_SECTION } from "@/ui/lib/sharingSection";
import { Hint } from "./Hint";

/** how many devices may use a node besides this app, let in from Sharing or
    through an invitation; null until read, or when it can't be. Read again
    whenever the adapter says sharing may have changed, which it also does on
    a timer, as the node announces no new requests. */
function useOtherDevices(nodeDid: string): number | null {
  const { actions, sharing } = useApp();
  const thisApp = useThisAppDid();
  const [count, setCount] = useState<number | null>(null);
  useEffect(() => {
    let live = true;
    /* reads can overlap; only the latest lands */
    let latest = 0;
    let invited: string[] = [];
    const load = () => {
      const read = ++latest;
      void Promise.all([
        actions.listRuntimeAccess(nodeDid),
        sharing.read(nodeDid).catch(() => null),
      ]).then(
        ([rows, state]) => {
          if (!live || read !== latest) return;
          if (state) invited = state.members.map((member) => member.party.did);
          const others = new Set([
            ...devicesOf(rows).admitted.map((device) => device.clientDid),
            ...invited,
          ]);
          if (thisApp) others.delete(thisApp);
          setCount(others.size);
        },
        /* Sharing itself says why; the last count stands */
        () => {},
      );
    };
    setCount(null);
    load();
    const stop = sharing.subscribe(nodeDid, load);
    return () => {
      live = false;
      stop();
    };
  }, [actions, sharing, nodeDid, thisApp]);
  return count;
}

/** How many other devices may use this node, leading to its Sharing section.
    Nothing while there are none. */
export function SharedWith({ node }: { node: NodeView }) {
  return showsOperatorAccess(node) ? <Count nodeDid={node.nodeDid} /> : null;
}

function Count({ nodeDid }: { nodeDid: string }) {
  const count = useOtherDevices(nodeDid);
  if (!count) return null;
  const label = `Shared with ${count} ${count === 1 ? "device" : "devices"}`;
  return (
    <Hint label={label}>
      <a
        href={href({ name: "agent", nodeDid, section: SHARING_SECTION })}
        aria-label={label}
        className="flex h-7 shrink-0 items-center gap-1.5 rounded-full px-2 text-xs text-muted-foreground tabular-nums transition-colors hover:bg-accent hover:text-foreground"
      >
        <Waypoints aria-hidden className="size-3.5" />
        {count}
      </a>
    </Hint>
  );
}
