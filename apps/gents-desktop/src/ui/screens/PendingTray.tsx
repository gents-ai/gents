import {
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type MouseEvent,
  type PointerEvent,
  type RefObject,
} from "react";
import {
  ChevronDown,
  Copy,
  CornerDownRight,
  Ellipsis,
  GripVertical,
  Pencil,
  Trash2,
} from "lucide-react";
import type {
  PendingQueueEntryView,
  PendingTurnView,
} from "@source-inc/gents-desktop-client";
import { Button } from "@gents/ui/components/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@gents/ui/components/dropdown-menu";
import { cn } from "@gents/ui/lib/utils";
import { useApp, useView } from "@/ui/app/AppContext";
import { copyText } from "@/ui/lib/clipboard";
import { writtenText } from "@/ui/lib/skillLines";
import { useDragReorder } from "@/ui/hooks/useDragReorder";
import {
  useSelectedSessionFields,
  useSessionFacts,
} from "@/ui/hooks/useSelectedSession";
import {
  moveEdit,
  moveRun,
  pendingRows,
  removeEdit,
  separatedBySettings,
  steerEdit,
  steerRun,
  type PendingRow,
  type QueueEdit,
  type QueueSteer,
} from "@source-inc/gents-desktop-client";
import { Hint } from "./Hint";
import { NO_NEXT, type NextMessage } from "@/hooks/nextMessages";
import { steerAction } from "@/hooks/turnControl";
import { nextTurns, pendingInputs } from "./pendingInputs";
import { SentText } from "./SkillChips";
import { useComposerEdit } from "./session/composerEdit";
import { AutomatedInput } from "./TranscriptInputs";

export function useSessionQueue() {
  const { actions } = useApp();
  const pending = useSelectedSessionFields((session) =>
    session
      ? {
          sessionId: session.sessionId,
          nodeDid: session.nodeDid,
          queuedTurns: session.queuedTurns ?? NO_TURNS,
          latestRequestId: session.latestRequestId,
          latestRequestDocId: session.latestRequestDocId,
          turnState: session.turnState,
          foldedInputs: session.foldedInputs,
          pendingQueue: session.pendingQueue,
        }
      : null,
  );
  const sessionId = pending?.sessionId;
  const nodeDid = pending?.nodeDid;
  const onEdit =
    sessionId && nodeDid
      ? async (edit: QueueEdit) => {
          await actions.editPendingQueue({ ...edit, nodeDid, sessionId });
        }
      : undefined;
  const onSteer =
    sessionId && nodeDid
      ? async (steer: QueueSteer) => {
          await actions.steerPendingMessage({
            ...steer,
            nodeDid,
            sessionId,
            expectedTurnDocId: pending.latestRequestDocId ?? undefined,
          });
        }
      : undefined;
  return { pending, queue: pending?.pendingQueue ?? null, onEdit, onSteer };
}

/** The selected session's tray, reading its own queue, with a message just
    sent behind a running turn shown from the moment it is sent, until the
    queue lists it. */
