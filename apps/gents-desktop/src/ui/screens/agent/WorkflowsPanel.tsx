import { dateAndTime, useTimeFormat } from "@/ui/lib/times";
import { useEffect, useState } from "react";
import { Workflow as WorkflowIcon } from "lucide-react";
import { useJobs } from "@/hooks/jobs";
import { Button } from "@gents/ui/components/button";
import type { DynamicWorkflows } from "@source-inc/gents-desktop-client";
import type { JobView } from "@source-inc/gents-desktop-client/generated/JobView";
import { useApp } from "@/ui/app/AppContext";
import { errorText } from "@/lib/errorText";
import { PackGrouped } from "./ListDetail";
import { EmptyPage } from "@/ui/screens/EmptyPage";
import { Group, Row } from "./rows";
import { PromoteWorkflowDialog } from "@/ui/screens/PromoteWorkflowDialog";
import { WorkflowRunSheet } from "@/ui/screens/WorkflowRunSheet";
import { nodeKeyOf, type NodeView } from "@/hooks/fleetStore";
import { useBootstrap } from "@/ui/hooks/useClient";
import { href } from "@/ui/lib/router";
import { NO_SESSIONS, useFleet } from "@/ui/hooks/useFleet";
import { isLocalNode } from "@/ui/lib/firstRun";
import { ACTIVE_STATES, RunHistory, RunningRuns, observedOf } from "./WorkflowRuns";

export function WorkflowsPanel({ deployment }: { deployment: NodeView }) {
  const bootstrap = useBootstrap();
  const local = isLocalNode(deployment, bootstrap?.initNodeDid);
  const nodeDid = deployment.nodeDid;

  const sessions = useFleet((s) => s.sessionsOf[nodeKeyOf(deployment)] ?? NO_SESSIONS);
  const running = useJobs({ nodeDid, states: ACTIVE_STATES }, sessions);
  const [opened, setOpened] = useState<JobView | null>(null);
  const [sheetOpen, setSheetOpen] = useState(false);
  const open = (run: JobView) => {
    setOpened(run);
    setSheetOpen(true);
  };
  const shownRun = opened
    ? running.runs?.find((run) => run.row_doc_id === opened.row_doc_id)
    : undefined;

  return (
    <div>
      <RunningRuns
        runs={running.runs}
        error={running.error}
        sessions={sessions}
        empty={local ? null : "No workflows running on this node."}
        onOpen={open}
      />
      {local && <LocalWorkflows nodeDid={nodeDid} observed={sessions} onOpen={open} />}
      {opened && (
        <WorkflowRunSheet
          open={sheetOpen}
          nodeDid={nodeDid}
          rowDocId={opened.row_doc_id}
          observed={observedOf(shownRun)}
          onClose={() => setSheetOpen(false)}
        />
      )}
    </div>
  );
}

function LocalWorkflows({
  nodeDid,
  observed,
  onOpen,
}: {
  nodeDid: string;
  observed: unknown;
  onOpen: (run: JobView) => void;
}) {
  useTimeFormat();
  const { actions } = useApp();

  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set());
  const toggle = (id: string) =>
    setExpanded((held) => {
      const next = new Set(held);
      if (!next.delete(id)) next.add(id);
      return next;
    });
  const runsButton = (id: string) => (
    <Button
      variant="outline"
      aria-expanded={expanded.has(id)}
      onClick={() => toggle(id)}
    >
      Runs
    </Button>
  );
  const [workflows, setWorkflows] = useState<DynamicWorkflows | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [selector, setSelector] = useState<string | null>(null);

  const [loads, setLoads] = useState(0);

  useEffect(() => {
    let current = true;
    actions.listDynamicWorkflows().then(
      (value) => current && setWorkflows(value),
      (e: unknown) => current && setError(errorText(e)),
    );
    return () => {
      current = false;
    };
  }, [actions, loads]);

  if (error) return <p className="text-sm text-destructive">{error}</p>;
  if (!workflows) return null;
  const { installed, workflows: dynamic } = workflows;
  return (
    <>
      {installed.length > 0 && (
        <Group title="Installed">
          <PackGrouped
            section="workflows"
            items={installed}
            packOf={(w) => w.pack}
            packsHref={href({ name: "agent", nodeDid, section: "packs" })}
            as="div"
          >
            {(w) => (
              <div key={w.plugin} data-testid="installed-workflow-row">
                <Row
                  label={w.plugin}
                  description={[w.version, w.description].filter(Boolean).join(" · ")}
                >
                  {runsButton(w.plugin)}
                </Row>
                {expanded.has(w.plugin) && (
                  <RunHistory
                    nodeDid={nodeDid}
                    plugin={w.plugin}
                    observed={observed}
                    onOpen={onOpen}
                  />
                )}
              </div>
            )}
          </PackGrouped>
        </Group>
      )}
      {dynamic.length === 0 ? (
        <EmptyPage
          icon={WorkflowIcon}
          title="No workflow scripts yet"
          tries={[
            "Write a workflow that reviews my last commit three ways",
            "Write a workflow where two agents debate an idea",
          ]}
        >
          A workflow runs several agents by a script. One an agent writes in a session
          appears here once it completes, to keep as a tool.
        </EmptyPage>
      ) : (
        <Group title="Dynamic workflows">
          {dynamic.map((w) => (
            <div key={w.script_id} data-testid="workflow-row">
              <Row
                label={w.handle}
                description={[
                  `${w.runs} ${w.runs === 1 ? "run" : "runs"}`,
                  `last ${dateAndTime(w.last_run_at)}`,
                  w.agent_did,
                  w.promoted_as.length > 0 && `promoted as ${w.promoted_as.join(", ")}`,
                ]
                  .filter(Boolean)
                  .join(" · ")}
              >
                <span className="flex gap-2">
                  {runsButton(w.script_id)}
                  {w.promoted_as.length === 0 && (
                    <Button
                      variant="outline"
                      onClick={() => setSelector(w.latest_address)}
                    >
                      Promote…
                    </Button>
                  )}
                </span>
              </Row>
              {expanded.has(w.script_id) && (
                <RunHistory
                  nodeDid={nodeDid}
                  scriptId={w.script_id}
                  observed={observed}
                  onOpen={onOpen}
                />
              )}
            </div>
          ))}
        </Group>
      )}
      {selector && (
        <PromoteWorkflowDialog
          selector={selector}
          onClose={(promoted) => {
            setSelector(null);
            if (promoted) setLoads((count) => count + 1);
          }}
        />
      )}
    </>
  );
}
