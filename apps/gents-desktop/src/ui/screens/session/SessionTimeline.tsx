import {
  memo,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type FocusEvent,
  type KeyboardEvent,
} from "react";
import { cn } from "@gents/ui/lib/utils";

import { openAt } from "@/ui/app/messagePlaces";
import { messageAt, type OutlineMessage } from "@/ui/lib/sessionOutline";
import { formatMessageTime } from "@source-inc/gents-desktop-ui";

/* fewer are found by scrolling */
const LEAST = 3;
/* more ticks than this are too close together to point at, so past it each
   stands for a few messages in a row */
const MOST_TICKS = 60;
/* how soon after a scroll the message being read is marked */
const MARK_MS = 120;
/* a pointer on its way to an open card crosses other ticks: one it rests on
   this long is meant */
const REST_MS = 150;

/* what is pointed at or focused: a tick, and the message picked in its card */
type Shown = { tick: number; message: number | null };

/** Ticks for the messages the person sent, down the left edge of the session:
    point at one to see what it stands for, press it to go there. In a long
    session a tick stands for a few messages, and its card lists them. */
export const SessionTimeline = memo(function SessionTimeline({
  sessionId,
  nodeDid,
  messages,
  scroller,
  reading,
}: {
  sessionId: string;
  nodeDid: string | null;
  messages: readonly OutlineMessage[];
  scroller: HTMLElement | null;
  /* the number of the message at the top of the view, Infinity at the foot,
     null while the view is on its way */
  reading: () => number | null;
}) {
  const [at, setAt] = useState(Infinity);
  const [shown, setShown] = useState<Shown | null>(null);
  const list = useRef<HTMLOListElement | null>(null);
  const card = useRef<HTMLOListElement | null>(null);
  const pointer = useRef({ x: 0, timer: 0 });
  const timeId = useId();
  const drawn = messages.length >= LEAST;

  useEffect(() => {
    if (!scroller || !drawn) return;
    let timer = 0;
    const mark = () => {
      timer = 0;
      const sequence = reading();
      if (sequence !== null) setAt(messages[messageAt(messages, sequence)]!.sequence);
    };
    const soon = () => {
      timer ||= window.setTimeout(mark, MARK_MS);
    };
    mark();
    scroller.addEventListener("scroll", soon, { passive: true });
    return () => {
      scroller.removeEventListener("scroll", soon);
      window.clearTimeout(timer);
    };
  }, [scroller, drawn, messages, reading]);

  const each = Math.max(1, Math.ceil(messages.length / MOST_TICKS));
  const ticks = useMemo(() => {
    const groups: (readonly OutlineMessage[])[] = [];
    for (let from = 0; from < messages.length; from += each)
      groups.push(messages.slice(from, from + each));
    return groups;
  }, [messages, each]);

  /* the arrows move through the messages, onto the row of a card just drawn */
  const picked = shown?.message ?? null;
  useLayoutEffect(() => {
    if (picked === null) return;
    card.current
      ?.querySelectorAll<HTMLButtonElement>("button")
      [picked % each]?.focus({ preventScroll: true });
  }, [picked, each]);

  const go = useCallback(
    (sequence: number) => openAt({ sessionId, nodeDid, sequence }),
    [sessionId, nodeDid],
  );
  const show = useCallback(
    (tick: number) =>
      setShown((was) => (was?.tick === tick ? was : { tick, message: null })),
    [],
  );
  const hold = useCallback(() => window.clearTimeout(pointer.current.timer), []);
  useEffect(() => hold, [hold]);
  const point = useCallback(
    (tick: number, x: number) => {
      hold();
      if (card.current && x > pointer.current.x)
        pointer.current.timer = window.setTimeout(() => show(tick), REST_MS);
      else show(tick);
    },
    [hold, show],
  );

  if (!drawn) return null;
  const current = messageAt(messages, at);
  const currentTick = Math.floor(current / each);
  const group = shown && ticks[shown.tick];

  const focusTick = (tick: number) =>
    list.current
      ?.querySelectorAll<HTMLButtonElement>("button")
      [tick]?.focus({ preventScroll: true });
  /* the focus goes back to the tick before its card goes */
  const close = () => {
    if (shown && card.current?.contains(document.activeElement)) focusTick(shown.tick);
    setShown(null);
  };
  const step = (event: KeyboardEvent) => {
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    if (event.key === "Escape" && shown) {
      event.preventDefault();
      event.stopPropagation();
      close();
      return;
    }
    const from =
      shown?.message ??
      (shown && shown.tick !== currentTick ? shown.tick * each : current);
    const to = {
      ArrowUp: from - 1,
      ArrowDown: from + 1,
      Home: 0,
      End: messages.length - 1,
    }[event.key];
    if (to === undefined) return;
    event.preventDefault();
    event.stopPropagation();
    const next = Math.max(0, Math.min(messages.length - 1, to));
    const tick = Math.floor(next / each);
    if (ticks[tick]!.length > 1) setShown({ tick, message: next });
    else focusTick(tick);
  };
  const left = (event: FocusEvent) => {
    if (!event.currentTarget.contains(event.relatedTarget)) setShown(null);
  };

  return (
    /* in the scroller, so a wheel over the ticks still scrolls it, and no
       taller than nothing, so it adds nothing to what scrolls */
    <div className="pointer-events-none sticky top-[42%] z-10 h-0">
      <nav
        aria-label="Your messages"
        className="pointer-events-auto absolute top-0 left-0 -translate-y-1/2"
        onPointerMove={(event) => {
          pointer.current.x = event.clientX;
        }}
        onPointerLeave={() => {
          hold();
          setShown(null);
        }}
        onBlur={left}
        onKeyDown={step}
      >
        <ol ref={list} className="flex max-h-[45dvh] flex-col">
          {ticks.map((of, tick) => (
            <Tick
              key={of[0]!.sequence}
              name={
                of.length === 1
                  ? words(of[0]!)
                  : `Messages ${tick * each + 1} to ${tick * each + of.length}`
              }
              sequence={of[0]!.sequence}
              tick={tick}
              current={tick === currentTick}
              stop={tick === (shown?.tick ?? currentTick)}
              shown={tick === shown?.tick}
              /* only the one shown: a time costs too much to write out for
                 every tick */
              describedBy={
                tick === shown?.tick && of.length === 1 && of[0]!.sentAt
                  ? timeId
                  : undefined
              }
              go={go}
              show={show}
              point={point}
            />
          ))}
        </ol>
        {group && (
          <div
            aria-hidden={group.length === 1 || undefined}
            data-testid="session-timeline-preview"
            onPointerEnter={hold}
            className={cn(
              "absolute left-full w-72 rounded-lg border border-border bg-popover text-sm text-popover-foreground shadow-md",
              group.length === 1
                ? "pointer-events-none px-3 py-2"
                : "max-h-[min(40dvh,20rem)] overflow-y-auto overscroll-contain p-1",
            )}
            style={beside((shown.tick + 0.5) / ticks.length)}
          >
            {group.length === 1 ? (
              <>
                <p className="line-clamp-3 break-words">{words(group[0]!)}</p>
                <SentAt id={timeId} message={group[0]!} className="mt-1" />
              </>
            ) : (
              <>
                <SentAt message={group[0]!} className="px-2 pt-1 pb-0.5" />
                <ol ref={card}>
                  {group.map((message, n) => {
                    const index = shown.tick * each + n;
                    return (
                      <li key={message.sequence}>
                        <button
                          type="button"
                          tabIndex={-1}
                          aria-current={index === current ? "location" : undefined}
                          className="w-full cursor-pointer truncate rounded-md px-2 py-1 text-start outline-none hover:bg-accent focus-visible:bg-accent aria-[current]:font-medium"
                          onClick={() => {
                            go(message.sequence);
                            close();
                          }}
                        >
                          {words(message)}
                        </button>
                      </li>
                    );
                  })}
                </ol>
              </>
            )}
          </div>
        )}
      </nav>
    </div>
  );
});