export function SelectedPendingTray({
  stopping = false,
  next = NO_NEXT,
}: {
  stopping?: boolean;
  /** messages waiting for the one on its way, behind the queue */
  next?: readonly NextMessage[];
} = {}) {
  const { pending, queue, onEdit, onSteer } = useSessionQueue();
  const { actions } = useApp();
  const sent = useView((v) => v.sentTurns);
  const edit = useComposerEdit();
  const local = useView((view) => view.pendingTurn);
  const localQueued = useView(
    (view) =>
      view.sentTurns.find((sent) => sent.requestId === local?.requestId)?.queued ??
      false,
  );
  const published = useSessionFacts()?.userRequestIds;
  const queued = useMemo(
    () =>
      pending
        ? pendingInputs(
            pending,
            published,
            localQueued && local?.sessionId === pending.sessionId ? local : null,
          )
        : NO_TURNS,
    [pending, published, localQueued, local],
  );
  if (!pending?.sessionId) return null;
  const { nodeDid, sessionId, latestRequestId, latestRequestDocId } = pending;
  const first = queued[0]?.requestId;
  const running = !stopping && pending.turnState === "running";
  const resolving =
    nodeDid &&
    latestRequestId &&
    first &&
    running &&
    sent.some(
      (s) =>
        s.nodeDid === nodeDid &&
        s.sessionId === sessionId &&
        s.requestId === first &&
        s.queuedBehind === latestRequestId &&
        (!s.queuedBehindDoc || s.queuedBehindDoc === latestRequestDocId),
    )
      ? {
          requestId: first,
          run: () =>
            actions.steerSentMessage(
              {
                nodeDid,
                sessionId,
                requestId: latestRequestId,
                requestDocId: latestRequestDocId ?? undefined,
              },
              first,
            ),
        }
      : null;
  return (
    <PendingTray
      key={JSON.stringify([nodeDid, sessionId])}
      resolving={resolving}
      queued={queued}
      next={next}
      queue={queue}
      onEdit={onEdit}
      onSteer={running ? onSteer : undefined}
      editingDocId={edit?.editingDocId ?? null}
      onBeginEdit={edit?.begin}
    />
  );
}

