import type { NodeView } from "../../../hooks/fleetStore";
import { useHomeDid } from "@/hooks/useClient";
import { isLocalNode } from "@/lib/firstRun";
import { showsOperatorAccess } from "@/lib/nodeConnection";
import { href } from "@/lib/router";
import { SHARING_SECTION } from "@/lib/sharingSection";
import { StateDot, useNodeConnection } from "../NodeFacts";
import { PairLocalNodeButton } from "./LocalServer";
import { Fact, Group, Row } from "./rows";

export const CONNECTION_GROUP = "connection";

export function ConnectionGroup({ deployment }: { deployment: NodeView }) {
  const homeDid = useHomeDid();
  const connection = useNodeConnection(deployment);
  const local = isLocalNode(deployment, homeDid);
  const operatorAccess = showsOperatorAccess(deployment);
  return (
    <Group id={CONNECTION_GROUP} title="Connection">
      <Row label="Status" description={connection.detail}>
        <span className="flex shrink-0 items-center gap-3">
          <span
            data-testid="node-connection-status"
            className="flex shrink-0 items-center gap-1.5 text-sm text-muted-foreground"
          >
            <StateDot tone={connection.tone} />
            {connection.label}
          </span>
          <PairLocalNodeButton deployment={deployment} size="sm" variant="brand" />
        </span>
      </Row>
      <Row label="Address" description="Where this app reaches the node.">
        <Fact mono>{deployment.graphql || null}</Fact>
      </Row>
      <Row label="Node">
        <Fact>{local ? "Local node" : "Remote node"}</Fact>
      </Row>
      <Row
        label="Operator access"
        description="Whether this app can change the node's configuration. The node still decides each change."
      >
        <Fact>{operatorAccess ? "Yes" : "No"}</Fact>
      </Row>
      {operatorAccess && (
        <Row
          label="Device access"
          description="Which devices may administer this node, and the requests waiting for a decision."
        >
          <a
            href={href({
              name: "agent",
              nodeDid: deployment.nodeDid,
              section: SHARING_SECTION,
            })}
            className="shrink-0 text-sm text-muted-foreground underline-offset-4 hover:text-foreground hover:underline"
          >
            Open Sharing
          </a>
        </Row>
      )}
    </Group>
  );
}
