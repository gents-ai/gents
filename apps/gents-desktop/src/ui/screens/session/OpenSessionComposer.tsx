import { QuestionPanel } from "./QuestionPanel";
import { MorphProvider, useMorphCard } from "@/ui/lib/morph";
import { useComposerField } from "./composerField";
import { enterAsks, startsLine } from "@/ui/lib/sendKey";
import { acceptsEscape } from "@/ui/screens/activity-status";
import { AskedChip } from "./AskedChip";
import { useUnansweredQuestions } from "@/ui/hooks/useSessionQuestions";
import {
  useSelectedSessionFields,
  useSelectedSessionGoal,
} from "@/ui/hooks/useSelectedSession";
import { AttachmentTray, SentAttachments, useAttachmentDraft } from "./attachments";
import { composerActions } from "./composerActions";
import { ComposerActionsMenu } from "./ComposerActionsMenu";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type RefCallback,
} from "react";
import { useStore } from "zustand";
import {
  ArrowDown,
  Check,
  CornerUpRight,
  ListEnd,
  Pencil,
  Square,
  X,
} from "lucide-react";
import { Button } from "@gents/ui/components/button";
import { ComposerReasonBox, composerReason } from "./ComposerReason";
import { RichComposer } from "@gents/ui/conversation";
import { cn } from "@gents/ui/lib/utils";
import { useApp, useView } from "@/ui/app/AppContext";
import {
  useFolderOffered,
  useTurnInFlight,
  useSelectedNode,
} from "@/ui/hooks/useClient";
import { focusDraft, useDraftField, writeAttachments } from "@/hooks/draftStore";
import { agentOf } from "@/ui/lib/agents";
import { placeholderFor } from "@/ui/lib/send-status";
import { SelectedChatFolder } from "@/ui/screens/ChatFolderPicker";
import { LoadingStatus } from "@/ui/screens/LoadingStatus";
import { SelectedPendingTray, useSessionQueue } from "@/ui/screens/PendingTray";
import { ReplyingTo } from "@/ui/screens/ReplyingTo";
import { Goal, GoalUnavailable } from "@/ui/screens/SessionHeader";
import { goalShown } from "@/hooks/goalState";
import { useMentionMenu } from "@/ui/screens/useMentionMenu";
import { useSlashMenu } from "@/ui/screens/useSlashMenu";
import {
  ComposerFooter,
  SessionSubmissionStatus,
  presentedComposerSendStatus,
} from "./composerParts";
import { ComposerEditContext, lastEditable, useComposerEditing } from "./composerEdit";
import { sentMessages, useComposerHistory } from "./composerHistory";
import { selectedIn } from "@/ui/hooks/useSelectedSession";
import { GoalChip, goalCommand, goalIsEditable, useGoalMode } from "./goalMode";
import { useComposerPress } from "./useComposerPress";
import { GOAL_COMMAND, useComposerSend } from "./useComposerSend";
import {
  composerAction,
  type interruptControl,
  type TurnIdentity,
} from "@/hooks/turnControl";
import { useFollowUp, useSendKey } from "@/ui/preferences";
import { GoalDeliveryFeedback } from "./GoalDeliveryFeedback";
import { WorkflowStrip } from "@/ui/screens/WorkflowsSurface";
import { ChatDeliveryFeedback } from "./ChatDeliveryFeedback";
import { SelectedAccessMode } from "./AccessModeChip";
import { ModelChip } from "./ModelChip";
import { ActiveNodeLabel } from "@/ui/app/ActiveNodeLabel";
import { chipSkills, withSkillLines } from "@/ui/lib/skillLines";

/* the one card the composer box and the question panel share (morph.css) */
const CARD = "[view-transition-class:morph-card]";

const actionLabels = {
  send: "Send",
  steer: "Steer",
  queue: "Queue",
  stop: "Stop",
  stopping: "Stopping…",
};

