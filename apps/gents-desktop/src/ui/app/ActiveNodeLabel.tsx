import { useHomeDid, useSelectedNode, useSelectedNodeDid } from "@/ui/hooks/useClient";
import { isLocalNode } from "@/ui/lib/firstRun";
import { href } from "@/ui/lib/router";
import { NodeHoverCard } from "@/ui/screens/HoverCards";

export function ActiveNodeLabel({ composer = false }: { composer?: boolean }) {
  const node = useSelectedNode();
  const selectedDid = useSelectedNodeDid();
  const homeDid = useHomeDid();
  const name = node?.node.displayName ?? node?.label;
  const label = node
    ? `${isLocalNode(node, homeDid) ? "Local" : "Remote"} · ${name}${node.label !== name ? ` on ${node.label}` : ""}`
    : selectedDid
      ? "Node unavailable"
      : "Select a node";
  const link = (
    <a
      href={href(
        node
          ? { name: "agent", nodeDid: node.nodeDid, section: "agent" }
          : { name: "nodes" },
      )}
      aria-label={composer ? "Message destination" : "Active node"}
      title={node ? undefined : selectedDid ? `${label} · ${selectedDid}` : label}
      className="flex min-w-0 max-w-52 items-center gap-1.5 truncate rounded-md px-2 py-1 text-xs text-muted-foreground hover:bg-accent hover:text-foreground max-md:max-w-36"
    >
      <span dir="auto" className="truncate">
        {label}
      </span>
      {selectedDid && (
        <span className="shrink-0 font-mono text-[10px] opacity-70 max-md:hidden">
          {selectedDid.slice(-8)}
        </span>
      )}
    </a>
  );
  /* the node's card, as on the rail's avatar; it opens away from what the
     label sits beside */
  return node ? (
    <NodeHoverCard deployment={node} side={composer ? "top" : "bottom"}>
      {link}
    </NodeHoverCard>
  ) : (
    link
  );
}
