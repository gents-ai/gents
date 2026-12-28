import type { NodeView } from "../../../hooks/fleetStore";
import { href } from "@/lib/router";
import { AgentMarks, CompactSummary } from "./AgentCard";

/** The agents a change to this item reaches, at the head of its editor: their
    marks, and their names, each leading to the agent. */
export function UsedByAgents({
  deployment,
  agents,
}: {
  deployment: NodeView;
  agents: NodeView["agents"];
}) {
  return (
    <CompactSummary label="Used by">
      {agents.length ? (
        <>
          <AgentMarks
            deployment={deployment}
            agentIds={agents.map((a) => a.agentDid)}
          />
          <span className="min-w-0 truncate">
            {agents.map((a, i) => (
              <span key={a.agentDid}>
                {i > 0 && ", "}
                <a
                  href={href({
                    name: "agent",
                    nodeDid: deployment.nodeDid,
                    section: "agents",
                    item: a.agentDid,
                  })}
                  className="underline-offset-2 hover:underline"
                >
                  {a.displayName}
                </a>
              </span>
            ))}
          </span>
        </>
      ) : (
        <span className="text-muted-foreground">Not used by any agent</span>
      )}
    </CompactSummary>
  );
}
