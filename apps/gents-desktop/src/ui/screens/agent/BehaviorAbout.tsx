import type { Dispatch, SetStateAction } from "react";
import { Pencil } from "lucide-react";
import type { AgentView } from "@source-inc/gents-desktop-client";
import { Badge } from "@gents/ui/components/badge";
import { Button } from "@gents/ui/components/button";
import { cn } from "@gents/ui/lib/utils";
import type { NodeView } from "@/hooks/fleetStore";
import { agentReadiness } from "@/ui/lib/agent-readiness";
import { AccessSentence, AgentInitials, type AccessPart } from "@/ui/screens/parts";
import { AreaRow, FactRow, TagsRow, TextRow } from "./editors";
import type { DraftState } from "./draft";
import { focusField, Group, Unfold } from "./rows";
import type { Draft, DraftMode } from "./behaviorDraft";
import { AgentSummaryCards } from "./AgentCard";
import { tagsInUse } from "./tags";

export function AgentAbout({
  deployment,
  agent,
  draftMode,
  d,
  id,
  editingAbout,
  setEditingAbout,
  openAccess,
}: {
  deployment: NodeView;
  agent: AgentView;
  draftMode: DraftMode | undefined;
  d: DraftState<Draft>;
  id: (f: string) => string;
  editingAbout: boolean;
  setEditingAbout: Dispatch<SetStateAction<boolean>>;
  openAccess: (part: AccessPart) => void;
}) {
  const errors = d.problems;
  const readiness = agentReadiness(deployment, agent.agentDid);
  const env = deployment.agentEnvironments.find((e) => e.agentDid === agent.agentDid);
  const attention =
    agent.enabled && !readiness.ready ? `It can’t run: ${readiness.reason}.` : null;
  return (
    <>
      <header
        data-testid="agent-header"
        /* as the node page's header: on the page, not a box of its own */
        className={draftMode ? "mb-8" : "mb-4"}
      >
        <div className="flex min-w-0 items-start gap-4">
          <AgentInitials
            name={draftMode ? d.draft.displayName.trim() || "New" : agent.displayName}
            className="size-14 shrink-0 text-base"
          />
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-2">
              <h2 className="truncate font-heading text-lg font-medium text-heading">
                {draftMode
                  ? d.draft.displayName.trim() || "New agent"
                  : agent.displayName}
              </h2>
              {agent.isDefault && <Badge variant="secondary">Default</Badge>}
              {draftMode && <Badge variant="secondary">Draft</Badge>}
              {!draftMode && (
                <Button
                  size="xs"
                  variant="quiet"
                  aria-expanded={editingAbout}
                  aria-controls={id("about")}
                  onClick={() => setEditingAbout((open) => !open)}
                >
                  {editingAbout ? (
                    "Done"
                  ) : (
                    <>
                      <Pencil /> Edit
                    </>
                  )}
                </Button>
              )}
            </div>
            {draftMode ? null : (
              <>
                {d.draft.description.trim() && (
                  <p className="mt-0.5 text-sm text-foreground/80">
                    {d.draft.description}
                  </p>
                )}
                <p
                  data-testid="agent-summary"
                  className={cn(
                    "text-sm text-muted-foreground",
                    d.draft.description.trim() ? "mt-1.5" : "mt-0.5",
                  )}
                >
                  <AccessSentence
                    name={agent.displayName}
                    env={env}
                    onOpen={openAccess}
                  />
                </p>
                {d.draft.tags.length > 0 && (
                  <ul aria-label="Tags" className="mt-2 flex flex-wrap gap-1">
                    {d.draft.tags.map((tag) => (
                      <li key={tag}>
                        <button
                          type="button"
                          onClick={() => {
                            setEditingAbout(true);
                            focusField(id("tags"));
                          }}
                          className="cursor-pointer rounded-md bg-muted px-1.5 py-0.5 text-xs text-muted-foreground transition-colors outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50"
                        >
                          {tag}
                        </button>
                      </li>
                    ))}
                  </ul>
                )}
                {attention && (
                  <p
                    id={`${agent.agentDid}-status-note`}
                    data-testid="agent-status-note"
                    className="mt-0.5 text-sm text-muted-foreground"
                  >
                    {attention}
                  </p>
                )}
              </>
            )}
          </div>
        </div>
      </header>
      {!draftMode && (
        <AgentSummaryCards deployment={deployment} agentDid={agent.agentDid} />
      )}

      <Unfold
        open={Boolean(draftMode || editingAbout || errors.displayName)}
        id={id("about")}
      >
        <Group title="About">
          {!draftMode && (
            <FactRow label="Agent ID" mono>
              {agent.agentDid}
            </FactRow>
          )}
          <TextRow
            id={id("name")}
            label="Display name"
            value={d.draft.displayName}
            onChange={(v) => d.set("displayName", v)}
            error={errors.displayName}
          />
          <AreaRow
            id={id("description")}
            label="Description"
            description="One or two sentences, shown in the agent picker."
            value={d.draft.description}
            onChange={(v) => d.set("description", v)}
            rows={2}
          />
          <TagsRow
            id={id("tags")}
            label="Tags"
            value={d.draft.tags}
            onChange={(v) => d.set("tags", v)}
            suggestions={tagsInUse(deployment)}
          />
        </Group>
      </Unfold>
    </>
  );
}
