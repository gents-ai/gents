import { dateAndTime, timeOfDay, useTimeFormat } from "@/ui/lib/times";
import {
  ContextReduction,
  TurnTargetItem,
  isRoutineTarget,
  readableReasoning,
} from "@source-inc/gents-desktop-chat";
import { SentAttachments } from "./session/attachments";
import {
  TranscriptSendFailure,
  useTranscriptSends,
} from "./session/ChatDeliveryFeedback";
import { chatDraftRequest } from "@/hooks/chatDrafts";
import { drawnInTranscript, type TranscriptSend } from "@/hooks/chatDeliveryView";
import { splitSkillLines } from "@/ui/lib/skillLines";
import {
  Fragment,
  createContext,
  memo,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { Copy } from "lucide-react";
import type {
  DerivedCancelCauseView,
  DesktopSessionSnapshot,
  RenderedTimelineItem,
} from "@source-inc/gents-desktop-client";
import { Badge } from "@gents/ui/components/badge";
import { Button } from "@gents/ui/components/button";
import { cn } from "@gents/ui/lib/utils";
import { AssistantMessage, UserMessage } from "@gents/ui/conversation";
import { failureText, stopSourceText } from "@/lib/reasonText";
import { Notice } from "@/ui/components/Notice";
import { SentText } from "./SkillChips";
import { outlineOf, sameOutline, type OutlineMessage } from "@/ui/lib/sessionOutline";
import { writtenText } from "@/ui/lib/skillLines";
import { useTranscriptList, type ReaderPlace } from "@/ui/lib/transcriptList";
import { FindBar } from "./session/FindBar";
import { useHeldRows } from "@/ui/lib/useHeldRows";
import { sequenceOf } from "@/ui/lib/transcriptRows";
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@gents/ui/components/collapsible";

import { ActivityLine } from "./Thinking";
import { CreditsRequiredNotice } from "./session/CreditsRequiredNotice";
import { activityStatus } from "./activity-status";
import { AgentInitials } from "./parts";
import { Markdown } from "./Markdown";
import { StreamText } from "./StreamText";
import {
  drawKey,
  drawKeys,
  holdLive,
  lingerSentTurn,
  noDrawKeys,
  requestOf,
  settledRows,
  keepKnownInputs,
  keepLiveReplies,
  arrivedReplies,
  noSeenReplies,
  type SeenReplies,
  withSentTurns,
  type DrawKeys,
  type HeldLive,
  type LocalTurn,
} from "./stream-reveal";
import { type Workers } from "./workers";
import {
  AutomatedInput,
  BackgroundResults,
  oneLine,
  UserInputWithState,
  pendingInputState,
  SentContext,
  unavailableReason,
} from "./TranscriptInputs";
import { type ParentWork } from "./parentWork";
import { useEditInBranch } from "./session/editInBranch";
import { CompactionMarker, DayMarker, dayOpenings } from "./TranscriptMarker";
import { Hint } from "./Hint";
import { WorkerActionsContext, type WorkerActions } from "./WorkerActions";

import {
  type BackgroundResult,
  groupTranscript,
  type TranscriptEntry,
} from "./transcript-groups";
import { copyText } from "@/ui/lib/clipboard";
import type { SessionScope } from "@/lib/recordedFiles";
import {
  changedTurns,
  sameChangedFiles,
  turnChanges,
  type ChangedFile,
} from "@/ui/lib/turnChanges";
import { duration } from "@/ui/lib/duration";
import { LONG_TURN_MS, turnsWorked } from "@/ui/lib/turnWorked";
import { changesView } from "./changes";
import { TurnChanges } from "./TurnChanges";
import { toastFailure } from "@/ui/lib/failure";
import { sessionViews } from "@/ui/app/sessionViews";
import { messagePlaces, usePlaceRequest } from "@/ui/app/messagePlaces";
import { createHeightLearner, guessHeight, type RowShape } from "@/ui/lib/rowHeights";
import { useApp, useView } from "@/ui/app/AppContext";
import {
  ActivityGroup,
  GroupStateContext,
  Reasoning,
  useGroupState,
} from "./ActivityGroup";

function FailedEarlier({ message }: { message: string }) {
  return (
    <Notice
      tone="destructive"
      title="An earlier attempt couldn't finish, and the session carried on"
      description={
        failureText(message) ?? "Something went wrong while the agent was answering."
      }
      details={message}
    />
  );
}

function copyActions(text: string | null | undefined) {
  return [
    {
      label: "Copy",
      icon: <Copy />,
      onClick: () => copyText(text ?? ""),
    },
  ];
}

type PersonInput = Extract<
  RenderedTimelineItem,
  { kind: "userMessage" | "pendingUserTurn" }
>;

/* the bridge sends an input whose text this device can't read without it,
   with the reason */
const unavailableOf = (item: PersonInput) =>
  item.kind === "userMessage" ? unavailableReason(item.reconstruction) : null;

/** A person's input: its text, skills and captured context, or why its
    text can't be shown. */
function InputText({ item }: { item: PersonInput }) {
  const unavailable = unavailableOf(item);
  if (unavailable)
    return (
      <span className="text-muted-foreground" data-testid="user-input-unavailable">
        {unavailable}
      </span>
    );
  return (
    <>
      {item.content?.trim() || item.selectedSkillIds?.length ? (
        <SentText content={item.content ?? ""} skills={item.selectedSkillIds} />
      ) : null}
      <SentContext items={item.capturedContext} />
    </>
  );
}

/* an input of only attachments: they show below, and a bubble would hold
   nothing; while it waits, a line says what it carries, under its state */
const onlyAttachments = (item: PersonInput) =>
  !unavailableOf(item) &&
  !item.content?.trim() &&
  !item.selectedSkillIds?.length &&
  !item.capturedContext?.length;

function AttachmentsOnly({ item }: { item: PersonInput }) {
  const count = item.attachments?.length ?? 0;
  return (
    <span className="text-muted-foreground">
      {count} {count === 1 ? "attachment" : "attachments"}
    </span>
  );
}

const ParentContext = createContext<ParentWork | null>(null);
const ReadOnlyContext = createContext<boolean>(false);
/* the saved replies that arrived while this transcript was drawn */
const ArrivedContext = createContext<ReadonlySet<string>>(new Set());

function keptSendItem({ draft }: TranscriptSend): RenderedTimelineItem {
  let request = null;
  try {
    request = chatDraftRequest(draft);
  } catch {}
  const sent = splitSkillLines(request?.content ?? "");
  return {
    kind: "pendingUserTurn",
    itemKey: `local:${draft.requestId}`,
    requestId: draft.requestId,
    content: sent.text,
    attachments: request?.attachments ?? [],
    selectedSkillIds: sent.skills,
    lifecycleState: "pending",
    foldedIntoRequestId: null,
    origin: null,
    createdAt:
      draft.composedAt === undefined ? null : new Date(draft.composedAt).toISOString(),
  };
}

/* how far below the view's top a place asked for lands, so the reader sees
   what led up to it */
const PLACE_OFFSET = 96;

/* the time a message was sent, with its date when that isn't today */
function messageTime(at: string) {
  const time = timeOfDay(at, { hour: "2-digit", minute: "2-digit" });
  const date = new Date(at);
  return date.toDateString() === new Date().toDateString()
    ? time
    : `${date.toLocaleDateString(undefined, { month: "short", day: "numeric" })} ${time}`;
}

/* when a message was sent, beside its actions: the time, with the date
   when it isn't today, and the full date and time on hover, with how long
   its turn worked; a long turn says that beside the time too */
function SentAt({
  at,
  worked,
  model,
}: {
  at: string;
  worked?: number;
  model?: string;
}) {
  useTimeFormat();
  const label = messageTime(at);
  const full = dateAndTime(at);
  const took = worked === undefined ? null : `Worked for ${duration(worked)}`;
  return (
    <>
      <Hint label={[full, took, model].filter(Boolean).join(" · ")}>
        <time dateTime={at} aria-label={model ? `${label} · ${model}` : undefined}>
          {label}
        </time>
      </Hint>
      {took && worked! > LONG_TURN_MS && <span> · {took}</span>}
    </>
  );
}

const sentAt = (at: string | null | undefined, worked?: number, model?: string) =>
  at && !Number.isNaN(Date.parse(at)) ? (
    <SentAt at={at} worked={worked} model={model} />
  ) : undefined;

function OwnInput({
  item,
  state,
  kept,
}: {
  item: Extract<RenderedTimelineItem, { kind: "userMessage" | "pendingUserTurn" }>;
  state: string | null;

  kept?: TranscriptSend;
}) {
  const readOnly = useContext(ReadOnlyContext);
  const branch = useEditInBranch(
    !readOnly && item.kind === "userMessage" ? item : null,
  );
  const sending = kept?.row === "sending";
  const failed = kept?.row === "failed" ? kept.draft : null;
  const bare = onlyAttachments(item);

  return (
    <div
      className={cn("transition-opacity duration-150", sending && "opacity-60")}
      aria-busy={sending || undefined}
    >
      {bare && !state ? (
        sending && (
          <span role="status" className="sr-only">
            Sending…
          </span>
        )
      ) : (
        <UserInputWithState
          content={bare ? <AttachmentsOnly item={item} /> : <InputText item={item} />}
          state={state}
          actions={
            unavailableOf(item) || bare
              ? false
              : [
                  ...copyActions(
                    writtenText(item.content ?? "", item.selectedSkillIds),
                  ),
                  ...(branch ? [branch] : []),
                ]
          }
          meta={
            item.kind === "userMessage" ? (
              sentAt(item.timestamp)
            ) : sending ? (
              <span role="status">Sending…</span>
            ) : undefined
          }
          pinActions={sending}
        />
      )}
      <SentAttachments
        items={item.attachments}

        requestId={kept ? null : item.requestId}
        messageKey={item.kind === "userMessage" ? item.itemKey : undefined}
      />
      {failed && <TranscriptSendFailure draft={failed} />}
    </div>
  );
}

const TranscriptItem = memo(function TranscriptItem({
  item,
  standIn,
  worked,
  model,
  background,
  workers,
  kept,
}: {
  item: RenderedTimelineItem;
  standIn?: boolean;
  kept?: TranscriptSend;
  /** how long the turn this item ends worked, in milliseconds */
  worked?: number;
  model?: string;
  background?: BackgroundResult[];
  workers?: Workers;
}) {
  const parentWork = useContext(ParentContext);
  switch (item.kind) {
    case "automatedInput":
      if (background)
        return <BackgroundResults results={background} workers={workers} />;
      return (
        <AutomatedInput
          origin={item.origin}
          content={item.content}
          reconstruction={item.reconstruction}
          stateKey={item.itemKey}
        />
      );
    case "userMessage":
    case "pendingUserTurn": {
      const state =
        item.kind === "pendingUserTurn"
          ? pendingInputState(item.lifecycleState, item.foldedIntoRequestId)
          : null;
      if (item.kind === "pendingUserTurn" && item.origin) {
        return (
          <AutomatedInput
            origin={item.origin}
            content={item.content}
            state={state}
            stateKey={item.itemKey}
          />
        );
      }
      const sender = parentWork?.sentBy(item.requestId) ?? null;
      if (!sender) return <OwnInput item={item} state={state} kept={kept} />;
      const message = (
        <div>
          {!onlyAttachments(item) && (
            <UserMessage
              actions={
                unavailableOf(item)
                  ? false
                  : copyActions(writtenText(item.content ?? "", item.selectedSkillIds))
              }
            >
              <InputText item={item} />
            </UserMessage>
          )}
          <SentAttachments
            items={item.attachments}
            requestId={item.requestId}
            messageKey={item.kind === "userMessage" ? item.itemKey : undefined}
          />
        </div>
      );
      const senderName = sender.summary?.title ?? "another session";
      return (
        <div className={cn("relative", state && "mb-2")}>
          <AgentInitials
            name={sender.agentName ?? senderName}
            agentDid={sender.summary?.agentDid}
            shared={sender.agentShared}
            className="absolute -top-1 right-2 size-6 text-[10px] ring-2 ring-background sm:top-3.5 sm:-right-8 sm:ring-0"
            aria-hidden={false}
            role="img"
            aria-label={`Sent by ${senderName}`}
            title={`Sent by ${senderName}`}
          />
          <div className="relative min-w-0">
            {message}
            {state && (
              <Badge
                variant="outline"
                className="absolute right-4 bottom-0 translate-y-1/2 border-border/60 bg-background text-[10px] font-normal text-muted-foreground"
              >
                {state}
              </Badge>
            )}
          </div>
        </div>
      );
    }
    case "assistantMessage":
    case "liveAssistant":
      return <Reply item={item} standIn={standIn} worked={worked} model={model} />;
    case "toolGroup":
      return null;
    case "requestContextReductionSummary":
      return (
        <ContextReduction
          item={item}
          className="mx-auto my-2 max-w-3xl text-xs leading-5 text-muted-foreground [&_summary]:cursor-pointer"
        />
      );
    case "sessionCompaction":
      return <CompactionMarker item={item} />;
    case "turnTarget":
      return (
        <TurnTargetItem
          item={item}
          className="text-xs leading-5 text-foreground/75 wrap-anywhere"
        />
      );
  }
});

function StoppedNotice({
  cause,
  stoppedBeforeRunning,
}: {
  cause: DerivedCancelCauseView | null;
  stoppedBeforeRunning: boolean;
}) {
  useTimeFormat();
  const headline =
    cause?.cause === "userCancelled"
      ? "You stopped this response."
      : cause?.cause === "deadline"
        ? "This response stopped at its deadline."
        : "This response was stopped.";
  const at = cause?.at ? new Date(cause.at) : null;
  return (
    <Collapsible
      className="px-2 text-xs text-muted-foreground"
      data-testid="stopped-notice"
    >
      <p className="flex items-center gap-2">
        <span>{stoppedBeforeRunning ? "Stopped before running" : headline}</span>
        {cause && (
          <CollapsibleTrigger className="cursor-pointer underline decoration-border underline-offset-4 hover:text-foreground">
            Details
          </CollapsibleTrigger>
        )}
      </p>
      {cause && (
        <CollapsibleContent>
          <dl className="mt-2 grid grid-cols-[max-content_minmax(0,1fr)] gap-x-3 gap-y-1 font-mono text-[11px]">
            <dt>stopped by</dt>
            <dd>{stopSourceText(cause.source)}</dd>
            {at && !Number.isNaN(at.getTime()) && (
              <>
                <dt>at</dt>
                <dd>{timeOfDay(at, { timeStyle: "medium" })}</dd>
              </>
            )}
            {cause.evidence.map((line) => (
              <Fragment key={line}>
                <dt>evidence</dt>
                <dd className="break-all">{line}</dd>
              </Fragment>
            ))}
          </dl>
        </CollapsibleContent>
      )}
    </Collapsible>
  );
}

export function Reply({
  item,
  standIn = false,
  worked,
  model,
}: {
  item: Extract<RenderedTimelineItem, { kind: "assistantMessage" | "liveAssistant" }>;
  /** A saved reply showing its live text while its message loads. */
  standIn?: boolean;
  worked?: number;
  model?: string;
}) {
  const live = item.kind === "liveAssistant";
  const reasoning = readableReasoning(item.reasoning);
  const ready = item.kind === "liveAssistant" || item.reconstruction.state === "ready";
  /* a saved reply that was never shown live (the model answered faster than
     the screen drew) types in like a live one instead of popping in whole */
  const arrived = useContext(ArrivedContext);
  const [fresh] = useState(() => !live && arrived.has(item.itemKey));
  /* a reply that streamed in keeps typing after its saved message lands; its
     copy button and time wait for the last character, so they are not pushed
     down line by line. The length shown is compared with the text's own, so
     a saved message longer than the live text waits from its first frame */
  const [typing, setTyping] = useState(live || fresh);
  const [revealed, setRevealed] = useState<number | null>(null);
  const settled =
    !live &&
    !standIn &&
    ready &&
    Boolean(item.content) &&
    (!typing || revealed === item.content?.length);
  return (
    /* the space under a reply sits below its actions, so the copy button
       and time stay with the text they belong to */
    <div
      data-testid={live ? "live-assistant" : undefined}
      className={item.content ? "pb-4" : undefined}
    >
      <AssistantMessage
        className={item.content ? "pt-4" : undefined}
        actions={settled ? copyActions(writtenText(item.content ?? "", [])) : false}
        meta={settled ? sentAt(item.timestamp, worked, model) : undefined}
      >
        {ready && reasoning ? (
          <Reasoning text={reasoning} stateKey={item.itemKey} complete={!live} />
        ) : null}
        {item.kind === "assistantMessage" && item.reconstruction.state !== "ready" ? (
          <p
            role={item.reconstruction.state === "loading" ? "status" : "alert"}
            data-testid="assistant-output-unavailable"
          >
            {item.reconstruction.state === "loading"
              ? "Loading message…"
              : item.reconstruction.state === "denied"
                ? "Message unavailable: access denied."
                : "Message could not be reconstructed."}
          </p>
        ) : item.content ? (
          <ReplyText
            content={item.content}
            live={live || fresh}
            revealKey={
              /* the key its live row was revealed under, so a reply already
                 seen streaming does not type itself out again once saved */
              item.kind === "assistantMessage" && item.requestId
                ? `live-assistant-${item.requestId}`
                : item.itemKey
            }
            onTyping={setTyping}
            onRevealed={setRevealed}
          />
        ) : null}
      </AssistantMessage>
    </div>
  );
}

function ReplyText({
  content,
  live,
  revealKey,
  onTyping,
  onRevealed,
}: {
  content: string;
  live: boolean;
  revealKey: string;
  /** told whether this text types itself out */
  onTyping: (typing: boolean) => void;
  onRevealed: (length: number | null) => void;
}) {
  const [revealing] = useState(live);
  useEffect(() => onTyping(revealing), [revealing, onTyping]);
  if (!revealing) return <Markdown directives>{content}</Markdown>;
  return (
    <StreamText
      text={content}
      directives
      revealKey={revealKey}
      onRevealed={onRevealed}
    />
  );
}

type ItemChanges = { scope: SessionScope; files: readonly ChangedFile[] };

const ItemRow = memo(function ItemRow({
  rowKey,
  item,
  standIn,
  background,
  workers,
  changes,
  worked,
  model,
  day,
  kept,
}: {
  /** the key the row is drawn under, shared by every row for the message */
  rowKey: string;
  item: RenderedTimelineItem;
  standIn: boolean;
  background?: BackgroundResult[];
  /** the sessions this one's calls reached, for background results */
  workers?: Workers;
  /** the files the turn this row ends changed, in its session */
  changes?: ItemChanges;
  /** how long the turn this row ends worked, in milliseconds */
  worked?: number;
  model?: string;
  /** the day this row opens, when it is the first of its day */
  day: number | null;

  kept?: TranscriptSend;
}) {
  return (
    <div
      data-timeline-key={rowKey}
      data-turn={
        item.kind === "userMessage" || item.kind === "pendingUserTurn" ? "" : undefined
      }
      className="group/response min-w-0 pb-5"
    >
      {day !== null && (
        <div className="pb-5">
          <DayMarker day={day} />
        </div>
      )}
      <TranscriptItem
        item={item}
        standIn={standIn}
        worked={worked}
        model={model}
        background={background}
        workers={workers}
        kept={kept}
      />
      {changes && (
        <TurnChanges
          scope={changes.scope}
          turn={item.itemKey}
          files={changes.files}
          sequence={sequenceOf(item)}
        />
      )}
    </div>
  );
});

const GroupRow = memo(function GroupRow({
  entry,
  workers,
  running,
}: {
  entry: Extract<TranscriptEntry, { kind: "group" }>;
  workers: Workers;
  running: boolean;
}) {
  return (
    <div className="min-w-0 pb-5">
      <ActivityGroup entry={entry} workers={workers} running={running} />
    </div>
  );
});

/* the app's copy of the message just sent, drawn while no row stands for
   it: the bridge's pending row can leave a commit before its saved
   message lands */
function useSentCopy(
  items: RenderedTimelineItem[],
  nodeDid: string | null,
): LocalTurn | null {
  const sent = useView((view) => view.pendingTurn);
  const [last, setLast] = useState<LocalTurn | null>(null);
  if (sent && sent !== last) setLast(sent);
  const copy = useMemo(
    () =>
      lingerSentTurn(
        items,
        sent,
        last && "nodeDid" in last && last.nodeDid && last.nodeDid !== nodeDid
          ? null
          : last,
      ),
    [items, sent, last, nodeDid],
  );
  const lingering = sent === null && copy !== null;
  useEffect(() => {
    if (!lingering) return;
    const timer = setTimeout(() => setLast(null), LINGER_MS);
    return () => clearTimeout(timer);
  }, [lingering]);
  return copy;
}
const LINGER_MS = 3_000;

/* the scroll owner's face toward the composer: whether the foot is in view,
   the way back to it, and a nudge when the composer's room changes; and
   toward the timeline: the number of the message at the top of the view,
   Infinity at the foot, null while the view is on its way */
export type TranscriptOwner = {
  atBottom: boolean;
  toBottom: () => void;
  settle: () => void;
  reading: () => number | null;
};

const EMPTY_ITEMS: RenderedTimelineItem[] = [];

/* what a row's height is guessed from before it is drawn, with the files
   its turn changed when it ends one */
function shapeOf(entry: TranscriptEntry, changedFiles = 0): RowShape {
  if (entry.kind === "group")
    return { kind: "group", open: !entry.settled, steps: entry.members.length };
  const item = entry.item;
  switch (item.kind) {
    case "automatedInput":
      if (oneLine(item.origin)) return { kind: "other" };
      return { kind: "user", text: item.content ?? "" };
    case "userMessage":
    case "pendingUserTurn":
      return {
        kind: "user",
        text: item.content ?? "",
        attachments: "attachments" in item ? item.attachments?.length : 0,
      };
    case "assistantMessage":
    case "liveAssistant":
      return { kind: "reply", text: item.content ?? "", changedFiles };
    default:
      return { kind: "other" };
  }
}

/** What the transcript draws: a session, or rows drawn apart from one, which
    carry none of its turn state (`turnState` is absent). */
export type TranscriptSource = Pick<
  DesktopSessionSnapshot,
  "sessionId" | "nodeDid" | "timelineItems"
> &
  Partial<
    Pick<
      DesktopSessionSnapshot,
      | "timelinePage"
      | "latestRequestOutcome"
      | "inferenceActivity"
      | "inferenceRefusedModel"
      | "agentDid"
      | "turnState"
      | "latestRequestId"
      | "latestRequestDocId"
      | "retryEligibility"
    >
  >;

export const TranscriptPanel = memo(function TranscriptPanel({
  inFlight,
  stopping = false,
  scroller,
  session,
  workers,
  parentWork,
  workerActions,
  sentTurn = null,
  anchorSentTurn = false,
  onOwner,
  onSent,
  readOnly = false,
}: {
  inFlight: boolean;
  stopping?: boolean;
  scroller: HTMLElement | null;
  session: TranscriptSource | null;
  workers: Workers;
  parentWork: ParentWork;
  workerActions: WorkerActions;
  sentTurn?: string | null;
  anchorSentTurn?: boolean;
  /* the session screen's composer reads the foot and the way back to it */
  onOwner?: (owner: TranscriptOwner) => void;
  /* the person's messages among the rows drawn, told when they change */
  onSent?: (sessionId: string, messages: readonly OutlineMessage[]) => void;
  /** render a read-only transcript (e.g. an eval trial tab) without mutating
      chat draft/draw state or binding the main session's Cmd+F find bar */
  readOnly?: boolean;
}) {
  const { actions, stores } = useApp();
  const [retrying, setRetrying] = useState(false);
  const sessionKey = session?.sessionId ?? null;
  const noopLoadRows = useCallback(() => Promise.resolve(null), []);
  /* A preview has no turn state or authority to read a page around a
     saved place. Leave that request for the full session. */
  const selected = !readOnly && session?.turnState !== undefined;
  const rows = useHeldRows(
    selected ? (session.nodeDid ?? null) : null,
    selected ? sessionKey : null,
    session?.timelineItems ?? EMPTY_ITEMS,
    selected ? (session.timelinePage?.hasOlder ?? false) : false,
    selected ? actions.loadSessionRows : noopLoadRows,
    selected ? stores : undefined,
    selected ? session.timelinePage?.oldestItemKey : null,
  );

  const { messages, models } = useMemo(() => {
    const models = new Map<string, string>();
    const messages = rows.items.filter((item) => {
      if (item.kind === "turnTarget") models.set(item.requestId, item.modelName);
      return !isRoutineTarget(item);
    });
    return { messages, models };
  }, [rows.items]);

  const latest = session?.latestRequestOutcome;
  const running = inFlight && rows.joined;
  const status =
    running && session
      ? activityStatus(
          messages,
          stopping,
          readOnly && session.turnState == null
            ? { ...session, turnState: "running" }
            : session,
        )
      : null;
  const creditsRequired =
    status &&
    "kind" in status &&
    status.kind === "blocked" &&
    session?.inferenceActivity === "credits_required";
  const wasInterrupted = session?.turnState === "interrupted";
  const responseError =
    latest?.failureReason?.trim() ||
    (session?.turnState === "failed"
      ? "The request failed before a response was available. Check the request trace for details."
      : "");
  const continuing = Boolean(latest?.failureReason) && session?.turnState === "running";
  const unsettled = useMemo(
    () =>
      continuing ? messages.filter((item) => item.kind !== "liveAssistant") : messages,
    [continuing, messages],
  );
  /* an input's text and a reply's live text, once shown, stay shown while a
     later read is still loading their message; any other message still
     loading waits up to SETTLE_MS before it is drawn, so it appears once,
     whole, instead of flashing a placeholder */
  const sentHere = useView((view) => view.sentTurns);
  const knownInputs = useRef(new Map<string, string>());
  const liveReplies = useRef(new Map<string, string>());
  const liveReasonings = useRef(new Map<string, string>());
  const settleRef = useRef(new Map<string, number>());
  const [settleTick, setSettleTick] = useState(0);
  const settled = useMemo(
    () => {
      const standIns = new Set<string>();
      return {
        ...settledRows(
          keepLiveReplies(
            keepKnownInputs(unsettled, knownInputs.current),
            liveReplies.current,
            undefined,
            standIns,
            liveReasonings.current,
          ),
          settleRef.current,
          Date.now(),
          new Set(sentHere.map((turn) => turn.requestId)),
        ),
        standIns,
      };
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [unsettled, sentHere, settleTick],
  );
  useEffect(() => {
    if (settled.nextAt === null) return;
    const timer = setTimeout(
      () => setSettleTick((n) => n + 1),
      Math.max(0, settled.nextAt - Date.now()),
    );
    return () => clearTimeout(timer);
  }, [settled.nextAt]);
  const visible = settled.items;
  const showError =
    Boolean(responseError) && !wasInterrupted && (continuing || !inFlight);

  const heldRef = useRef<HeldLive | null>(null);
  const [heldExpiry, setHeldExpiry] = useState(0);
  const held = useMemo(
    () =>
      continuing
        ? { items: visible, held: null }
        : holdLive(visible, heldRef.current, sessionKey),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [visible, continuing, heldExpiry, sessionKey],
  );
  heldRef.current = held.held;
  const holding =
    held.held !== null &&
    !visible.some((item) => item.kind === "liveAssistant" && Boolean(item.content));
  useEffect(() => {
    if (!holding) return;
    const timer = setTimeout(() => {
      heldRef.current = null;
      setHeldExpiry((n) => n + 1);
    }, 3_000);
    return () => clearTimeout(timer);
  }, [holding]);
  const localTurn = useSentCopy(held.items, session?.nodeDid ?? null);
  const localQueued = useView(
    (view) =>
      view.sentTurns.find((sent) => sent.requestId === localTurn?.requestId)?.queued ??
      false,
  );
  const selectedNodeDid = stores.selection.use.nodeDid();
  const keptSends = useTranscriptSends(session?.nodeDid ?? selectedNodeDid, sessionKey);
  const keptByRequest = useMemo(
    () => new Map(keptSends.map((send) => [send.draft.requestId, send])),
    [keptSends],
  );
  const keptItems = useMemo(() => keptSends.map(keptSendItem), [keptSends]);
  const keptOf = (item: RenderedTimelineItem) =>
    item.kind === "pendingUserTurn" && item.itemKey.startsWith("local:")
      ? keptByRequest.get(item.requestId)
      : undefined;
  const turns = useMemo(
    () =>
      !readOnly && rows.joined
        ? withSentTurns(held.items, localTurn, sessionKey, localQueued, keptItems)
        : held.items,
    [readOnly, rows.joined, held.items, localTurn, sessionKey, localQueued, keptItems],
  );
  const keptNode = session?.nodeDid ?? selectedNodeDid;
  const chatDrafts = stores.chat.use.chatDrafts();

  const draws = useMemo(() => {
    if (readOnly || !sessionKey || rows.failure?.denied) return "";
    const drawn = new Set(turns.map(requestOf));
    return chatDrafts
      .filter(
        (draft) =>
          drawnInTranscript(draft, keptNode, sessionKey) && drawn.has(draft.requestId),
      )
      .map((draft) => draft.requestId)
      .join("\n");
  }, [readOnly, chatDrafts, keptNode, sessionKey, rows.failure?.denied, turns]);
  useLayoutEffect(() => {
    if (readOnly || !sessionKey) return;
    const published = {
      nodeDid: keptNode,
      sessionId: sessionKey,
      requestIds: draws ? draws.split("\n") : [],
    };
    stores.chat.setState({ transcriptDraws: published });
    return () => {
      if (stores.chat.getState().transcriptDraws === published)
        stores.chat.setState({ transcriptDraws: null });
    };
  }, [readOnly, stores.chat, keptNode, sessionKey, draws]);
  const keysRef = useRef<DrawKeys>(noDrawKeys(sessionKey));
  const keys = useMemo(
    () => drawKeys(keysRef.current, turns, held.replacedBy, sessionKey),
    [turns, held.replacedBy, sessionKey],
  );
  keysRef.current = keys;
  const seenRef = useRef<SeenReplies>(noSeenReplies(sessionKey));
  const arrivedRef = useRef<{ sessionId: string | null; keys: Set<string> }>({
    sessionId: sessionKey,
    keys: new Set(),
  });
  const arrived = useMemo(() => {
    const next = arrivedReplies(turns, seenRef.current, sessionKey, rows.joined);
    seenRef.current = next.seen;
    if (arrivedRef.current.sessionId !== sessionKey)
      arrivedRef.current = { sessionId: sessionKey, keys: new Set() };
    if (next.arrived.length > 0)
      arrivedRef.current = {
        sessionId: sessionKey,
        keys: new Set([...arrivedRef.current.keys, ...next.arrived]),
      };
    return arrivedRef.current.keys;
  }, [turns, sessionKey, rows.joined]);
  const { latestRequestId, latestRequestDocId, turnState } = session ?? {};
  const entries = useMemo(
    () => groupTranscript(turns, { latestRequestId, latestRequestDocId, turnState }),
    [turns, latestRequestId, latestRequestDocId, turnState],
  );
  /* each drawn item's message number, by its item key: a group's key is
     the key of the item it opens with */
  const sequences = useMemo(
    () => new Map(turns.map((item) => [item.itemKey, sequenceOf(item)])),
    [turns],
  );
  /* rows drawn apart from a session tell neither which reply ends a turn nor
     where the session begins */
  const turnsKnown = session?.turnState !== undefined;
  const finalKeys = useMemo(() => {
    const keys = new Set<string>();
    if (!turnsKnown) return keys;
    let last: string | null = null;
    for (const e of entries) {
      if (e.kind === "group") {
        last = null;
        continue;
      }
      const k = e.item.kind;
      if (k === "userMessage" || k === "pendingUserTurn" || k === "automatedInput") {
        if (last) keys.add(last);
        last = null;
      } else if (k === "assistantMessage" && e.item.content?.trim()) last = e.key;
    }
    if (last && !inFlight) keys.add(last);
    return keys;
  }, [entries, inFlight, turnsKnown]);
  const nodeDid = session?.nodeDid ?? null;
  /* A finished turn's changes keep their identity while later turns stream,
     so its memoised row is not drawn again on every update. */
  const keptChanges = useRef(new Map<string, ItemChanges>());
  const startLoaded = turnsKnown && rows.olderBefore === null;
  const changes = useMemo(() => {
    const was = keptChanges.current;
    const next = new Map<string, ItemChanges>();
    if (nodeDid && sessionKey) {
      const scope = { nodeDid, sessionId: sessionKey };
      for (const [key, files] of turnChanges(entries, finalKeys, startLoaded)) {
        const held = was.get(key);
        next.set(
          key,
          held &&
            held.scope.nodeDid === nodeDid &&
            held.scope.sessionId === sessionKey &&
            sameChangedFiles(held.files, files)
            ? held
            : { scope, files },
        );
      }
    }
    keptChanges.current = next;
    return next;
  }, [entries, finalKeys, startLoaded, nodeDid, sessionKey]);
  /* the Changes panel is drawn apart from the chat and moves between its turns */
  useEffect(() => {
    if (readOnly || !nodeDid || !sessionKey || !turnsKnown) return;
    changesView.setLoadedTurns(
      { nodeDid, sessionId: sessionKey },
      {
        turns: changedTurns(entries, finalKeys, changes),
        earlier: !startLoaded,
        newer: !rows.joined,
      },
    );
  }, [
    readOnly,
    entries,
    finalKeys,
    changes,
    startLoaded,
    rows.joined,
    turnsKnown,
    nodeDid,
    sessionKey,
  ]);
  useEffect(() => {
    if (readOnly || !nodeDid || !sessionKey || !turnsKnown) return;
    const scope = { nodeDid, sessionId: sessionKey };
    return () => changesView.dropLoadedTurns(scope);
  }, [readOnly, turnsKnown, nodeDid, sessionKey]);
  const worked = useMemo(
    () => turnsWorked(entries, finalKeys, startLoaded),
    [entries, finalKeys, startLoaded],
  );
  const groupState = useGroupState(sessionKey);
  const dayOpens = useMemo(
    () =>
      dayOpenings(
        entries,
        (entry) => entry.key,
        /* a compaction is drawn by the message it follows, not its own
           time, so it doesn't open a day */
        (entry) =>
          entry.kind === "item" &&
          entry.item.kind !== "sessionCompaction" &&
          "timestamp" in entry.item
            ? entry.item.timestamp
            : null,
      ),
    [entries],
  );

  const entryKey = useCallback(
    (entry: TranscriptEntry) =>
      entry.kind === "item" ? drawKey(keys, entry.item) : entry.key,
    [keys],
  );
  const indexOf = useMemo(
    () => new Map(entries.map((entry, index) => [entryKey(entry), index])),
    [entries, entryKey],
  );
  const turnKeys = useMemo(
    () =>
      entries.flatMap((entry) =>
        entry.kind === "item" &&
        (entry.item.kind === "userMessage" || entry.item.kind === "pendingUserTurn")
          ? [entryKey(entry)]
          : [],
      ),
    [entries, entryKey],
  );
  /* a turn doing work: a tool step drawn after it */
  const turnWorks = useCallback(
    (key: string) => {
      const at = indexOf.get(key);
      return (
        at !== undefined &&
        entries.slice(at + 1).some((entry) => entry.kind === "group")
      );
    },
    [entries, indexOf],
  );

  /* how many of the session's messages are read: they are numbered from
     0, and the oldest read is where the older pages begin */
  const messagesRead = useMemo(() => {
    if (rows.olderBefore === null) return null;
    let newest: number | null = null;
    for (let i = entries.length - 1; i >= 0 && newest === null; i -= 1)
      newest = entrySequence(entries[i], sequences);
    return newest === null
      ? null
      : { loaded: newest + 1 - rows.olderBefore, total: newest + 1 };
  }, [entries, sequences, rows.olderBefore]);

  /* opening a session returns to where the reader left it: at once when
     that row is drawn, else once the page around its message is read */
  const opening = useMemo(() => {
    if (readOnly) return null;
    const place = sessionViews.placeOf(sessionKey);
    if (!place) return null;
    if (indexOf.has(place.key)) return place;
    return place.sequence !== null ? ("awaiting" as const) : null;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [readOnly, sessionKey, entries.length > 0]);

  /* the guesses, corrected by what this session's first rows measure */
  // eslint-disable-next-line react-hooks/exhaustive-deps -- another session learns afresh
  const heights = useMemo(() => createHeightLearner(), [sessionKey]);
  /* read through a ref so the estimates keep their identity while a turn
     streams and its changes are worked out anew */
  const changesNow = useRef(changes);
  changesNow.current = changes;
  const filesUnder = (entry: TranscriptEntry) =>
    changesNow.current.get(entry.key)?.files.length ?? 0;
  const estimateOf = useCallback(
    (entry: TranscriptEntry, width: number) => {
      const shape = shapeOf(entry, filesUnder(entry));
      return Math.round(guessHeight(shape, width) * heights.scale(shape.kind));
    },
    [heights],
  );
  const onMeasured = useCallback(
    (entry: TranscriptEntry, height: number, width: number) => {
      const shape = shapeOf(entry, filesUnder(entry));
      heights.learn(shape.kind, guessHeight(shape, width), height);
    },
    [heights],
  );

  const list = useTranscriptList({
    scroller,
    subject: sessionKey,
    entries,
    keyOf: entryKey,
    estimateOf,
    onMeasured,
    sentTurn: rows.joined ? sentTurn : null,
    anchorSentTurn,
    tookSentTurn: actions.tookSentTurn,
    turnWorks,
    turns: turnKeys,
    opening,
    olderBefore: rows.olderBefore,
    newerAfter: rows.newerAfter,
    nearTop: () => rows.loadOlder(),
    nearFoot: () => rows.loadNewer(),
  });

  const returning = useRef<string | null>(null);
  useEffect(() => {
    if (
      !selected ||
      !sessionKey ||
      returning.current === sessionKey ||
      entries.length === 0
    )
      return;
    returning.current = sessionKey;
    /* a place asked for from elsewhere wins over where the reader left it */
    if (messagePlaces.request()?.sessionId === sessionKey) return;
    const place = sessionViews.placeOf(sessionKey);
    if (!place || place.sequence === null) return;
    if (indexOf.has(place.key)) {
      if (opening === "awaiting") list.goTo(place);
      return;
    }
    rows.jump(place.sequence, () => {
      pendingPlace.current = place;
    });
  });
  const pendingPlace = useRef<ReaderPlace | null>(null);
  useEffect(() => {
    const place = pendingPlace.current;
    if (place && indexOf.has(place.key)) {
      pendingPlace.current = null;
      list.goTo(place);
    }
  });

  /* a place asked for from elsewhere: its row at once when drawn, else after
     the page around its message is read; a row that page doesn't hold lands
     on the message itself */
  const asked = usePlaceRequest(sessionKey);
  const jumpedFor = useRef<number | null>(null);
  /* state, so the read's arrival draws again and settles the request */
  const [readFor, setReadFor] = useState<number | null>(null);
  useEffect(() => {
    if (!asked || !selected || entries.length === 0) return;
    const read = readFor === asked.id;
    const byItem = asked.itemKey
      ? entries.find((entry) =>
          entry.kind === "item"
            ? entry.item.itemKey === asked.itemKey
            : entry.members.some((member) => member.key === asked.itemKey),
        )
      : undefined;
    /* a message older than the rows read is not the first of them */
    const reached = rows.olderBefore === null || asked.sequence >= rows.olderBefore;
    const byMessage =
      (!asked.itemKey && reached) || read
        ? entries.find(
            (entry) => (entrySequence(entry, sequences) ?? -1) >= asked.sequence,
          )
        : undefined;
    /* the page read holds neither: the nearest row before the message */
    const nearest = read
      ? [...entries]
          .reverse()
          .find(
            (entry) => (entrySequence(entry, sequences) ?? Infinity) <= asked.sequence,
          )
      : undefined;
    const target = byItem ?? byMessage ?? nearest;
    if (target) {
      if (!read) rows.cancelJump();
      jumpedFor.current = null;
      list.goTo({ key: entryKey(target), offset: PLACE_OFFSET });
      messagePlaces.landed(asked.id, target === byItem);
      return;
    }
    if (read) {
      messagePlaces.landed(asked.id, false);
      return;
    }
    if (jumpedFor.current === asked.id) return;
    jumpedFor.current = asked.id;
    rows.jump(asked.sequence, () => setReadFor(asked.id));
  });

  /* the reader's place, kept as they read; at the foot there is none */
  const { place } = list;
  const placeLookup = useRef({ entries, indexOf, sequences });
  useLayoutEffect(() => {
    placeLookup.current = { entries, indexOf, sequences };
  });
  useEffect(() => {
    if (!selected || !scroller || !sessionKey) return;
    let timer = 0;
    const remember = () => {
      if (timer) return;
      timer = window.setTimeout(() => {
        timer = 0;
        const at = place();
        const { entries, indexOf, sequences } = placeLookup.current;
        const entry = at ? entries[indexOf.get(at.key) ?? -1] : undefined;
        sessionViews.setPlace(
          sessionKey,
          at ? { ...at, sequence: entrySequence(entry, sequences) } : null,
        );
      }, 300);
    };
    scroller.addEventListener("scroll", remember, { passive: true });
    return () => {
      scroller.removeEventListener("scroll", remember);
      window.clearTimeout(timer);
    };
  }, [selected, scroller, sessionKey, place]);

  const findOlder = useMemo(
    () => ({
      more: rows.olderBefore !== null,
      loading: rows.loading === "older",
      load: rows.loadOlder,
      messages: messagesRead,
    }),
    [rows.olderBefore, rows.loading, rows.loadOlder, messagesRead],
  );

  /* sending, or going back to the foot, returns to the newest page */
  const { atBottom, toBottom, settle } = list;
  const { joined, reset } = rows;
  const toNewest = useCallback(() => {
    if (!joined) reset();
    toBottom();
  }, [joined, reset, toBottom]);

  const sentSeen = useRef(sentTurn);
  useEffect(() => {
    if (sentTurn === sentSeen.current) return;
    sentSeen.current = sentTurn;
    if (!joined && sentTurn) reset();
  }, [joined, sentTurn, reset]);
  const readingNow = useRef<() => number | null>(() => Infinity);
  useEffect(() => {
    readingNow.current = () => {
      const at = place();
      if (at) return entrySequence(entries[indexOf.get(at.key) ?? -1], sequences);
      return scroller?.dataset.following === "true" ? Infinity : null;
    };
  });
  const reading = useCallback(() => readingNow.current(), []);
  useEffect(() => {
    onOwner?.({ atBottom: atBottom && joined, toBottom: toNewest, settle, reading });
  }, [onOwner, atBottom, joined, toNewest, settle, reading]);

  const told = useRef<{ sessionId: string | null; messages: OutlineMessage[] }>({
    sessionId: null,
    messages: [],
  });
  useEffect(() => {
    if (!onSent || !sessionKey) return;
    const messages = outlineOf(rows.items);
    const before = told.current;
    if (before.sessionId === sessionKey && sameOutline(before.messages, messages))
      return;
    told.current = { sessionId: sessionKey, messages };
    onSent(sessionKey, messages);
  }, [onSent, sessionKey, rows.items]);

  const retry = async () => {
    const requestId = session?.latestRequestId;
    if (!requestId) return;
    setRetrying(true);
    try {
      await actions.retryMessage(requestId);
    } catch (error) {
      toastFailure("retry the message", error);
    } finally {
      setRetrying(false);
    }
  };

  if (rows.failure?.denied) {
    return (
      <Notice
        tone="destructive"
        title="Couldn’t load this session"
        description={rows.failure.message}
      />
    );
  }

  return (
    <div
      className="mt-6 grid grid-cols-[minmax(0,1fr)] [--step-scroll-inset:56]"
      data-testid="transcript-panel"
    >
      {rows.failure && (
        <Notice
          tone="warning"
          title="Couldn’t load these messages"
          description={rows.failure.message}
          actions={
            <Button size="sm" variant="outline" onClick={rows.retryRead}>
              Try again
            </Button>
          }
        />
      )}
      {!readOnly && (
        <FindBar
          scroller={scroller}
          sessionKey={sessionKey}
          entries={entries}
          keyOf={entryKey}
          goTo={list.goTo}
          opener={groupState}
          older={findOlder}
        />
      )}
      {rows.olderBefore !== null && (
        <div
          role="status"
          aria-live="polite"
          className="mb-5 min-h-5 text-center text-xs text-muted-foreground"
          data-testid="transcript-older-status"
        >
          {rows.loading === "older" ? "Loading older messages…" : null}
        </div>
      )}
      <ReadOnlyContext.Provider value={readOnly}>
        <WorkerActionsContext.Provider value={workerActions}>
          <ParentContext.Provider value={parentWork}>
            <ArrivedContext.Provider value={arrived}>
              <GroupStateContext.Provider value={groupState}>
                <div
                  {...list.listProps}
                  data-transcript-list
                  data-rows={entries.length}
                >
                  {list.items.map(({ index, start }) => {
                    const entry = entries[index]!;
                    return (
                      <div
                        key={entryKey(entry)}
                        {...list.attributes(index, start, entry.kind === "group")}
                        className="grid min-w-0 grid-cols-[minmax(0,1fr)]"
                      >
                        {entry.kind === "item" ? (
                          <ItemRow
                            rowKey={drawKey(keys, entry.item)}
                            item={entry.item}
                            standIn={settled.standIns.has(entry.item.itemKey)}
                            background={entry.background}
                            workers={entry.background && workers}
                            changes={changes.get(entry.key)}
                            worked={worked.get(entry.key)}
                            model={
                              entry.item.kind === "assistantMessage" &&
                              entry.item.requestId
                                ? models.get(entry.item.requestId)
                                : undefined
                            }
                            day={dayOpens.get(entry.key) ?? null}
                            kept={keptOf(entry.item)}
                          />
                        ) : (
                          <GroupRow
                            entry={entry}
                            workers={workers}
                            running={inFlight}
                          />
                        )}
                      </div>
                    );
                  })}
                </div>
                {rows.joined ? (
                  <div className="grid min-w-0 grid-cols-[minmax(0,1fr)] content-start gap-5">
                    {continuing && showError && (
                      <FailedEarlier message={responseError} />
                    )}
                    {continuing &&
                      session?.timelineItems
                        .filter((item) => item.kind === "liveAssistant")
                        .map((item) => (
                          <TranscriptItem key={item.itemKey} item={item} />
                        ))}
                    {wasInterrupted && !inFlight && (
                      <StoppedNotice
                        cause={session?.latestRequestOutcome?.cancelCause ?? null}
                        stoppedBeforeRunning={
                          session?.latestRequestOutcome?.stoppedBeforeRunning === true
                        }
                      />
                    )}
                    {!continuing && showError && (
                      <Notice
                        tone="destructive"
                        title="This turn couldn't finish"
                        description={
                          failureText(latest?.failureReason) ??
                          (latest?.failureReason
                            ? "Something went wrong while the agent was answering."
                            : "The request failed before a response was available.")
                        }
                        details={latest?.failureReason?.trim() || undefined}
                        actions={
                          session?.retryEligibility?.eligible && (
                            <Button
                              size="sm"
                              variant="outline"
                              disabled={retrying}
                              onClick={retry}
                            >
                              {retrying ? "Retrying…" : "Retry"}
                            </Button>
                          )
                        }
                      >
                        {session?.timelineItems.some(
                          (item) =>
                            (item.kind === "userMessage" ||
                              item.kind === "pendingUserTurn") &&
                            !!item.attachments?.length,
                        ) && (
                          <p className="text-xs">
                            Attachments stay in this conversation. Start a new chat to
                            continue without them.
                          </p>
                        )}
                      </Notice>
                    )}
                    {/* the run's line: laid out as a reply is, but not one */}
                    <div className="relative min-w-0">
                      <div data-slot="activity-line" className="prose-app px-2">
                        {creditsRequired ? (
                          <CreditsRequiredNotice
                            nodeDid={session?.nodeDid ?? null}
                            agentDid={session?.agentDid ?? null}
                            refusedModel={session?.inferenceRefusedModel ?? null}
                          />
                        ) : (
                          <ActivityLine
                            status={status?.label ?? null}
                            animated={status?.animated}
                          />
                        )}
                      </div>
                    </div>
                  </div>
                ) : (
                  <div
                    className="min-h-5 text-center text-xs text-muted-foreground"
                    data-testid="transcript-newer-status"
                  >
                    {rows.loading === "newer" ? "Loading newer messages…" : null}
                  </div>
                )}
                {/* the room a held turn's reply fills, below everything drawn */}
                <div aria-hidden="true" style={{ height: list.room }} />
              </GroupStateContext.Provider>
            </ArrivedContext.Provider>
          </ParentContext.Provider>
        </WorkerActionsContext.Provider>
      </ReadOnlyContext.Provider>
    </div>
  );
});

/* the message number an entry stands at */
function entrySequence(
  entry: TranscriptEntry | undefined,
  sequences: Map<string, number | null>,
): number | null {
  if (!entry) return null;
  return entry.kind === "item"
    ? sequenceOf(entry.item)
    : (sequences.get(entry.key) ?? null);
}