const words = (message: OutlineMessage) => message.text || "No text";

/* a card beside its tick, kept within the ticks' own height: it hangs from
   the first ones, stands on the last ones, and is level with those between */
const beside = (down: number) => ({
  top: `${down * 100}%`,
  transform: `translateY(-${15 + down * 70}%)`,
});

function SentAt({
  id,
  message,
  className,
}: {
  id?: string;
  message: OutlineMessage;
  className: string;
}) {
  return (
    message.sentAt && (
      <p id={id} className={cn("text-xs text-muted-foreground", className)}>
        {formatMessageTime(message.sentAt)}
      </p>
    )
  );
}

const Tick = memo(function Tick({
  name,
  sequence,
  tick,
  current,
  stop,
  shown,
  describedBy,
  go,
  show,
  point,
}: {
  name: string;
  /* where pressing it goes: the first message it stands for */
  sequence: number;
  tick: number;
  current: boolean;
  /* the one Tab reaches; the arrows move on from it */
  stop: boolean;
  shown: boolean;
  describedBy?: string;
  go: (sequence: number) => void;
  show: (tick: number) => void;
  point: (tick: number, x: number) => void;
}) {
  return (
    <li className="flex min-h-0 shrink grow-0 basis-2.5">
      <button
        type="button"
        tabIndex={stop ? 0 : -1}
        aria-label={name}
        aria-describedby={describedBy}
        aria-current={current ? "location" : undefined}
        className="flex w-6 cursor-pointer items-center pl-2 outline-none"
        onClick={() => go(sequence)}
        onPointerEnter={(event) => point(tick, event.clientX)}
        onFocus={() => show(tick)}
      >
        <span
          className={cn(
            "h-px shrink-0 rounded-full motion-safe:transition-[width,background-color] motion-safe:duration-100",
            shown || current ? "w-3.5" : "w-2",
            shown || current ? "bg-foreground" : "bg-muted-foreground/50",
          )}
        />
      </button>
    </li>
  );
});
