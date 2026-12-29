import { cn } from "@gents/ui/lib/utils";
import { useComposerField } from "./composerField";
import { startsLine } from "@/ui/lib/sendKey";
import { useSendKey } from "@/ui/preferences";
import { AttachmentTray, useAttachmentDraft } from "./attachments";
import { useMemo, useRef, useState } from "react";
import { composerActions } from "./composerActions";
import { ComposerActionsMenu } from "./ComposerActionsMenu";
import { ComposerReasonBox, composerReason } from "./ComposerReason";
import { ChevronDown } from "lucide-react";
import { RichComposer } from "@gents/ui/conversation";
import { useApp, useView } from "@/ui/app/AppContext";
import {
  useSelectedNode,
  useSelectedNodeDid,
  useFolderOffered,
} from "@/ui/hooks/useClient";
import { href, navigate } from "@/ui/lib/router";
import { NodeSwitcher } from "@/ui/app/NodeSwitcher";
import { useShownNodeCount } from "@/ui/lib/hidden";
import { messageOnItsWay, placeholderFor } from "@/ui/lib/send-status";
import { agentOf } from "@/ui/lib/agents";
import { ENGINEER_AGENT_TAG } from "@/ui/lib/engineer";
import { NodeAvatar, nodeAvatarOf } from "@/ui/screens/AgentAvatar";
import { NodeHoverCard } from "@/ui/screens/HoverCards";
import { AgentPicker } from "@/ui/screens/BehaviorPicker";
import { agentName } from "@/ui/screens/behavior";
import { SelectedChatFolder } from "@/ui/screens/ChatFolderPicker";
import { AccessSentence } from "@/ui/screens/parts";
import { useMentionMenu } from "@/ui/screens/useMentionMenu";
import { useSlashMenu } from "@/ui/screens/useSlashMenu";
import { GoalChip, goalCommand, useGoalMode } from "./goalMode";
import {
  ComposerFooter,
  SessionSubmissionStatus,
  presentedComposerSendStatus,
} from "./composerParts";
import { GOAL_COMMAND, useAgentChoice, useComposerSend } from "./useComposerSend";
import { useNextMessages } from "./useNextMessages";
import { nextTurns } from "@/ui/screens/pendingInputs";
import { PendingTray } from "@/ui/screens/PendingTray";
import { GoalDeliveryFeedback } from "./GoalDeliveryFeedback";
import { ChatDeliveryFeedback } from "./ChatDeliveryFeedback";
import { SelectedAccessMode } from "./AccessModeChip";
import { ModelChip } from "./ModelChip";
import { KeyTip } from "./KeyTip";
import { useDraftField } from "@/hooks/draftStore";

