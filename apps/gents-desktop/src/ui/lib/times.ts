import { useSyncExternalStore } from "react";

/** How times of day are written: as the computer writes them, or always one
    way. */
export type TimeFormat = "system" | "12" | "24";

let chosen: TimeFormat = "system";
/* the system's own switch, where the shell can read it; a web view goes by
   the language alone */
let system24: boolean | null = null;

const views = new Set<() => void>();
const written = () => `${chosen} ${system24}`;
const change = (set: () => void) => {
  const before = written();
  set();
  if (written() !== before) views.forEach((draw) => draw());
};

export const setTimeFormat = (format: TimeFormat) =>
  change(() => {
    chosen = format;
  });
export const setSystem24Hour = (on: boolean | null) =>
  change(() => {
    system24 = on;
  });

const follow = (draw: () => void) => {
  views.add(draw);
  return () => views.delete(draw);
};

/** For a component that shows a time: draws it again once times are written
    another way, chosen here or in another window, or once the system's own
    clock is read, which is after the first draw. */
export const useTimeFormat = () => {
  useSyncExternalStore(follow, written);
};

function hours(): Intl.DateTimeFormatOptions {
  const on = chosen === "system" ? system24 : chosen === "24";
  return on === null ? {} : { hourCycle: on ? "h23" : "h12" };
}

type Moment = Date | number | string;

/** The time of day alone: "3:05 PM", or "15:05". */
export const timeOfDay = (
  at: Moment,
  options: Intl.DateTimeFormatOptions = { hour: "numeric", minute: "2-digit" },
) => new Date(at).toLocaleTimeString(undefined, { ...options, ...hours() });

/** A date with its time; by default in full, in figures. */
export const dateAndTime = (at: Moment, options: Intl.DateTimeFormatOptions = {}) =>
  new Date(at).toLocaleString(undefined, { ...options, ...hours() });

/** The time a message was sent, with its date when that isn't today. Null for
    one that can't be read. */
export function messageTime(at: string): string | null {
  const date = new Date(at);
  if (Number.isNaN(date.getTime())) return null;
  const time = timeOfDay(date, { hour: "2-digit", minute: "2-digit" });
  return date.toDateString() === new Date().toDateString()
    ? time
    : `${date.toLocaleDateString(undefined, { month: "short", day: "numeric" })} ${time}`;
}
