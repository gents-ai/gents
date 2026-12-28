import { runtimeConnectionBlocksAdmission } from "@source-inc/gents-desktop-client";
import type { NodeView } from "@/hooks/fleetStore";
import { useHomeDid } from "@/ui/hooks/useClient";
import { isLocalNode } from "@/ui/lib/firstRun";
import { phoneCanUse } from "@/ui/lib/nodeReach";
import { showsOperatorAccess } from "@/ui/lib/nodeConnection";
import { href } from "@/ui/lib/router";
import { SHARING_SECTION } from "@/ui/lib/sharingSection";
import { StateDot, useNodeConnection } from "@/ui/screens/NodeFacts";
import { CopyButton } from "@/ui/screens/sharing/parts";
import { PairLocalNodeButton } from "./LocalServer";
import { NodeQrCode } from "./NodeQrCode";
import { Fact, Group, Row } from "./rows";

export const CONNECTION_GROUP = "connection";

export function ConnectionGroup({ deployment }: { deployment: NodeView }) {
  const homeDid = useHomeDid();
  const connection = useNodeConnection(deployment);
  const local = isLocalNode(deployment, homeDid);
  const operatorAccess = showsOperatorAccess(deployment);
  const address = deployment.graphql || null;
  const reachable = !runtimeConnectionBlocksAdmission(deployment.runtimeConnection);
  const phoneUsable = address !== null && phoneCanUse(address);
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
        <span className="flex items-center gap-1">
          <Fact mono>{address}</Fact>
          {address && <CopyButton text={address} label="Copy node address" />}
        </span>
      </Row>
      <Row
        label="Node DID"
        description="The node's cryptographic identity. Permissions and audit are keyed by it."
      >
        <span className="flex items-center gap-1">
          <Fact mono>{deployment.nodeDid}</Fact>
          <CopyButton text={deployment.nodeDid} label="Copy node DID" />
        </span>
      </Row>
      {!local && address && (
        <Row
          label="Connect a phone"
          description={
            !phoneUsable
              ? "This address only works on this computer, so a phone can't use it. Connect the phone with an address the node is reachable at on your network."
              : reachable
                ? "In Gents on the phone, choose Remote connect and scan this code. The node's owner then approves the phone."
                : "The code appears once this app reaches the node."
          }
        >
          {reachable && phoneUsable && <NodeQrCode address={address} />}
        </Row>
      )}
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
