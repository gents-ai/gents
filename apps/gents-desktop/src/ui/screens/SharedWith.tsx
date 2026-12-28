import { useEffect, useState } from "react";
import { Waypoints } from "lucide-react";

import { devicesOf } from "../../hooks/deviceAccess";
import type { NodeView } from "../../hooks/fleetStore";
import { useApp } from "@/app/AppContext";
import { useThisAppDid } from "@/hooks/useClient";
import { showsOperatorAccess } from "@/lib/nodeConnection";
import { href } from "@/lib/router";
import { SHARING_SECTION } from "@/lib/sharingSection";
import { Hint } from "./Hint";

/** the devices that may use a node besides this app, let in from Sharing or
    through an invitation; null until read, or when it can't be */
function useOtherDevices(nodeDid: string): number | null {
  const { actions, sharing } = useApp();
  const thisApp = useThisAppDid();
  const [admitted, setAdmitted] = useState<string[] | null>(null);
  useEffect(() => {
    let live = true;
    setAdmitted(null);
    void Promise.all([
      actions.listRuntimeAccess(nodeDid),
      sharing.read(nodeDid).catch(() => null),
    ]).then(
      ([rows, invited]) => {
        if (!live) return;
        setAdmitted([
          ...devicesOf(rows).admitted.map((device) => device.clientDid),
          ...(invited?.members ?? []).map((member) => member.party.did),
        ]);
      },
      /* Sharing itself says why; a count is only offered when there is one */
      () => {},
    );
    return () => {
      live = false;
    };
  }, [actions, sharing, nodeDid]);
  if (!admitted) return null;
  return new Set(admitted.filter((did) => did !== thisApp)).size;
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