export function PendingTray({
  queued = NO_TURNS,
  next = NO_NEXT,
  resolving,
  queue = null,
  onEdit,
  onSteer,
  editingDocId = null,
  onBeginEdit,
}: {
  queued?: readonly PendingTurnView[];
  /** messages waiting for the one on its way, behind the queue */
  next?: readonly NextMessage[];
  resolving?: { requestId: string; run: () => Promise<void> } | null;
  queue?: readonly PendingQueueEntryView[] | null;
  onEdit?: (edit: QueueEdit) => Promise<void>;
  onSteer?: (steer: QueueSteer) => Promise<void>;
  editingDocId?: string | null;
  onBeginEdit?: (entry: PendingQueueEntryView) => void;
}) {
  const rows = useMemo(
    () => pendingRows([...queued, ...nextTurns(next)], queue),
    [queued, next, queue],
  );
  /* one waiting here leaves for the box or to be sent, not picked up */
  const handed = useMemo(() => {
    const here = new Set(next.map((message) => message.id));
    return rows.filter((row) => !here.has(row.turn.requestId));
  }, [rows, next]);
  const [busy, setBusy] = useState(false);
  const steeringNow = useRef(false);
  const [steering, setSteering] = useState<string | null>(null);
  const edited = useRef(new Set<string>()).current;
  const [expanded, setExpanded] = useState<string | null>(null);
  const pressedAt = useRef<{ x: number; y: number } | null>(null);
  const toggle = (requestId: string) =>
    setExpanded((open) => (open === requestId ? null : requestId));
  /* a press that became a drag still ends in a click on the row, which
     holds the pointer capture */
  const toggleOnClick = (requestId: string) => (event: MouseEvent<HTMLElement>) => {
    const target = event.target as HTMLElement;
    if (!event.currentTarget.contains(target)) return;
    if (target.closest("button, a, input, textarea")) return;
    if (!event.currentTarget.querySelector("[data-more]")) return;
    const at = pressedAt.current;
    if (at && Math.hypot(event.clientX - at.x, event.clientY - at.y) >= CLICK_SLOP)
      return;
    toggle(requestId);
  };
  const collapseOnEscape =
    (requestId: string) => (event: KeyboardEvent<HTMLElement>) => {
      if (event.key !== "Escape" || expanded !== requestId) return;
      if (!event.currentTarget.contains(event.target as Node)) return;
      event.stopPropagation();
      setExpanded(null);
    };
  const locked = busy || steering !== null || editingDocId !== null;
  const apply = async (edit: QueueEdit | null): Promise<boolean> => {
    if (!edit || !onEdit || !queue || locked) return false;
    for (const docId of edit.selectedRequestDocIds) {
      const requestId = queue.find((entry) => entry.requestDocId === docId)?.requestId;
      if (requestId) edited.add(requestId);
    }
    setBusy(true);
    try {
      await onEdit(edit);
      return true;
    } catch {
      // The action owner reports the failure; the runtime retains the queue.
      return false;
    } finally {
      setBusy(false);
    }
  };
  /* the messages steered leave the queue for the running turn, so they show
     as picked up rather than as an edit */
  const steer = async (id: string, run: () => Promise<void>) => {
    if (locked || steeringNow.current) return;
    steeringNow.current = true;
    setSteering(id);
    try {
      await run();
    } catch {
      // The action owner reports the failure; the runtime retains the queue.
    } finally {
      steeringNow.current = false;
      setSteering(null);
    }
  };
  const editable = Boolean(onEdit && queue);
  const canMove = (from: number, to: number) => {
    const a = rows[from];
    const b = rows[to];
    return Boolean(
      editable &&
      !locked &&
      a?.kind === "message" &&
      a.entry &&
      b?.kind === "message" &&
      b.entry &&
      moveRun(queue!, a.index, b.index),
    );
  };
  const move = (from: number, to: number) => {
    const a = rows[from];
    const b = rows[to];
    if (a?.kind !== "message" || b?.kind !== "message" || !queue)
      return Promise.resolve(false);
    return apply(moveEdit(queue, a.index, b.index));
  };
  const separated = (from: number, to: number) => {
    const a = rows[from];
    const b = rows[to];
    return Boolean(
      queue &&
      a?.kind === "message" &&
      b?.kind === "message" &&
      separatedBySettings(queue, a.index, b.index),
    );
  };
  const taken = useTaken(queue, edited);
  const leaving = useLeavingRows(handed, edited);
  const reorder = useDragReorder<HTMLDivElement>({
    axis: "y",
    keys: rows.map((row) => row.turn.requestId),
    canMove,
    commit: move,
    animateReorders: true,
  });
  if (rows.length === 0 && leaving.length === 0) return null;
  const waiting = rows.filter((row) => !taken(row.turn.requestId)).length;

  return (
    <div
      ref={reorder.container}
      className="mx-3 -mb-px overflow-hidden rounded-t-2xl border border-b-0 border-border bg-raised"
      data-testid="queued-inputs"
      role="list"
      aria-label="Pending messages"
    >
      {waiting > 0 && (
        <div className="px-3 pt-1.5 text-xs text-muted-foreground" aria-live="polite">
          {waiting} queued
        </div>
      )}
      {leaving.map((row) => (
        <div
          key={`leaving:${row.turn.requestId}`}
          aria-hidden
          data-testid="leaving-input"
          className="grid animate-[tray-row-leave_200ms_ease-out_forwards] motion-reduce:hidden"
        >
          <div className="min-h-0 overflow-hidden">
            <div className="border-b border-border/60 bg-raised px-3 py-1.5 text-sm">
              <TakenRow row={row} />
            </div>
          </div>
        </div>
      ))}
      {rows.map((row, position) => {
        const entry = row.kind === "message" && editable ? row.entry : null;
        const prefix =
          entry && queue && row.kind === "message" ? steerRun(queue, row.index) : null;
        const choice = steerAction(
          !!onSteer,
          resolving?.requestId === row.turn.requestId,
          !!queue?.some((item) => item.requestId === row.turn.requestId),
          !!prefix,
        );
        const run =
          choice === "resolve"
            ? resolving?.run
            : choice === "deliver" && entry && onSteer && queue
              ? () => onSteer(steerEdit(queue, entry))
              : null;
        const draggable = Boolean(
          entry && (canMove(position, position - 1) || canMove(position, position + 1)),
        );
        const beingEdited = Boolean(entry && entry.requestDocId === editingDocId);
        const readable = row.kind === "message" && !taken(row.turn.requestId);
        return (
          <div
            key={row.turn.requestId}
            role="listitem"
            data-testid="queued-input"
            data-request-id={row.turn.requestId}
            data-reorder-key={row.turn.requestId}
            data-editing={beingEdited || undefined}
            style={reorder.style(position)}
            {...(draggable ? rowDrag(reorder.handle(position)) : {})}
            {...(readable
              ? {
                  onPointerDownCapture: (event: PointerEvent<HTMLElement>) => {
                    pressedAt.current = { x: event.clientX, y: event.clientY };
                  },
                  onClick: toggleOnClick(row.turn.requestId),
                  onKeyDown: collapseOnEscape(row.turn.requestId),
                }
              : {})}
            className={cn(
              "border-b border-border/60 bg-raised px-3 py-1.5 text-sm select-none last:border-b-0",
              draggable && "cursor-grab active:cursor-grabbing",
              reorder.moving === position && "relative z-10",
              reorder.lifted === position && "shadow-md ring-1 ring-border",
              beingEdited && "shadow-[inset_2px_0_0_var(--color-brand)]",
            )}
          >
            {taken(row.turn.requestId) ? (
              <TakenRow row={row} />
            ) : row.kind === "automated" ? (
              row.turn.origin && (
                <AutomatedInput
                  origin={row.turn.origin}
                  content={
                    row.turn.content ||
                    (row.turn.attachments?.length
                      ? `${row.turn.attachments.length} attachment(s)`
                      : "")
                  }
                  state="Queued"
                />
              )
            ) : (
              <MessageRow
                row={row}
                behindQueued={Boolean(
                  row.entry &&
                  queue?.slice(0, row.index).some((before) => before.steerable),
                )}
                own={Boolean(entry)}
                draggable={draggable}
                editing={beingEdited}
                expanded={expanded === row.turn.requestId}
                onToggle={() => toggle(row.turn.requestId)}
                steerButton={
                  run &&
                  !editingDocId && (
                    <Hint label={steerLabel(prefix?.length ?? 1)}>
                      <Button
                        size="xs"
                        variant="quiet"
                        className="px-2"
                        disabled={locked}
                        onClick={() => void steer(row.turn.requestId, run)}
                      >
                        {steering === row.turn.requestId ? "Steering…" : "Steer"}
                      </Button>
                    </Hint>
                  )
                }
                actions={
                  entry && {
                    locked,
                    onEdit: onBeginEdit ? () => onBeginEdit(entry) : null,
                    onRemove: () => void apply(removeEdit(queue!, entry)),
                    up: canMove(position, position - 1)
                      ? () => void move(position, position - 1)
                      : null,
                    down: canMove(position, position + 1)
                      ? () => void move(position, position + 1)
                      : null,
                    separated:
                      separated(position, position - 1) ||
                      separated(position, position + 1),
                  }
                }
              />
            )}
          </div>
        );
      })}
    </div>
  );
}

