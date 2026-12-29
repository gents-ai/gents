import { useState } from "react";
import { toast } from "sonner";
import {
  BridgeInvokeError,
  type OwnerToolsRefusal,
} from "@source-inc/gents-desktop-client";
import { toastFailure } from "@/ui/lib/failure";
import { errorText } from "@/lib/errorText";

export type Problems<T> = Partial<Record<keyof T & string, string>>;

const NO_PROBLEMS = {};

export function problemOf(parse: () => unknown): string | undefined {
  try {
    parse();
    return undefined;
  } catch (e) {
    return errorText(e);
  }
}

const hasProblems = (problems: object) => Object.values(problems).some(Boolean);

export function focusFirstProblem(
  problems: Partial<Record<string, string>>,
  fields: Partial<Record<string, string>> = {},
): boolean {
  if (!hasProblems(problems)) return false;
  const element = Object.entries(fields)
    .flatMap(([field, id]) =>
      problems[field] && id ? [document.getElementById(id)] : [],
    )
    .reduce<HTMLElement | null>(
      (first, el) =>
        el &&
        (!first || el.compareDocumentPosition(first) & Node.DOCUMENT_POSITION_FOLLOWING)
          ? el
          : first,
      null,
    );
  /* a field folded away in a disclosure is opened to be shown */
  for (
    let fold = element?.closest("details");
    fold;
    fold = fold.parentElement?.closest("details")
  )
    fold.open = true;
  element?.focus();
  return true;
}

export function useDraft<T extends object>(
  saved: T,
  persist: (next: T, intent?: unknown) => Promise<unknown>,
  options: {
    isNew?: boolean;
    problems?: (draft: T) => Problems<T>;
  } = {},
) {
  const [draft, setDraft] = useState<T>(saved);
  const [baseline, setBaseline] = useState<T>(saved);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [ownerToolsRefusal, setOwnerToolsRefusal] = useState<OwnerToolsRefusal | null>(
    null,
  );
  const [created, setCreated] = useState(false);
  const savedKey = JSON.stringify(saved);
  const [followedKey, setFollowedKey] = useState(savedKey);
  if (followedKey !== savedKey) {
    setFollowedKey(savedKey);
    if (JSON.stringify(draft) === JSON.stringify(baseline)) setDraft(saved);
    setBaseline(saved);
  }
  const dirty =
    (options.isNew === true && !created) ||
    JSON.stringify(draft) !== JSON.stringify(baseline);
  const problems: Problems<T> = options.problems?.(draft) ?? NO_PROBLEMS;
  const save = async (intent?: unknown): Promise<boolean> => {
    if (!dirty || saving || hasProblems(problems)) return false;
    setSaving(true);
    setError(null);
    setOwnerToolsRefusal(null);
    try {
      const result = await persist(draft, intent);
      setBaseline(draft);
      setCreated(true);
      const said = result as {
        savedToast?: string;
        savedAction?: { label: string; onClick: () => void };
      } | null;
      if (said && typeof said === "object" && typeof said.savedToast === "string")
        toast(
          said.savedToast,
          said.savedAction ? { action: said.savedAction } : undefined,
        );
      else toast("Saved");
      return true;
    } catch (e) {
      const message = errorText(e);
      setError(message);
      setOwnerToolsRefusal(e instanceof BridgeInvokeError ? e.ownerToolsRefusal : null);
      toastFailure("save", e);
      return false;
    } finally {
      setSaving(false);
    }
  };
  const set = <K extends keyof T>(k: K, v: T[K]) => {
    setError(null);
    setOwnerToolsRefusal(null);
    setDraft((d) => ({ ...d, [k]: v }));
  };
  const reset = () => {
    setDraft(baseline);
    setError(null);
    setOwnerToolsRefusal(null);
  };
  return {
    draft,
    set,
    dirty,
    saving,
    error,
    ownerToolsRefusal,
    problems,
    save,
    reset,
  };
}

export type DraftState<T extends object> = ReturnType<typeof useDraft<T>>;

export const fromLines = (text: string) =>
  text
    .split(/[\n,]/)
    .map((s) => s.trim())
    .filter(Boolean);
export const str = (n: number | null | undefined) => (n == null ? "" : String(n));

export function optionalInteger(
  label: string,
  value: string,
  bounds: { min?: number; max?: number } = {},
) {
  const text = value.trim();
  if (!text) return null;
  if (!/^-?\d+$/.test(text)) throw new Error(`${label} must be a whole number`);
  const parsed = Number(text);
  if (!Number.isSafeInteger(parsed)) throw new Error(`${label} is out of range`);
  if (bounds.min != null && parsed < bounds.min)
    throw new Error(`${label} must be ${bounds.min} or more`);
  if (bounds.max != null && parsed > bounds.max)
    throw new Error(`${label} must be ${bounds.max} or less`);
  return parsed;
}

export function requiredInteger(
  label: string,
  value: string,
  bounds: { min?: number; max?: number } = {},
) {
  const parsed = optionalInteger(label, value, bounds);
  if (parsed === null) throw new Error(`${label} is required`);
  return parsed;
}

export function optionalNumber(
  label: string,
  value: string,
  bounds: { min?: number; max?: number } = {},
) {
  const text = value.trim();
  if (!text) return null;
  const parsed = Number(text);
  if (!Number.isFinite(parsed)) throw new Error(`${label} must be a number`);
  if (bounds.min != null && parsed < bounds.min)
    throw new Error(`${label} must be ${bounds.min} or more`);
  if (bounds.max != null && parsed > bounds.max)
    throw new Error(`${label} must be ${bounds.max} or less`);
  return parsed;
}

