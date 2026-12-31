/**
 * The interface's words, by language. English (src/locales/en) is the source;
 * every other language is a folder beside it, loaded when it is chosen, with
 * English in place of a message it lacks. All but English are offered only
 * behind the "languages" experimental feature. src/locales/README.md says how to
 * add one.
 *
 * For text a person reads in the app:
 * - A migrated screen takes every string from the catalog: `t(id, values)`
 *   from useT. Each message is a whole sentence or label with placeholders,
 *   never fragments joined in code, since word order differs between
 *   languages.
 * - Counts go through the message's `plural`, never an "s" added in code;
 *   choices through `select`.
 * - Times of day and dates go through lib/times.ts, not a message.
 * - Layout that depends on direction uses logical sides (`ms-`/`me-`,
 *   `ps-`/`pe-`, `start`/`end`), never left and right, so it mirrors in a
 *   right-to-left language.
 *
 * Text the model reads (prompts, tool text, help, errors that name the next
 * call) and text the runtime writes into a transcript stay English and
 * never go through the catalog: they are protocol, not interface.
 */
import { useEffect, useMemo } from "react";
import { useStore } from "zustand";
import { createStore } from "zustand/vanilla";

import { useLanguage } from "@/ui/preferences";
import settings from "@/locales/en/settings.json";
import { format, isolateEnglish, parse, type Part, type Values } from "./icu";
import { directionOf, isListed, type Language } from "./languages";
import type { MessageValues } from "./messages";
import { accent, pseudo } from "./pseudo";

export type MessageId = keyof MessageValues;

/* what suits every message an id may stand for: `never`, so no call, where
   one takes values and another takes none */
type Every<T> = (T extends unknown ? (value: T) => void : never) extends (
  value: infer All,
) => void
  ? All
  : never;

/** Reads a message with the values it names, or with none when it names
    none. */
export type Translate = <Id extends MessageId>(
  id: Id,
  ...values: MessageValues[Id] extends null ? [] : [values: Every<MessageValues[Id]>]
) => string;

type Catalog = Readonly<Record<string, string>>;

const en: Record<MessageId, string> = { ...settings };

const files = import.meta.glob<Catalog>(
  ["/src/locales/*/*.json", "!/src/locales/en/*.json"],
  {
    import: "default",
  },
);
const catalogs = createStore<Partial<Record<Language, Catalog>>>()(() => ({}));

async function load(lang: Language) {
  if (lang === "en" || !isListed(lang) || catalogs.getState()[lang]) return;
  const areas = Object.entries(files)
    .filter(([path]) => path.startsWith(`/src/locales/${lang}/`))
    .map(([, area]) => area());
  catalogs.setState({ [lang]: Object.assign({}, ...(await Promise.all(areas))) });
}

/* a message that is only text is kept as text, and one that can't be read as
   null, so neither is worked out again */
const read = new Map<string, Part[] | string | null>();
function partsOf(source: string) {
  let parts = read.get(source);
  if (parts === undefined) {
    try {
      const [first, ...rest] = (parts = parse(source));
      if (first?.kind === "text" && !rest.length) parts = first.text;
    } catch (error) {
      console.error("message not read", error);
      parts = null;
    }
    read.set(source, parts);
  }
  return parts;
}

const reported = new Set<string>();
/* null for a message that can't be written, said once: a mistake in a
   translation must not take the screen down */
function write(
  source: string,
  values: Values,
  locale: string,
  direction = "ltr",
  own?: typeof accent,
) {
  const parts = partsOf(source);
  if (parts === null) return null;
  if (typeof parts === "string") return own ? own(parts) : parts;
  try {
    return format(parts, values, locale, direction, own);
  } catch (error) {
    if (!reported.has(source)) console.error("message not written", error);
    reported.add(source);
    return null;
  }
}

/** Reads messages in `lang`, whose own text is `catalog`. */
export function translator(lang: Language, catalog?: Catalog): Translate {
  const direction = directionOf(lang);
  return (id, ...[given]) => {
    const values = (given ?? {}) as Values;
    const english = en[id];
    if (!isListed(lang))
      return pseudo(write(english, values, "en", direction, accent) ?? english);
    const own = catalog?.[id];
    const written = own ? write(own, values, lang, direction) : null;
    if (written !== null) return written;
    const fallback = write(english, values, "en") ?? english;
    return direction === "rtl" ? isolateEnglish(fallback) : fallback;
  };
}

/** The interface's messages for a component, the same function until the
    language or its text changes. */
export function useT(): Translate {
  const lang = useLanguage();
  const catalog = useStore(catalogs, (all) => all[lang]);
  return useMemo(() => translator(lang, catalog), [lang, catalog]);
}

/** Loads the interface's language, and keeps the document's language and
    direction with it, so the browser's text handling and logical sides
    follow. */
export function useDocumentLanguage() {
  const lang = useLanguage();
  useEffect(() => {
    const root = document.documentElement;
    root.lang = lang;
    root.dir = directionOf(lang);
    load(lang).catch((error: unknown) => console.error("language not loaded", error));
  }, [lang]);
}