const NO_TURNS: PendingTurnView[] = [];

/* whether one line cuts the text off, kept while it is shown whole */
function useCut(text: RefObject<HTMLElement | null>, expanded: boolean) {
  const [cut, setCut] = useState(false);
  useLayoutEffect(() => {
    const el = text.current;
    if (!el || expanded) return;
    const measure = () => setCut(el.scrollWidth > el.clientWidth);
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [text, expanded]);
  return cut;
}
const CLICK_SLOP = 4;

function useTaken(
  queue: readonly PendingQueueEntryView[] | null,
  edited: ReadonlySet<string>,
): (requestId: string) => boolean {
  const seen = useRef(new Set<string>()).current;
  for (const entry of queue ?? []) seen.add(entry.requestId);
  const listed = new Set(queue?.map((entry) => entry.requestId));
  return (requestId) =>
    queue !== null &&
    seen.has(requestId) &&
    !listed.has(requestId) &&
    !edited.has(requestId);
}

const LEAVE_MS = 200;

function useLeavingRows(rows: PendingRow[], edited: ReadonlySet<string>): PendingRow[] {
  const previous = useRef(rows);
  const timers = useRef(new Set<ReturnType<typeof setTimeout>>());
  const [leaving, setLeaving] = useState<PendingRow[]>([]);
  useLayoutEffect(() => {
    const before = previous.current;
    previous.current = rows;
    const had = new Set(before.map((row) => row.turn.requestId));
    if (rows.some((row) => !had.has(row.turn.requestId))) return;
    const now = new Set(rows.map((row) => row.turn.requestId));
    const gone = before.filter(
      (row) => !now.has(row.turn.requestId) && !edited.has(row.turn.requestId),
    );
    if (gone.length === 0) return;
    setLeaving((current) => [...current, ...gone]);
    const timer = setTimeout(() => {
      timers.current.delete(timer);
      setLeaving((current) => current.filter((row) => !gone.includes(row)));
    }, LEAVE_MS);
    timers.current.add(timer);
  }, [rows, edited]);
  useEffect(() => {
    const pending = timers.current;
    return () => pending.forEach(clearTimeout);
  }, []);
  return leaving.filter(
    (row) => !rows.some((current) => current.turn.requestId === row.turn.requestId),
  );
}

/** A queued message's text, with its skills and session references as
    chips like a sent one's; the queue's entry follows the message's edits,
    the turn is what was sent. */
function QueuedText({ row }: { row: PendingRow }) {
  return <SentText content={row.turn.content} skills={queuedSkills(row)} />;
}

const queuedSkills = (row: PendingRow) =>
  (row.kind === "message" ? row.entry?.selectedSkillIds : null) ??
  row.turn.selectedSkillIds;

function TakenRow({ row }: { row: PendingRow }) {
  return (
    <div className="flex min-w-0 items-center gap-2" data-taken>
      <CornerDownRight
        aria-hidden
        className="size-3.5 shrink-0 text-muted-foreground"
      />
      <span className="min-w-0 flex-1 truncate text-muted-foreground">
        <QueuedText row={row} />
        {row.turn.attachments?.length
          ? ` · ${row.turn.attachments.length} attachment(s)`
          : ""}
      </span>
      <span className="shrink-0 text-xs text-muted-foreground">Picked up</span>
    </div>
  );
}

function rowDrag(handle: ReturnType<ReturnType<typeof useDragReorder>["handle"]>) {
  return {
    ...handle,
    onPointerDown: (event: PointerEvent<HTMLElement>) => {
      const target = event.target as HTMLElement;
      if (!event.currentTarget.contains(target)) return;
      if (target.closest("button, a, input, textarea")) return;
      handle.onPointerDown(event);
    },
  };
}

const SLOW_DIM = "disabled:delay-300";

function MessageRow({
  row,
  behindQueued,
  steerButton,
  own,
  draggable,
  editing,
  expanded,
  onToggle,
  actions,
}: {
  row: Extract<PendingRow, { kind: "message" }>;
  /** the runtime delivers in order, so a steer waits behind a queued message */
  behindQueued: boolean;
  steerButton: React.ReactNode;
  own: boolean;
  draggable: boolean;
  editing: boolean;
  /** shows the whole message, which otherwise is cut to one line */
  expanded: boolean;
  onToggle: () => void;
  actions: {
    locked: boolean;
    onEdit: (() => void) | null;
    onRemove: () => void;

    up: (() => void) | null;
    down: (() => void) | null;
    separated: boolean;
  } | null;
}) {
  const text = useRef<HTMLSpanElement>(null);
  const cut = useCut(text, expanded);
  const more = expanded || cut || row.turn.content.includes("\n");
  return (
    <div
      className={cn("flex min-w-0 gap-2", expanded ? "items-start" : "items-center")}
    >
      {own ? (
        <span
          aria-hidden
          data-testid="pending-grip"
          data-draggable={draggable || undefined}
          className={cn(
            "-my-1 -ml-1 grid h-6 w-4 shrink-0 touch-none place-items-center text-muted-foreground",
            !draggable && "opacity-40",
          )}
        >
          <GripVertical className="size-3.5" />
        </span>
      ) : (
        <CornerDownRight
          aria-hidden
          className="size-3.5 shrink-0 text-muted-foreground"
        />
      )}
      <span
        ref={text}
        data-testid="queued-text"
        data-expanded={expanded || undefined}
        data-more={more || undefined}
        className={cn(
          "min-w-0 flex-1",
          expanded
            ? "max-h-48 overflow-y-auto overscroll-contain py-0.5 break-words whitespace-pre-wrap"
            : "truncate",
          editing && "text-muted-foreground",
        )}
        title={
          !row.entry
            ? "Waiting for queue confirmation"
            : row.entry.steerable
              ? "Sends after the running turn finishes"
              : behindQueued
                ? "Waits for the queued message before it"
                : "Steers in at the next step"
        }
      >
        <QueuedText row={row} />
        {row.turn.attachments?.length
          ? ` · ${row.turn.attachments.length} attachment(s)`
          : ""}
      </span>
      {more && (
        <span className="flex shrink-0 items-center">
          {expanded && (
            <Button
              size="icon-xs"
              variant="quiet"
              aria-label="Copy"
              onClick={() => copyText(writtenText(row.turn.content, queuedSkills(row)))}
            >
              <Copy />
            </Button>
          )}
          <Button
            size="icon-xs"
            variant="quiet"
            aria-label="Show whole message"
            aria-expanded={expanded}
            onClick={onToggle}
          >
            <ChevronDown
              className={cn(
                "transition-transform motion-reduce:transition-none",
                expanded && "rotate-180",
              )}
            />
          </Button>
        </span>
      )}
      {steerButton}
      {editing ? (
        <span className="shrink-0 text-xs text-muted-foreground">Editing…</span>
      ) : (
        actions && (
          <span className="flex shrink-0 items-center">
            {actions.onEdit && (
              <Button
                size="icon-xs"
                variant="quiet"
                aria-label="Edit"
                className={SLOW_DIM}
                disabled={actions.locked}
                onClick={actions.onEdit}
              >
                <Pencil />
              </Button>
            )}
            <Button
              size="icon-xs"
              variant="quiet"
              aria-label="Remove"
              className={SLOW_DIM}
              disabled={actions.locked}
              onClick={actions.onRemove}
            >
              <Trash2 />
            </Button>
            <DropdownMenu>
              <DropdownMenuTrigger
                render={
                  <Button
                    size="icon-xs"
                    variant="quiet"
                    aria-label="More for this message"
                    className={SLOW_DIM}
                    disabled={actions.locked}
                  />
                }
              >
                <Ellipsis />
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end" side="top" className="w-44">
                <DropdownMenuGroup>
                  <DropdownMenuItem
                    aria-label="Move pending message up"
                    disabled={!actions.up}
                    onClick={actions.up ?? undefined}
                  >
                    Move up
                  </DropdownMenuItem>
                  <DropdownMenuItem
                    aria-label="Move pending message down"
                    disabled={!actions.down}
                    onClick={actions.down ?? undefined}
                  >
                    Move down
                  </DropdownMenuItem>
                </DropdownMenuGroup>
                {actions.separated && (
                  <p className="px-2 py-1.5 text-xs text-muted-foreground">
                    Messages sent with different settings can’t be reordered together.
                  </p>
                )}
              </DropdownMenuContent>
            </DropdownMenu>
          </span>
        )
      )}
    </div>
  );
}

const steerLabel = (count: number) =>
  count === 1
    ? "Send into the running turn at the next safe point"
    : "Send this message into the running turn first. Earlier messages stay queued.";
