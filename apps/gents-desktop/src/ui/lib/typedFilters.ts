import type { SessionState } from "./live";
import { matchesSource, matchesState, type SessionSource } from "./session-filter";
import type { SearchEntry } from "./search";

/* what each word after `is:` and `from:` narrows sessions to; the first name
   for a value is the one offered */
const IS: Record<string, SessionState> = {
  running: "working",
  waiting: "waiting",
  failed: "failed",
  stopped: "stopped",
  finished: "finished",
  working: "working",
  done: "finished",
};
const FROM: Record<string, SessionSource> = {
  me: "person",
  task: "task",
  session: "session",
};
const OFFERED_IS = ["running", "waiting", "failed", "stopped", "finished"];

/** What a filter can be of, in the order they are named to a person. */
export const FILTER_KEYS = ["is", "from", "agent", "node"] as const;
type Key = (typeof FILTER_KEYS)[number];
type Typed = { key: Key; value: string };

/** A query as typed: its filters, and the words left to search for. */
export type TypedQuery = { filters: Typed[]; text: string };

const TOKEN = /(?:^|(?<=\s))(is|from|agent|node):(?:"([^"]*)"?|(\S*))/gi;
const wanted = (value: string) => value.trim().toLowerCase();
const names = (words: object, value: string) =>
  Object.prototype.hasOwnProperty.call(words, value);

/** Reads `is:running`, `from:task`, `agent:engineer` and `node:"my laptop"` out
    of a query. A word after `is:` or `from:` that names nothing stays as text
    to search for. A filter with no value yet narrows nothing. */
export function readQuery(query: string): TypedQuery {
  const filters: Typed[] = [];
  const text = query.replace(
    TOKEN,
    (whole, name: string, quoted?: string, plain?: string) => {
      const key = name.toLowerCase() as Key;
      const value = wanted(quoted ?? plain ?? "");
      if (!value) return "";
      if (
        (key === "is" && !names(IS, value)) ||
        (key === "from" && !names(FROM, value))
      )
        return whole;
      filters.push({ key, value });
      return "";
    },
  );
  return { filters, text: text.trim() };
}

function holds(entry: SearchEntry, { key, value }: Typed): boolean {
  if (entry.kind !== "session") return false;
  switch (key) {
    case "is":
      return matchesState(entry.session, IS[value]!);
    case "from":
      return matchesSource(entry.session, FROM[value]!);
    case "agent":
      return entry.hay.rest[0]!.includes(value);
    case "node":
      return entry.hay.rest[1]!.includes(value);
  }
}

/** The sessions every filter allows. The same filter twice means either:
    `is:failed is:stopped` lists both. */
export function narrow(
  entries: readonly SearchEntry[],
  filters: readonly Typed[],
): readonly SearchEntry[] {
  if (filters.length === 0) return entries;
  const byKey = FILTER_KEYS.map((key) => filters.filter((f) => f.key === key)).filter(
    (group) => group.length > 0,
  );
  return entries.filter((entry) =>
    byKey.every((group) => group.some((filter) => holds(entry, filter))),
  );
}

const written = (key: Key, value: string) =>
  /\s/.test(value) ? `${key}:"${value}"` : `${key}:${value}`;

const OFFERED = 5;

/** The filters that complete the one being typed. */
export function offeredFilters(
  query: string,
  names: { agents: readonly string[]; nodes: readonly string[] },
): string[] {
  const last = /(?:^|\s)(is|from|agent|node):(?:"([^"]*)|([^"\s]*))$/i.exec(query);
  if (!last) return [];
  const key = last[1]!.toLowerCase() as Key;
  const started = (last[2] ?? last[3]!).toLowerCase();
  const values =
    key === "is"
      ? OFFERED_IS
      : key === "from"
        ? Object.keys(FROM)
        : key === "agent"
          ? names.agents
          : names.nodes;
  return [...new Set(values)]
    .filter((v) => v.toLowerCase().includes(started) && v.toLowerCase() !== started)
    .slice(0, OFFERED)
    .map((v) => written(key, v));
}

/** The query with this filter in place of the one being typed, if one is. */
export const withFilter = (query: string, filter: string) =>
  `${query.replace(/(?<=^|\s)(?:is|from|agent|node):(?:"[^"]*|[^"\s]*)$/i, "").trimEnd()} ${filter}`.trimStart() +
  (filter.endsWith(":") ? "" : " ");
