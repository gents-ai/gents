const PLAIN = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
const ACCENTED = "áƀçðéƒĝĥíĵķĺɱñóþʠŕšţúṽŵẋýžÁƁÇÐÉƑĜĤÍĴĶĹṀÑÓÞɊŔŠŢÚṼŴẊÝŽ";
const ACCENTS = Object.fromEntries([...PLAIN].map((c, i) => [c, [...ACCENTED][i]!]));

/** A run of the catalog's English, accented, for a test language: every
    letter still reads, and text that skipped the catalog stands out plain. */
export const accent = (run: string) => run.replace(/[a-zA-Z]/g, (c) => ACCENTS[c] ?? c);

/** A whole message in a test language: bracketed, so a cut-off end shows,
    and about a third longer, as many translations run. Empty stays empty,
    so a message that says nothing still draws nothing. */
export function pseudo(formatted: string) {
  if (!formatted) return formatted;
  const room = Math.ceil(formatted.length * 0.3);
  return `[${formatted}${room ? " " + "·".repeat(room) : ""}]`;
}