export function NewSession() {
  const selectedNodeDid = useSelectedNodeDid();
  const nodeCount = useShownNodeCount(selectedNodeDid);
  const deployment = useSelectedNode();
  const choice = useAgentChoice();
  const nodeName = deployment?.node.displayName ?? deployment?.label ?? "the agent";
  const env = deployment?.agentEnvironments.find((e) => e.agentDid === choice.agentDid);
  const chosenName = agentName(choice.agentDid, deployment);
  const engineer =
    agentOf(deployment, choice.agentDid)?.tags.includes(ENGINEER_AGENT_TAG) ?? false;
  return (
    <div
      key={selectedNodeDid ?? "new"}
      data-testid="session-screen"
      className="mx-auto grid min-h-full max-w-2xl content-center gap-6 px-page-gutter py-16 animate-in fade-in-0 slide-in-from-bottom-2 duration-300 ease-out fill-mode-both motion-reduce:animate-none"
    >
      <div className="flex items-start gap-3">
        {deployment ? (
          /* the node's card, as on every other node avatar */
          <NodeHoverCard deployment={deployment} side="bottom">
            <span className="block shrink-0 rounded-full">
              <NodeAvatar
                name={nodeName}
                {...nodeAvatarOf(deployment)}
                className="size-8"
              />
            </span>
          </NodeHoverCard>
        ) : (
          <NodeAvatar name={nodeName} className="size-8" />
        )}
        <div>
          <h1 className="font-heading text-lg font-medium text-heading">
            Start a new chat with{" "}
            {selectedNodeDid && nodeCount > 1 ? (
              <NodeSwitcher
                route={{ name: "session", sessionId: null }}
                current={selectedNodeDid}
                trigger={
                  <button
                    type="button"
                    title="Choose a node"
                    className="inline-flex cursor-pointer items-center gap-1 rounded-sm underline decoration-border underline-offset-4 outline-none hover:decoration-foreground focus-visible:ring-2 focus-visible:ring-ring"
                  />
                }
              >
                {nodeName}
                <ChevronDown aria-hidden className="size-4 opacity-50" />
              </NodeSwitcher>
            ) : (
              nodeName
            )}
          </h1>
          <p className="mt-1 text-sm text-muted-foreground">
            {engineer
              ? "The Engineer builds what you describe on this node: apps, automations and teams of agents. The first message creates the session."
              : "The first message creates the session automatically"}
          </p>
        </div>
      </div>
      <NewSessionComposer />
      {env && (
        <p className="text-xs text-muted-foreground">
          <AccessSentence name={chosenName} env={env} />
          {deployment && choice.agentDid && (
            <>
              {" "}
              <a
                href={href({
                  name: "agent",
                  nodeDid: deployment.nodeDid,
                  section: "agents",
                  item: choice.agentDid,
                })}
                className="underline decoration-border underline-offset-4 hover:text-foreground"
              >
                Configure
              </a>
            </>
          )}
        </p>
      )}
      <KeyTip />
    </div>
  );
}

