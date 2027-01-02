import list from "@/locales/languages.json";

/** A language with a folder of its own in src/locales. */
export type Listed = keyof typeof list;

/** The interface's language: a listed one, or a test language drawn from
    English (accented and padded, and that again read right to left) that
    shows text left out of the catalog and layouts that assume left to
    right. */
export type Language = Listed | "en-XA" | "ar-XB";

/** Each listed language by its own name; a sample is not checked by anyone
    who speaks it. */
export const LISTED: Record<
  Listed,
  { name: string; direction: string; sample?: boolean }
> = list;

export const LANGUAGES: readonly Language[] = [
  ...(Object.keys(LISTED) as Listed[]),
  "en-XA",
  "ar-XB",
];

export const isListed = (lang: Language): lang is Listed => lang in LISTED;

export const directionOf = (lang: Language) =>
  isListed(lang) ? LISTED[lang].direction : lang === "ar-XB" ? "rtl" : "ltr";
