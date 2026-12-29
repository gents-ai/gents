import type { NodeView } from "@/hooks/fleetStore";
import { deleteBlocker } from "./dependents";
import { useRef, useState } from "react";
import type { AgentContext, AgentView } from "@source-inc/gents-desktop-client";
import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@gents/ui/components/alert-dialog";
import { Button } from "@gents/ui/components/button";
import type { AccessPart } from "@/ui/screens/parts";
import { DraftActions } from "./editors";
import { focusFirstProblem, newId, useDraft } from "./draft";
import { ConfirmDelete, DeleteButton } from "./ListDetail";
import { useApp } from "@/ui/app/AppContext";
import {
  contextFields,
  EMPTY,
  FIELD_ORDER,
  isNew,
  listNames,
  nameOf,
  problems,
  usersOf,
  type Draft,
  type DraftMode,
  type SaveIntent,
} from "./behaviorDraft";
import { contextOutcome, writeAgentDraft } from "./behaviorSave";
import { AgentAbout } from "./BehaviorAbout";
import { AgentContextFrame } from "./BehaviorContext";
import { AgentModel } from "./BehaviorModel";
import { AgentRefSheets, useAgentRefSheets } from "./BehaviorReferenceSheets";

export function AgentEditor({
  deployment,
  agent,
  draft: draftMode,
  embedded = false,
}: {
  deployment: NodeView;
  agent: AgentView;
  draft?: DraftMode;
  embedded?: boolean;
}) {
  const { changeConfig, provisionAgentIdentity } = useApp().actions;
  const pendingIdentity = useRef<Awaited<
    ReturnType<typeof provisionAgentIdentity>
  > | null>(null);
  const base = {
    name: "agent" as const,
    nodeDid: deployment.nodeDid,
    section: "agents",
  };
  const context: AgentContext | null =
    deployment.contexts.find((c) => c.context_id === agent.contextId) ?? null;
  const saved: Draft = {
    displayName: agent.displayName,
    description: agent.description ?? "",
    tags: agent.tags ?? [],
    contextChoice: draftMode ? EMPTY : (agent.contextId ?? ""),
    contextName: "",
    copiedFrom: "",
    ...contextFields(context),
    inferenceProfileId: agent.inferenceProfileId ?? "",
    requestWorkers: agent.requestWorkers == null ? "" : String(agent.requestWorkers),
    waitCap: agent.waitCap == null ? "" : String(agent.waitCap),
  };
  const [confirmUnused, setConfirmUnused] = useState<AgentContext | null>(null);
  const sheets = useAgentRefSheets();
  const { setConfigure } = sheets;
  /* name, description and tags show in the header; their fields open
     under it on Edit, and always for an agent being made */
  const [editingAbout, setEditingAbout] = useState(false);
  const pendingContextId = useRef<string | null>(null);
  const d = useDraft(
    saved,
    async (next, intent) => {
      const want = (intent ?? {}) as SaveIntent;
      const written = await writeAgentDraft({
        changeConfig,
        identity: async () => {
          if (agent.creationNonce)
            return { agent_did: agent.agentDid, creation_nonce: agent.creationNonce };
          return (pendingIdentity.current ??= await provisionAgentIdentity(
            deployment.nodeDid,
          ));
        },
        deployment,
        agent,
        next,
        asCopy: Boolean(want.copy),
        draftMode,
        newContextId: () => (pendingContextId.current ??= newId("ctx")),
      });
      if (written.creating) pendingContextId.current = null;
      const { said, unused } = contextOutcome(deployment, agent, context, written);
      if (!said.length) return undefined;
      return {
        savedToast: `Saved. ${said.join(" ")}`,
        savedAction: unused
          ? { label: "Delete it", onClick: () => setConfirmUnused(unused) }
          : undefined,
      };
    },
    {
      isNew: draftMode !== undefined,
      problems: (next) => problems(deployment, next, draftMode !== undefined),
    },
  );
  const id = (f: string) => `${agent.agentDid}-${f}`;
  const errors = d.problems;
  const finish = async (intent: SaveIntent) => {
    const ok = await d.save(intent);
    if (ok && draftMode)
      draftMode.onSaved(pendingIdentity.current?.agent_did ?? agent.agentDid);
  };
  const fields = Object.fromEntries(
    FIELD_ORDER.map(([field, slug]) => [field, id(slug)]),
  );
  const save = (intent: SaveIntent = {}): void | Promise<void> => {
    if (focusFirstProblem(errors, fields)) return;
    if (sharedEdit) {
      setPendingIntent(intent);
      setConfirmShared(true);
      return;
    }
    return finish(intent);
  };

  const creating = isNew(d.draft.contextChoice);
  const selected = creating
    ? null
    : (deployment.contexts.find((c) => c.context_id === d.draft.contextChoice) ?? null);
  const others = selected
    ? usersOf(deployment, selected.context_id).filter(
        (b) => b.agentDid !== agent.agentDid,
      )
    : [];
  const [confirmShared, setConfirmShared] = useState(false);
  const [pendingIntent, setPendingIntent] = useState<SaveIntent>({});
  const [switching, setSwitching] = useState(false);
  const shared = others.length > 0;
  const sharedEdit =
    selected !== null &&
    shared &&
    JSON.stringify(contextFields(selected)) !==
      JSON.stringify({
        systemPrompt: d.draft.systemPrompt,
        toolsId: d.draft.toolsId,
        compactionId: d.draft.compactionId,
        skillIds: d.draft.skillIds,
      });
  const usersByContext = new Map<string, AgentView[]>();
  for (const b of deployment.agents) {
    if (!b.contextId) continue;
    const list = usersByContext.get(b.contextId);
    if (list) list.push(b);
    else usersByContext.set(b.contextId, [b]);
  }
  const sharedWith = listNames(others.map((b) => b.displayName));
  const soleContext =
    context &&
    (usersByContext.get(context.context_id) ?? []).every(
      (b) => b.agentDid === agent.agentDid,
    )
      ? context
      : null;
  /* the sentence's parts are set in the agent's Tools; with none chosen, the
     Tools row is where to choose or make one */
  const openAccess = (part: AccessPart) => {
    const toolsId = d.draft.toolsId;
    if (toolsId && deployment.tools.some((t) => t.tools_id === toolsId)) {
      setConfigure({
        kind: "tools",
        id: toolsId,
        focus: part === "network" ? "tools-bash-network" : `${toolsId}-${part}`,
      });
      return;
    }
    document.getElementById(id("tools"))?.scrollIntoView({ block: "center" });
  };
  return (
    <>
      <AgentAbout
        deployment={deployment}
        agent={agent}
        draftMode={draftMode}
        d={d}
        id={id}
        editingAbout={editingAbout}
        setEditingAbout={setEditingAbout}
        openAccess={openAccess}
      />

      <AgentContextFrame
        deployment={deployment}
        agent={agent}
        base={base}
        d={d}
        id={id}
        sheets={sheets}
        selected={selected}
        others={others}
        usersByContext={usersByContext}
        switching={switching}
        setSwitching={setSwitching}
      />

      <AgentModel deployment={deployment} d={d} id={id} sheets={sheets} />
      <AgentRefSheets deployment={deployment} base={base} sheets={sheets} />

      <AlertDialog open={confirmShared} onOpenChange={setConfirmShared}>
        <AlertDialogContent className="sm:max-w-lg">
          <AlertDialogHeader>
            <AlertDialogTitle>This also changes {sharedWith}</AlertDialogTitle>
            <AlertDialogDescription>
              {agent.displayName} shares its instructions and tools with {sharedWith}.
              Save the change for {others.length === 1 ? "both" : "all of them"}, or
              give {agent.displayName} its own copy and leave the others as they are.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <Button
              variant="outline"
              onClick={() => {
                setConfirmShared(false);
                void finish({ ...pendingIntent, copy: true });
              }}
            >
              Save as its own copy
            </Button>
            <Button
              variant="brand"
              onClick={() => {
                setConfirmShared(false);
                void finish(pendingIntent);
              }}
            >
              {others.length === 1
                ? "Save for both"
                : `Save for all ${others.length + 1}`}
            </Button>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
      {confirmUnused && (
        <ConfirmDelete
          label={nameOf(confirmUnused)}
          noun="context"
          open
          onOpenChange={(open) => {
            if (!open) setConfirmUnused(null);
          }}
          blocked={deleteBlocker(deployment, "context", confirmUnused.context_id)}
          onDelete={() =>
            changeConfig("deleteContextConfig", {
              contextId: confirmUnused.context_id,
              nodeDid: deployment.nodeDid,
            })
          }
        />
      )}
      <DraftActions
        draft={d}
        fields={fields}
        saveLabel={draftMode ? "Create" : undefined}
        onSave={() => save()}
        onCancel={() => {
          setSwitching(false);
          if (draftMode) {
            draftMode.onCancel();
            return;
          }
          d.reset();
        }}
      />
      {!draftMode && !embedded && (
        <DeleteButton
          label={agent.displayName}
          blocked={deleteBlocker(deployment, "agent", agent.agentDid)}
          base={base}
          companion={
            soleContext
              ? {
                  label: `Also delete its instructions and tools (${nameOf(soleContext)})`,
                  onDelete: () =>
                    changeConfig("deleteContextConfig", {
                      contextId: soleContext.context_id,
                      nodeDid: deployment.nodeDid,
                    }),
                }
              : undefined
          }
          onDelete={() =>
            changeConfig("deleteAgentConfig", {
              agentDid: agent.agentDid,
              nodeDid: deployment.nodeDid,
            })
          }
        />
      )}
    </>
  );
}
