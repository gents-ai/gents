import {
  memo,
  useEffect,
  useId,
  useRef,
  useState,
  type KeyboardEvent,
  type PointerEvent,
} from "react";
import { cn } from "@gents/ui/lib/utils";

import { openAt } from "@/ui/app/messagePlaces";
import { messageAt, type OutlineMessage } from "@/ui/lib/sessionOutline";
import { messageTime, useTimeFormat } from "@/ui/lib/times";
import { MarkdownWords } from "@/ui/screens/Markdown";

import { useReplies, type LoadRows } from "./useReplies";

/* fewer are found by scrolling */
const LEAST = 3;
/* more dashes than this read as a ruler, so past it neighbors share one; the
   pointer still tells apart those a pixel or more from each other, and the
   arrows reach them all */
const MOST_DASHES = 30;
/* how soon after a scroll the message being read is marked */
const MARK_MS = 120;
/* a pointer only crossing the strip opens nothing */
const REST_MS = 70;
/* how many messages Page Up and Page Down pass */
const PAGE = 10;
/* how long a dash is, of its full length, by its distance from the one
   pointed at */
const WAVE = [1, 0.87, 0.6, 0.4];
const CURRENT = 0.58;
const REST = 1 / 3;

/** A dash for each message the person sent, down the left edge of the
    session. Pointing along them shows each message with the reply it got;
    pressing goes there. */
