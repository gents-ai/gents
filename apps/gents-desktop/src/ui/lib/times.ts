/** How times of day are written: as the computer writes them, or always one
    way. */
export type TimeFormat = "system" | "12" | "24";

let chosen: TimeFormat = "system";
/* the system's own switch, where the shell can read it; a web view goes by
   the language alone */
let system24: boolean | null = null;

export const setTimeFormat = (format: TimeFormat) => {
  chosen = format;
};
export const setSystem24Hour = (on: boolean | null) => {
  system24 = on;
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
