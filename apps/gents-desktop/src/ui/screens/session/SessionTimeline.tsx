import {
  memo,
  useCallback,
  useEffect,
  useId,
  useRef,
  useState,
  type FocusEvent,
  type KeyboardEvent,
} from "react";
import { cn } from "@gents/ui/lib/utils";

import { openAt } from "@/app/messagePlaces";
import { messageAt, type OutlineMessage } from "@/lib/sessionOutline";
import { formatMessageTime } from "@source-inc/gents-desktop-ui";

/* fewer are found by scrolling */
const LEAST = 3;
/* more lines than this run together, so only some of the messages draw one;
   each can still be pointed at */
const MOST_LINES = 60;
/* how soon after a scroll the message being read is marked */
const MARK_MS = 120;

/** A tick for each message the person sent, down the left edge of the
    session: point at one to see it, press it to go there. */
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
  /* the message shown, while pointed at or focused */
  const [shown, setShown] = useState<number | null>(null);
  const list = useRef<HTMLOListElement | null>(null);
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

  const go = useCallback(
    (sequence: number) => openAt({ sessionId, nodeDid, sequence }),
    [sessionId, nodeDid],
  );
  const show = useCallback((index: number) => setShown(index), []);

  if (!drawn) return null;
  const current = messageAt(messages, at);
  const every = Math.ceil(messages.length / MOST_LINES);
  const shownMessage = shown === null ? undefined : messages[shown];

  const step = (event: KeyboardEvent) => {
    const from = shown ?? current;
    const to = {
      ArrowUp: from - 1,
      ArrowDown: from + 1,
      Home: 0,
      End: messages.length - 1,
    }[event.key];
    if (to === undefined || event.metaKey || event.ctrlKey || event.altKey) return;
    event.preventDefault();
    event.stopPropagation();
    const next = Math.max(0, Math.min(messages.length - 1, to));
    list.current
      ?.querySelectorAll<HTMLButtonElement>("button")
      [next]?.focus({ preventScroll: true });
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
        onPointerLeave={() => setShown(null)}
        onBlur={left}
        onKeyDown={step}
      >
        <ol ref={list} className="flex max-h-[45dvh] flex-col">
          {messages.map((message, index) => (
            <Tick
              key={message.sequence}
              message={message}
              index={index}
              line={index % every === 0 || index === current || index === shown}
              current={index === current}
              stop={index === (shown ?? current)}
              shown={index === shown}
              /* only the one shown: a time costs too much to write out for
                 each of a few hundred ticks */
              describedBy={index === shown && message.sentAt ? timeId : undefined}
              go={go}
              show={show}
            />
          ))}
        </ol>
        {shownMessage && (
          <div
            aria-hidden="true"
            data-testid="session-timeline-preview"
            className="pointer-events-none absolute left-full w-72 -translate-y-1/2 rounded-lg border border-border bg-popover px-3 py-2 text-sm text-popover-foreground shadow-md"
            style={{ top: `${((shown! + 0.5) / messages.length) * 100}%` }}
          >
            <p className="line-clamp-3 break-words">{words(shownMessage)}</p>
            {shownMessage.sentAt && (
              <p id={timeId} className="mt-1 text-xs text-muted-foreground">
                {formatMessageTime(shownMessage.sentAt)}
              </p>
            )}
          </div>
        )}
      </nav>
    </div>
  );
});

const words = (message: OutlineMessage) => message.text || "No text";

const Tick = memo(function Tick({
  message,
  index,
  line,
  current,
  stop,
  shown,
  describedBy,
  go,
  show,
}: {
  message: OutlineMessage;
  index: number;
  line: boolean;
  current: boolean;
  /* the one Tab reaches; the arrows move between the rest */
  stop: boolean;
  shown: boolean;
  describedBy?: string;
  go: (sequence: number) => void;
  show: (index: number) => void;
}) {
  return (
    <li className="flex min-h-0 shrink grow-0 basis-2.5">
      <button
        type="button"
        tabIndex={stop ? 0 : -1}
        aria-label={words(message)}
        aria-describedby={describedBy}
        aria-current={current ? "location" : undefined}
        className="flex w-6 cursor-pointer items-center pl-2 outline-none"
        onClick={() => go(message.sequence)}
        onPointerEnter={() => show(index)}
        onFocus={() => show(index)}
      >
        {line && (
          <span
            className={cn(
              "h-px shrink-0 rounded-full motion-safe:transition-[width,background-color] motion-safe:duration-100",
              shown || current ? "w-3.5" : "w-2",
              shown || current ? "bg-foreground" : "bg-muted-foreground/50",
            )}
          />
        )}
      </button>
    </li>
  );
});