function NewSessionComposer() {
  const { drafts, stores } = useApp();
  const draftKey = useView((view) => view.draftKey);
  const [field, setField] = useDraftField(drafts, draftKey);
  const activityStatus = useView((view) => view.shellProjection.activityStatus);
  const sendStatus = useView((view) => view.shellProjection.nonEmptyContentSendStatus);
  const sending = stores.chat.use.sending();
  const deployment = useSelectedNode();
  const nodeCount = useShownNodeCount(deployment?.nodeDid ?? null);
  const choice = useAgentChoice();
  const {
    draft,
    setDraft,
    send,
    sendAfter,
    sendNext,
    setGoal,
    error: sendError,
  } = useComposerSend(choice.agentDid);
  /* those behind the message that creates the session go along to it */
  const next = useNextMessages(
    sendStatus,
    sendError !== null,
    (message) => void sendNext(message),
  );
  const waiting = useMemo(() => nextTurns(next), [next]);
  const onItsWay = messageOnItsWay(sendStatus);
  const blocked = sendStatus.kind === "disabled" && !onItsWay;
  const attachmentRoot = useRef<HTMLDivElement | null>(null);
  const textarea = useRef<HTMLDivElement | null>(null);
  const attachments = useAttachmentDraft(attachmentRoot, blocked, textarea);
  const agent = agentOf(deployment, choice.agentDid);
  /* what nothing typed could get past stands in the input's place */
  const reason = composerReason(deployment, choice.agentDid, sendStatus);
  const picker = (
    <AgentPicker
      deployment={deployment}
      agentDid={choice.agentDid}
      onChange={choice.setPicked}
      /* with one node the heading offers no node menu, so adding one is
         offered here; with more, that menu has it */
      onAddNode={nodeCount === 1 ? () => navigate({ name: "nodeAdd" }) : undefined}
    />
  );
  const goalMode = useGoalMode({ draft, setDraft, onSet: setGoal });
  const sendKey = useSendKey();
  const composerField = useComposerField();
  const slash = useSlashMenu(
    deployment?.skills ?? [],
    deployment?.contexts.find((c) => c.context_id === agent?.contextId),
    [goalCommand(null, false)],
    goalMode.create,
  );
  const mention = useMentionMenu(deployment?.nodeDid ?? null, null);
  const chipKinds = useMemo(
    () => ({ ...slash.chipKinds, ...mention.chipKinds }),
    [slash.chipKinds, mention.chipKinds],
  );
  const [folderOpen, setFolderOpen] = useState(false);
  const folderOffered = useFolderOffered();
  const addActions = composerActions({
    attach: { run: attachments.pick, disabled: blocked },
    folder: folderOffered ? () => setFolderOpen(true) : null,
  });
  return (
    <div>
      <PendingTray queued={waiting} />
      <div
        data-testid="composer"
        ref={attachmentRoot}
        {...attachments.dropProps}
        className={cn("relative", attachments.over && "rounded-2xl ring-2 ring-ring")}
      >
        <input
          {...attachments.fileInputProps}
          className="hidden"
          aria-label="Choose attachments"
        />
        <div className="grid">
          <div
            inert={reason ? true : undefined}
            className={cn("[grid-area:1/1]", reason && "invisible")}
          >
            <RichComposer
              key={draftKey}
              editorState={field}
              onEditorStateChange={setField}
              /* a size container, so a long name can't widen the row past the page */
              className="@container/composer text-foreground"
              fieldProps={composerField}
              value={draft}
              onChange={setDraft}
              onSend={
                goalMode.mode
                  ? (text) => void goalMode.submit(text)
                  : (text) =>
                      onItsWay
                        ? sendAfter(text, slash.prepare(text))
                        : void send(text, undefined, undefined, slash.prepare(text))
              }
              models={[]}
              fieldRef={textarea}
              commands={slash.names}
              composerRef={slash.field}
              commandsAt="word"
              chipKinds={chipKinds}
              triggers={goalMode.mode ? undefined : [slash.trigger, mention.trigger]}
              hasAttachments={attachments.hasAttachments}
              submitDisabled={attachments.pending}
              onPaste={attachments.onPaste}
              disabled={blocked}
              above={
                goalMode.mode ? (
                  <GoalChip editing={false} onCancel={goalMode.leave} />
                ) : (
                  <>
                    {attachments.over && (
                      <p
                        role="status"
                        className="px-3 pt-2 text-xs text-muted-foreground"
                      >
                        Drop files to attach
                      </p>
                    )}
                    <AttachmentTray
                      items={attachments.items}
                      remove={attachments.remove}
                      error={attachments.error}
                    />
                  </>
                )
              }
              onKeyDown={(event) => {
                if (startsLine(event, sendKey, slash.field)) return;
                goalMode.onKeyDown(event);
              }}
              submitLabel={goalMode.mode ? "Set goal" : "Send"}
              leading={
                reason ? null : (
                  <>
                    <ComposerActionsMenu actions={addActions} />
                    {picker}
                    <ModelChip deployment={deployment} agentDid={choice.agentDid} />
                  </>
                )
              }
              sending={
                sending &&
                (!!goalMode.mode ||
                  GOAL_COMMAND.test(draft) ||
                  (draft.trim() === "" && !attachments.hasAttachments))
              }
              placeholder={
                goalMode.mode
                  ? "Describe the goal"
                  : placeholderFor(
                      presentedComposerSendStatus(
                        draft,
                        sendStatus,
                        attachments.hasAttachments,
                      ),
                      "Ask anything",
                    )
              }
            />
          </div>
          {reason && (
            <ComposerReasonBox
              reason={reason}
              deployment={deployment}
              leading={picker}
            />
          )}
        </div>
        <GoalDeliveryFeedback />
        <ChatDeliveryFeedback />
        {sendError && (
          <p role="alert" className="mt-2 text-xs text-destructive">
            {sendError}
          </p>
        )}
        <ComposerFooter
          folder={
            <>
              <SelectedChatFolder open={folderOpen} onOpenChange={setFolderOpen} />
              <SelectedAccessMode deployment={deployment} agentDid={choice.agentDid} />
            </>
          }
          status={
            reason ? null : <SessionSubmissionStatus activityStatus={activityStatus} />
          }
        />
      </div>
    </div>
  );
}