export function requiredHttpUrl(label: string, value: string) {
  const text = value.trim();
  if (!text) throw new Error(`${label} is required`);
  let parsed: URL;
  try {
    parsed = new URL(text);
  } catch {
    throw new Error(`${label} must be a valid URL`);
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:")
    throw new Error(`${label} must use http or https`);
  return text.replace(/\/$/, "");
}

export function optionalAbsolutePath(label: string, value: string) {
  const text = value.trim();
  if (!text) return null;
  if (!text.startsWith("/") && !/^[A-Za-z]:[\\/]/.test(text))
    throw new Error(`${label} must be an absolute path`);
  return text;
}

const GRAPHQL_NAME = /^[_A-Za-z][_0-9A-Za-z]*$/;

export function requiredGraphqlName(label: string, value: string) {
  const text = value.trim();
  if (!text) throw new Error(`${label} is required`);
  if (!GRAPHQL_NAME.test(text)) throw new Error(`${label} must be a GraphQL name`);
  return text;
}

export function requiredGraphqlCollection(label: string, value: string) {
  const text = requiredGraphqlName(label, value);
  if (text.startsWith("__"))
    throw new Error(`${label} cannot use the reserved __ prefix`);
  return text;
}

export function optionalGraphqlFilter(label: string, value: string) {
  const text = value.trim();
  if (!text) return null;
  if (!text.startsWith("{")) throw new Error(`${label} must be an object literal`);
  const stack: string[] = [];
  let inString = false;
  let escaped = false;
  let closed = false;
  for (const character of text) {
    if (inString) {
      if (escaped) escaped = false;
      else if (character === "\\") escaped = true;
      else if (character === '"') inString = false;
      continue;
    }
    if (closed && !/\s/.test(character))
      throw new Error(`${label} has trailing content`);
    if (character === '"') inString = true;
    else if (character === "{" || character === "[") stack.push(character);
    else if (character === "}" || character === "]") {
      const opening = stack.pop();
      if (
        !opening ||
        (character === "}" && opening !== "{") ||
        (character === "]" && opening !== "[")
      )
        throw new Error(`${label} is unbalanced`);
      if (!stack.length) closed = true;
    } else if (!/[:,A-Za-z0-9_+.\-\s]/.test(character)) {
      throw new Error(`${label} contains an unsupported character`);
    }
  }
  if (inString || stack.length || !closed) throw new Error(`${label} is unclosed`);
  return text;
}

const CRON_RANGES = [
  [0, 59],
  [0, 23],
  [1, 31],
  [1, 12],
  [0, 7],
] as const;
const CRON_NAMES: Record<number, Record<string, number>> = {
  3: Object.fromEntries(
    [
      "JAN",
      "FEB",
      "MAR",
      "APR",
      "MAY",
      "JUN",
      "JUL",
      "AUG",
      "SEP",
      "OCT",
      "NOV",
      "DEC",
    ].map((name, index) => [name, index + 1]),
  ),
  4: Object.fromEntries(
    ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"].map((name, index) => [
      name,
      index,
    ]),
  ),
};

function cronValue(field: number, value: string) {
  const named = CRON_NAMES[field]?.[value.toUpperCase()];
  const parsed = named ?? (/^\d+$/.test(value) ? Number(value) : Number.NaN);
  const [minimum, maximum] = CRON_RANGES[field];
  if (!Number.isInteger(parsed) || parsed < minimum || parsed > maximum)
    throw new Error(`Cron field ${field + 1} has an invalid value: ${value}`);
  return parsed;
}

export function validateCronExpression(expression: string) {
  const text = expression.trim();
  const fields = text.split(/\s+/);
  if (fields.length !== 5)
    throw new Error("Cron expression must contain exactly 5 fields");
  fields.forEach((raw, field) => {
    for (const part of raw.split(",")) {
      if (!part) throw new Error(`Cron field ${field + 1} contains an empty item`);
      const [base, step, extra] = part.split("/");
      if (extra != null || (step != null && (!/^\d+$/.test(step) || Number(step) < 1)))
        throw new Error(`Cron field ${field + 1} has an invalid step`);
      if (base === "*") continue;
      const range = base.split("-");
      if (range.length > 2)
        throw new Error(`Cron field ${field + 1} has an invalid range`);
      const start = cronValue(field, range[0]);
      const end = range.length === 2 ? cronValue(field, range[1]) : start;
      if (start > end)
        throw new Error(`Cron field ${field + 1} has a descending range`);
    }
  });
  return text;
}

export function validateTimezone(timezone: string) {
  const zone = timezone.trim();
  if (!zone) throw new Error("Timezone is required");
  try {
    new Intl.DateTimeFormat("en-US", { timeZone: zone }).format();
  } catch {
    throw new Error("Timezone must be a valid IANA timezone");
  }
  return zone;
}

export function validateCronSchedule(expression: string, timezone: string) {
  return {
    expression: validateCronExpression(expression),
    timezone: validateTimezone(timezone),
  };
}

const RFC3339_TIMESTAMP =
  /^\d{4}-\d{2}-\d{2}[Tt ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:[Zz]|[+-]\d{2}:\d{2})$/;

export function validateOnceAt(value: string) {
  const text = value.trim();
  if (!text) throw new Error("Run at is required");
  if (!RFC3339_TIMESTAMP.test(text) || Number.isNaN(Date.parse(text)))
    throw new Error("Run at must be a valid RFC 3339 timestamp");
  return text;
}

export const newId = (prefix: string) => `${prefix}-${Date.now().toString(36)}`;