export function OpenSessionComposer({
  roomRef,
  atBottom,
  toBottom,
  control,
  owner,
  stop,
  running,
  agentDid,
}: {
  roomRef: RefCallback<HTMLDivElement>;
  atBottom: boolean;
  toBottom: () => void;
  control: ReturnType<typeof interruptControl>;
  owner: TurnIdentity | null;
  stop: () => void;
  running: boolean;
  agentDid: string | null;
}) {
  const shown = goalShown(useSelectedSessionGoal());
  const current = shown.kind === "goal" && shown.current ? shown.goal : null;
  const { drafts, stores, actions } = useApp();
  const activityStatus = useView((view) => view.shellProjection.activityStatus);
  const sendStatus = useView((view) => view.shellProjection.nonEmptyContentSendStatus);
  const loadingStatus = useView((view) => view.loadingStatus);
  const sending = stores.chat.use.sending();
  const inFlight = useTurnInFlight();
  const deployment = useSelectedNode();
  const {
    draft,
    setDraft,
    send,
    setGoal,
    error: sendError,
  } = useComposerSend(agentDid);
  const textarea = useRef<HTMLDivElement | null>(null);
  const attachmentRoot = useRef<HTMLDivElement | null>(null);
  const { queue, onEdit } = useSessionQueue();
  const agent = agentOf(deployment, agentDid);
  const editSlash = useSlashMenu(
    deployment?.skills ?? [],
    deployment?.contexts.find((c) => c.context_id === agent?.contextId),
    [],
    () => {},
  );
  const edit = useComposerEditing({
    queue,
    onEdit,
    setDraft,
    send,
    textarea,
    commands: editSlash.names,
  });
  const editing = edit.editing;
  const editContext = useMemo(
    () => ({ editingDocId: editing?.docId ?? null, begin: edit.begin }),
    [editing?.docId, edit.begin],
  );
  const sessionId = stores.selection.use.sessionId();
  const nodeDid = stores.selection.use.nodeDid();
  const goalMode = useGoalMode({
    draft,
    setDraft,
    onSet: setGoal,
    onEdit: sessionId
      ? (objective) =>
          actions.controlGoal(sessionId, { kind: "edit", objective, tokenBudget: null })
      : undefined,
  });
  const slash = useSlashMenu(
    deployment?.skills ?? [],
    deployment?.contexts.find((c) => c.context_id === agent?.contextId),
    [goalCommand(shown, inFlight)],
    () =>
      current && goalIsEditable(current)
        ? goalMode.edit(current.objective)
        : goalMode.create(),
  );
  const mention = useMentionMenu(deployment?.nodeDid ?? null, sessionId);
  const commands = editing ? editSlash : slash;
  const chipKinds = useMemo(
    () => ({ ...commands.chipKinds, ...mention.chipKinds }),
    [commands.chipKinds, mention.chipKinds],
  );
  const history = useComposerHistory({
    field: slash.field,
    sent: () => {
      /* the message the transcript draws as just sent, until the read holds it */
      const turn = stores.chat.getState().optimisticPendingTurn;
      return sentMessages(
        selectedIn(stores.session.getState(), {
          selectedSessionId: sessionId,
          selectedNodeDid: nodeDid,
        })?.timelineItems ?? [],
        turn &&
          (!turn.nodeDid || turn.nodeDid === nodeDid) &&
          turn.sessionId === sessionId
          ? turn
          : null,
      );
    },
    kinds: chipKinds,
  });

  /* a session that never takes this app's messages says so before anything is typed */
  const readOnly =
    sendStatus.kind === "disabled" && sendStatus.reason === "sessionNotOwned"
      ? sendStatus.hint
      : null;
  /* a message behind a running turn goes the way the setting says, and the
     modified Enter sends that one message the other way */
  const followUp = useFollowUp();
  const sendKey = useSendKey();
  const composerField = useComposerField();
  const turnRunning = sendStatus.kind === "queue";
  const stopping = control === "stopping";
  const blocked = sendStatus.kind === "disabled" && !inFlight;
  const covered = blocked && loadingStatus !== null;
  /* what nothing typed could get past stands in the input's place */
  const reason =
    blocked && !covered ? composerReason(deployment, agentDid, sendStatus) : null;
  const inputHidden = covered || (!!reason && !editing);
  /* an open question takes the composer's place until it is answered, or
     until the person chooses to write instead; a new question asks again */
  const questionScope = useSelectedSessionFields((session) =>
    session?.nodeDid
      ? { nodeDid: session.nodeDid, sessionId: session.sessionId }
      : null,
  );
  const questions = useUnansweredQuestions(questionScope);
  const questionsKey = questions.map((q) => q.itemId).join(" ");
  const [typingFor, setTypingFor] = useState<string | null>(null);
  const [folderOpen, setFolderOpen] = useState(false);
  const folderOffered = useFolderOffered();
  /* a question that arrives while the person writes waits beside the
     composer, so it neither hides their draft nor reads their next key as a
     pick; the composer still holds the focus while this renders */
  const [askedKey, setAskedKey] = useState(questionsKey);
  if (askedKey !== questionsKey) {
    setAskedKey(questionsKey);
    const shown = askedKey !== "" && typingFor !== askedKey && !editing;
    const writing =
      draft.trim() !== "" || !!attachmentRoot.current?.contains(document.activeElement);
    if (questionsKey && !shown && writing) setTypingFor(questionsKey);
  }
  const asking = questions.length > 0 && typingFor !== questionsKey && !editing;
  /* the composer box and the question panel are one card, so a question
     arriving or leaving morphs one into the other */
  const card = useMorphCard();
  const [shownAsking, setShownAsking] = useState(asking);
  useEffect(() => {
    if (shownAsking !== asking) card.morph(() => setShownAsking(asking));
  }, [asking, shownAsking, card]);
  const cardPart = card.part("card");
  const composerRef = useCallback(
    (element: HTMLDivElement | null) => {
      attachmentRoot.current = element;
      return cardPart(element);
    },
    [cardPart],
  );
  const draftKey = useView((view) => view.draftKey);
  const [field, setField] = useDraftField(drafts, draftKey);
  const leaveHistory = history.leave;
  const isEditing = !!editing;
  useEffect(() => leaveHistory(), [draftKey, isEditing, leaveHistory]);
  /* a phone opens a session to read it: the keyboard stays down until the
     person taps the field, as other chat apps behave; a narrow window with a
     pointer still focuses the composer */
  const cancelDrop = useRef<(() => void) | null>(null);
  const keepFocus = () => cancelDrop.current?.();
  useLayoutEffect(() => {
    if (!window.matchMedia("(max-width: 767px) and (pointer: coarse)").matches) return;
    const field = textarea.current;
    const drop = () => {
      if (field?.contains(document.activeElement)) {
        (document.activeElement as HTMLElement | null)?.blur();
      }
    };
    const frame = window.requestAnimationFrame(drop);
    const later = window.setTimeout(drop, 250);
    const cancel = () => {
      window.cancelAnimationFrame(frame);
      window.clearTimeout(later);
      cancelDrop.current = null;
    };
    cancelDrop.current = cancel;
    return cancel;
  }, [draftKey]);
  const focusRequested = useStore(drafts, (state) => state.focus === draftKey);
  useEffect(() => {
    if (!focusRequested || blocked) return;
    cancelDrop.current?.();
    focusDraft(drafts, null);
    textarea.current?.focus();
  }, [focusRequested, blocked, drafts]);

  const attachments = useAttachmentDraft(
    attachmentRoot,
    blocked || readOnly !== null || isEditing,
    textarea,
  );
  const editAttachmentKey = `${draftKey}:queued-edit:${editing?.docId ?? "none"}`;
  const editAttachments = useAttachmentDraft(
    attachmentRoot,
    !editing || edit.saving || blocked || readOnly !== null,
    textarea,
    editAttachmentKey,
  );
  useEffect(() => {
    if (!isEditing) return;
    return () => writeAttachments(drafts, editAttachmentKey, () => []);
  }, [drafts, editAttachmentKey, isEditing]);
  const activeAttachments = editing ? editAttachments : attachments;
  const editAttachmentLimit =
    editing &&
    (editing.attachments?.length ?? 0) -
      editing.removedAttachments.length +
      editAttachments.items.filter((item) => !item.error).length >
      4;
  const addedAttachments = () =>
    editAttachments.items.flatMap((item) => (item.content ? [item.content] : []));
  const cancelEdit = () => void edit.cancel(addedAttachments());

  const status = presentedComposerSendStatus(
    draft,
    sendStatus,
    attachments.hasAttachments,
  );

  const rawGoal = !editing && !goalMode.mode && GOAL_COMMAND.test(draft);
  const settingGoal = !!goalMode.mode || rawGoal;
  const ordinary = !editing && !settingGoal && !shownAsking;
  const actionFor = (preferSteer: boolean) =>
    composerAction(
      ordinary ? control : "hidden",
      running,
      turnRunning && !sending && (draft.trim() !== "" || attachments.hasAttachments),
      preferSteer,
    );
  const action = actionFor(followUp === "steer");
  const press = useComposerPress(owner, action, actionLabels[action]);
  const turnKey = JSON.stringify(owner);
  const delivery = action === "queue" || action === "steer" ? action : undefined;
  const other = actionFor(followUp !== "steer");
  const alternate =
    other !== action && (other === "queue" || other === "steer") ? other : null;
  const sendAlternate = () => {
    if (alternate && !activeAttachments.pending)
      void send(draft, undefined, alternate, slash.prepare(draft));
  };
  const addActions = composerActions({
    attach: {
      run: activeAttachments.pick,
      disabled: blocked || readOnly !== null || (!!editing && edit.saving),
    },
    folder: folderOffered ? () => setFolderOpen(true) : null,
  });

  if (alternate)
    addActions.push({
      id: "alternate",
      label: alternate === "queue" ? "Queue for later" : "Steer this turn",
      icon: alternate === "queue" ? ListEnd : CornerUpRight,
      disabled: activeAttachments.pending,
      run: sendAlternate,
    });
  if (delivery && control === "available")
    addActions.push({
      id: "stop",
      label: "Stop current turn",
      icon: Square,
      run: stop,
    });

  const onKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (startsLine(event, sendKey, commands.field)) return;
    if (editing) {
      if (event.key === "Escape") {
        event.preventDefault();
        cancelEdit();
      }
      if (
        editing.reached &&
        event.key === "Enter" &&
        !event.shiftKey &&
        !event.nativeEvent.isComposing
      )
        event.preventDefault();
      return;
    }
    goalMode.onKeyDown(event);
    if (event.defaultPrevented || goalMode.mode) return;
    const empty = draft === "" && !attachments.hasAttachments;
    if (event.key === "ArrowUp" && empty) {
      const last = lastEditable(queue);
      if (last) {
        event.preventDefault();
        edit.begin(last);
        return;
      }
    }
    if (history.onKeyDown(event, empty)) return;
    if (
      event.key === "Escape" &&
      control !== "hidden" &&
      acceptsEscape(
        event.defaultPrevented,
        event.nativeEvent.isComposing,
        event.altKey || event.ctrlKey || event.metaKey || event.shiftKey,
        event.repeat,
      )
    ) {
      event.preventDefault();
      event.stopPropagation();
      if (!stopping) stop();
      return;
    }
    if (!event.defaultPrevented && alternate && enterAsks(event, sendKey) === "other") {
      event.preventDefault();
      sendAlternate();
    }
  };

  /* core ends the turn and keeps a person's waiting messages, which then start
     the next one */
  const waiting = queue?.filter((entry) => entry.editable || entry.steerable).length;
  const stopKeeps = waiting
    ? `Your waiting ${waiting === 1 ? "message" : "messages"} will still be sent.`
    : undefined;
  const stopButton = control !== "hidden" && (
    <Button
      key={turnKey}
      type="button"
      variant="outline"
      size="sm"
      aria-label={stopping ? "Stopping…" : "Stop"}
      aria-keyshortcuts="Escape"
      aria-description={stopKeeps}
      title={`Stop current turn (Esc)${stopKeeps ? `. ${stopKeeps}` : ""}`}
      disabled={stopping}
      onClick={stop}
    >
      <Square className="size-3 fill-current" />
      <span className="inline-grid">
        <span className="invisible col-start-1 row-start-1" aria-hidden="true">
          Stopping…
        </span>
        <span className="col-start-1 row-start-1" aria-live="polite">
          {stopping ? "Stopping…" : "Stop"}
        </span>
      </span>
    </Button>
  );

  return (
    <div
      ref={roomRef}
      className="group/room sticky bottom-0 z-20 mt-auto bg-background pt-6 pb-6"
    >
      {sessionId && <WorkflowStrip sessionId={sessionId} />}
      {shown.kind === "unavailable" && (
        <GoalUnavailable label={shown.label} text={shown.text} />
      )}
      {shown.kind === "goal" && !shown.current && <Goal goal={shown.goal} stale />}
      {current && (
        <Goal
          goal={current}
          onEdit={() => {
            goalMode.edit(current.objective);
            textarea.current?.focus();
          }}
          onControl={
            sessionId
              ? (action) => void actions.controlGoal(sessionId, action).catch(() => {})
              : undefined
          }
        />
      )}
      <div
        aria-hidden
        className={cn(
          "pointer-events-none absolute inset-x-0 bottom-full h-8 bg-linear-to-t/srgb from-background to-transparent transition-opacity duration-200",
          atBottom ? "opacity-0" : "opacity-100",
        )}
      />
      {!atBottom && (
        <Button
          variant="raised"
          size="icon-sm"
          aria-label="Back to bottom"
          onClick={toBottom}
          className="absolute top-0 left-1/2 z-10 -translate-x-1/2 -translate-y-1/2 rounded-full shadow-md"
        >
          <ArrowDown />
        </Button>
      )}
      {!covered && <LoadingStatus />}
      <ComposerEditContext.Provider value={editContext}>
        <SelectedPendingTray stopping={stopping} />
      </ComposerEditContext.Provider>
      <GoalDeliveryFeedback />
      <ChatDeliveryFeedback />
      {shownAsking && (
        <div ref={cardPart} className={CARD}>
          <MorphProvider value={card}>
            <QuestionPanel
              items={questions}
              onTypeInstead={() => setTypingFor(questionsKey)}
            />
          </MorphProvider>
        </div>
      )}
      {!shownAsking && questions.length > 0 && (
        <AskedChip item={questions[0]!} onAnswer={() => setTypingFor(null)} />
      )}
      <div
        data-testid="composer"
        hidden={shownAsking || undefined}
        ref={composerRef}
        {...activeAttachments.dropProps}
        className={cn(
          "relative grid rounded-2xl",
          CARD,
          activeAttachments.over && "ring-2 ring-ring",
        )}
      >
        <input
          {...activeAttachments.fileInputProps}
          className="hidden"
          aria-label="Choose attachments"
        />
        <div
          inert={inputHidden ? true : undefined}
          className={cn("[grid-area:1/1]", inputHidden && "invisible")}
        >
          <RichComposer
            {...press}
            key={editing ? `edit ${editing.docId}` : draftKey}
            editorState={editing ? null : field}
            onEditorStateChange={editing ? undefined : setField}
            /* a size container, so a long name can't widen the row past the page */
            className="@container/composer text-foreground"
            fieldProps={{
              ...composerField,
              onPointerDownCapture: keepFocus,
              onInputCapture: keepFocus,
              onCompositionStartCapture: keepFocus,
            }}
            value={editing ? editing.text : draft}
            onChange={editing ? edit.setText : setDraft}
            onSend={
              editing
                ? (text) => {
                    const skills = [
                      ...new Set([
                        ...editing.skills,
                        ...chipSkills(
                          editSlash.field.current?.parts() ?? [],
                          editSlash.names,
                        ),
                      ]),
                    ];
                    const prepared = withSkillLines(text, skills);
                    void (editing.reached
                      ? edit.sendAsNew(text, addedAttachments(), prepared)
                      : edit.save(text, addedAttachments(), prepared, skills));
                  }
                : goalMode.mode
                  ? (text) => void goalMode.submit(text)
                  : (text) => send(text, undefined, delivery, slash.prepare(text))
            }
            models={[]}
            leading={
              <>
                <ComposerActionsMenu key={turnKey} actions={addActions} />
                {!inputHidden && (
                  <ModelChip deployment={deployment} agentDid={agentDid} />
                )}
              </>
            }
            /* what the field counts as something to send besides its text:
               a queued message's kept skills are, as core takes a message of
               skills alone */
            hasAttachments={
              editing
                ? (editing.attachments?.length ?? 0) >
                    editing.removedAttachments.length ||
                  editing.capturedContext.length > 0 ||
                  editing.skills.length > 0 ||
                  editAttachments.hasAttachments
                : attachments.hasAttachments
            }
            submitDisabled={
              activeAttachments.pending ||
              !!editAttachmentLimit ||
              (rawGoal && inFlight)
            }
            onPaste={activeAttachments.onPaste}
            disabled={!editing && blocked}
            above={
              editing ? (
                <>
                  <EditingChip reached={editing.reached} onCancel={cancelEdit} />
                  <SentAttachments
                    items={editing.attachments}
                    requestId={editing.requestId}
                    removed={editing.removedAttachments}
                    onRemove={edit.removeAttachment}
                  />
                  <AttachmentTray
                    items={editAttachments.items}
                    remove={editAttachments.remove}
                    error={
                      editAttachmentLimit
                        ? "Attach up to 4 files"
                        : editAttachments.error
                    }
                  />
                  <div className="flex flex-wrap gap-2 px-3 pt-2">
                    {editing.skills.map((skill) => (
                      <Button
                        key={skill}
                        type="button"
                        size="sm"
                        variant="outline"
                        onClick={() => edit.removeSkill(skill)}
                        aria-label={`Remove skill ${skill}`}
                      >
                        /{skill}
                        <X />
                      </Button>
                    ))}
                    {editing.capturedContext.map((capture, index) => (
                      <Button
                        key={`${index}:${capture.uri ?? capture.kind}`}
                        type="button"
                        size="sm"
                        variant="outline"
                        onClick={() => edit.removeCapture(index)}
                        aria-label={`Remove context ${capture.uri ?? capture.terminalName ?? capture.kind}`}
                      >
                        {capture.uri ?? capture.terminalName ?? capture.kind}
                        <X />
                      </Button>
                    ))}
                  </div>
                </>
              ) : goalMode.mode ? (
                <GoalChip
                  editing={goalMode.mode === "edit"}
                  onCancel={goalMode.leave}
                />
              ) : (
                <>
                  {history.position && (
                    <p
                      role="status"
                      data-testid="composer-history"
                      className="px-3 pt-2 text-xs text-muted-foreground"
                    >
                      History {history.position.index}/{history.position.total}
                    </p>
                  )}
                  <ReplyingTo />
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
            onKeyDown={onKeyDown}
            onPartsChange={editing ? undefined : history.onPartsChange}
            fieldRef={textarea}
            commands={commands.names}
            composerRef={commands.field}
            commandsAt="word"
            chipKinds={chipKinds}
            triggers={goalMode.mode ? undefined : [commands.trigger, mention.trigger]}
            clearable={!editing}
            submitLabel={
              editing
                ? editing.reached
                  ? "Send as a new message"
                  : "Save"
                : goalMode.mode === "edit"
                  ? "Save Goal"
                  : settingGoal
                    ? "Set Goal"
                    : actionLabels[action]
            }
            submitIcon={
              editing && !editing.reached ? (
                <Check />
              ) : delivery === "steer" ? (
                <CornerUpRight />
              ) : delivery === "queue" ? (
                <ListEnd />
              ) : undefined
            }
            sending={
              editing
                ? edit.saving
                : action === "stop" ||
                  action === "stopping" ||
                  sending ||
                  (inFlight && !turnRunning)
            }
            onStop={action === "stop" ? stop : undefined}
            placeholder={
              editing
                ? "Edit the message"
                : goalMode.mode
                  ? "Describe the Goal"
                  : inFlight
                    ? "Ask anything"
                    : readOnly
                      ? readOnly
                      : placeholderFor(status, "Ask anything")
            }
          />
        </div>
        {covered && <LoadingStatus overlay />}
        {reason && !editing && (
          <ComposerReasonBox reason={reason} deployment={deployment} />
        )}
      </div>
      {edit.error && (
        <p role="alert" className="mt-2 text-xs text-destructive">
          {edit.error}
        </p>
      )}
      {sendError && (
        <p role="alert" className="mt-2 text-xs text-destructive">
          {sendError}
        </p>
      )}
      <ComposerFooter
        folder={
          <>
            <ActiveNodeLabel composer />
            <SelectedChatFolder open={folderOpen} onOpenChange={setFolderOpen} />
            <SelectedAccessMode deployment={deployment} agentDid={agentDid} />
          </>
        }
        status={
          (shownAsking || settingGoal) && stopButton ? (
            stopButton
          ) : reason ? null : (
            <>
              {action === "stop" && stopKeeps && (
                /* only for someone about to press Stop */
                <span className="hidden text-xs text-muted-foreground group-has-[button[aria-label=Stop]:is(:hover,:focus-visible)]/room:inline">
                  Stop ends this turn. {stopKeeps}
                </span>
              )}
              <SessionSubmissionStatus
                activityStatus={
                  turnRunning && inFlight && (atBottom || stopping)
                    ? null
                    : activityStatus
                }
                refresh={loadingStatus?.quiet ? loadingStatus : null}
                hint={
                  status.kind === "disabled" &&
                  !inFlight &&
                  !covered &&
                  (draft.trim() !== "" || attachments.hasAttachments)
                    ? status.hint
                    : null
                }
              />
            </>
          )
        }
      />
    </div>
  );
}

function EditingChip({
  reached,
  onCancel,
}: {
  reached: boolean;
  onCancel: () => void;
}) {
  return (
    <div
      className="flex items-center gap-2 px-2 pt-2"
      data-testid="editing-message"
      data-reached={reached || undefined}
    >
      <span className="inline-flex h-6 items-center gap-1.5 rounded-full border border-border bg-background pr-1 pl-2 text-xs text-muted-foreground">
        <Pencil className="size-3 shrink-0" />
        <span className="text-foreground">
          {reached ? "Already reached the agent" : "Editing message"}
        </span>
        <button
          type="button"
          aria-label={reached ? "Keep as a draft" : "Cancel editing"}
          title={reached ? "Keep as a draft (Esc)" : "Cancel (Esc)"}
          onClick={onCancel}
          className="grid size-4 cursor-pointer place-items-center rounded-full hover:bg-accent hover:text-foreground"
        >
          <X className="size-3" />
        </button>
      </span>
      {reached && (
        <span className="text-xs text-muted-foreground">
          Send it as a new message, or keep it as a draft
        </span>
      )}
    </div>
  );
}