export const SessionTimeline = memo(function SessionTimeline({
  sessionId,
  nodeDid,
  messages,
  scroller,
  reading,
  loadRows,
}: {
  sessionId: string;
  nodeDid: string | null;
  messages: readonly OutlineMessage[];
  scroller: HTMLElement | null;
  /* the number of the message at the top of the view, Infinity at the foot,
     null while the view is on its way */
  reading: () => number | null;
  loadRows: LoadRows;
}) {
  useTimeFormat();
  const [at, setAt] = useState(Infinity);
  /* the number of the message pointed at, or reached with the arrows */
  const [shown, setShown] = useState<number | null>(null);
  const [replies, askReply] = useReplies(messages, loadRows);
  /* the message under the pointer, and the card about to open on it */
  const pointer = useRef({
    sequence: null as number | null,
    opening: 0,
    pressed: false,
  });
  const aboutId = useId();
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
  useEffect(() => () => window.clearTimeout(pointer.current.opening), []);

  if (!drawn) return null;
  const count = messages.length;
  const dashes = Math.min(count, MOST_DASHES);
  const dashOf = (index: number) => Math.floor((index * dashes) / count);
  const current = messageAt(messages, at);
  const index = shown === null ? current : messageAt(messages, shown);
  const message = messages[index]!;
  const pointedDash = shown === null ? null : dashOf(index);
  const currentDash = dashOf(current);
  const reply = replies.get(message.sequence);
  /* only for the card, as moving along the strip draws often */
  const sentAt =
    pointedDash !== null && message.sentAt ? messageTime(message.sentAt) : null;

  const sequenceAt = (to: number) =>
    messages[Math.max(0, Math.min(count - 1, to))]!.sequence;
  const show = (sequence: number) => {
    void askReply(sequence);
    setShown(sequence);
  };
  const go = (sequence: number) => openAt({ sessionId, nodeDid, sequence });
  const close = () => {
    window.clearTimeout(pointer.current.opening);
    pointer.current.opening = 0;
    setShown(null);
  };
  const point = (event: PointerEvent) => {
    /* text being selected passes by */
    if (event.buttons !== 0 && !pointer.current.pressed) return;
    const { top, height } = event.currentTarget.getBoundingClientRect();
    const down = (event.clientY - top) / (height || 1);
    const sequence = sequenceAt(Math.floor(down * count));
    if (sequence === pointer.current.sequence) return;
    pointer.current.sequence = sequence;
    if (shown !== null) return show(sequence);
    /* read ahead of the card, which mostly opens with the reply in it */
    void askReply(sequence);
    pointer.current.opening ||= window.setTimeout(() => {
      pointer.current.opening = 0;
      setShown(pointer.current.sequence);
    }, REST_MS);
  };
  /* a click's place is rounded, which in a long session is another message;
     one made without a pointer goes where the arrows are */
  const press = () => {
    go(pointer.current.sequence ?? message.sequence);
    pointer.current.sequence = null;
  };
  const step = (event: KeyboardEvent) => {
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    const to = {
      ArrowUp: index - 1,
      ArrowDown: index + 1,
      PageUp: index - PAGE,
      PageDown: index + PAGE,
      Home: 0,
      End: count - 1,
    }[event.key];
    if (to !== undefined) show(sequenceAt(to));
    else if (event.key === "Enter" || event.key === " ") go(message.sequence);
    else if (event.key === "Escape" && shown !== null) close();
    else return;
    event.preventDefault();
    event.stopPropagation();
  };

  return (
    /* in the scroller, so a wheel over the dashes still scrolls it, and no
       taller than nothing, so it adds nothing to what scrolls */
    <div className="pointer-events-none sticky top-[42%] z-10 h-0">
      <div className="absolute top-0 left-0 -translate-y-1/2">
        <div
          role="slider"
          tabIndex={0}
          aria-label="Your messages"
          aria-orientation="vertical"
          /* the oldest is at the top, where a slider's highest value is */
          aria-valuemin={1}
          aria-valuemax={count}
          aria-valuenow={count - index}
          aria-valuetext={words(message)}
          aria-describedby={shown === null ? undefined : aboutId}
          /* narrower than the gutter, so it never lies over the text */
          className="pointer-events-auto flex max-h-[45dvh] w-7 cursor-pointer touch-none flex-col rounded-md pl-1 outline-none select-none focus-visible:ring-2 focus-visible:ring-ring/50"
          /* what a finger or a pen left behind for its click is old by now */
          onPointerEnter={() => {
            pointer.current.sequence = null;
          }}
          onPointerDown={(event) => {
            pointer.current.pressed = true;
            point(event);
          }}
          onPointerMove={point}
          onPointerUp={(event) => {
            /* a press can leave and come back before it ends */
            point(event);
            pointer.current.pressed = false;
          }}
          onPointerLeave={(event) => {
            pointer.current.pressed = false;
            /* a finger or a pen leaves before its click comes */
            if (event.pointerType === "mouse") pointer.current.sequence = null;
            close();
          }}
          /* a press leaves the focus where it was */
          onMouseDown={(event) => event.preventDefault()}
          onClick={press}
          onFocus={(event) => {
            if (event.currentTarget.matches(":focus-visible"))
              show(messages[current]!.sequence);
          }}
          onBlur={close}
          onKeyDown={step}
        >
          {Array.from({ length: dashes }, (_, dash) => {
            const wave =
              pointedDash === null
                ? REST
                : (WAVE[Math.abs(dash - pointedDash)] ?? REST);
            const isCurrent = dash === currentDash;
            return (
              <span
                key={dash}
                data-current={isCurrent || undefined}
                className="flex min-h-0 shrink grow-0 basis-2.5 items-center"
              >
                <span
                  className={cn(
                    "h-0.5 w-6 origin-left rounded-full motion-safe:transition-[transform,background-color] motion-safe:duration-100 motion-safe:ease-out",
                    isCurrent || dash === pointedDash
                      ? "bg-foreground"
                      : "bg-muted-foreground/45",
                  )}
                  style={{
                    transform: `scaleX(${isCurrent ? Math.max(wave, CURRENT) : wave})`,
                  }}
                />
              </span>
            );
          })}
        </div>
        {pointedDash !== null && (
          <div
            data-testid="session-timeline-preview"
            className="absolute left-9 w-80 rounded-2xl bg-popover p-3.5 text-sm leading-5 text-popover-foreground shadow-xl ring-1 ring-foreground/10 duration-100 animate-in fade-in-0 motion-reduce:animate-none dark:ring-foreground/20"
            style={beside((pointedDash + 0.5) / dashes)}
          >
            <p className="line-clamp-2 font-medium break-words">{words(message)}</p>
            <div id={aboutId} className="text-muted-foreground">
              {reply && (
                <p className="mt-1 line-clamp-3 break-words">
                  <MarkdownWords>{reply}</MarkdownWords>
                </p>
              )}
              {sentAt && <p className="mt-1.5 text-xs">{sentAt}</p>}
            </div>
          </div>
        )}
      </div>
    </div>
  );
});

const words = (message: OutlineMessage) => message.text || "No text";

/* a card beside its dash, kept near the strip's own height: it hangs from
   the first ones, stands on the last ones, and is level with those between */
const beside = (down: number) => ({
  top: `${down * 100}%`,
  transform: `translateY(-${15 + down * 70}%)`,
});
