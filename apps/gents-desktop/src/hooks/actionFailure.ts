import { errorText } from "../lib/errorText";
import { plainError } from "../lib/plainError";

/** Tells the person about a failure: a line in plain words and, where it
    isn't the whole of it, the original text to show under Details. */
export type ReportFailure = (message: string, detail?: string) => void;

export function actionFailure(label: string, error: unknown): string {
  return `Couldn’t ${label}: ${errorText(error)}`;
}

/** The same as a `ReportFailure` takes it. */
export function plainFailure(
  label: string,
  error: unknown,
): [message: string, detail?: string] {
  const { reason, detail } = plainError(error);
  const message = reason ? `Couldn’t ${label}: ${reason}` : `Couldn’t ${label}.`;
  return detail ? [message, detail] : [message];
}

const shownFailures = new WeakSet<object>();

export function shownFailure(error: unknown): object {
  const failure =
    typeof error === "object" && error !== null ? error : new Error(String(error));
  shownFailures.add(failure);
  return failure;
}

export function wasShown(error: unknown): boolean {
  return typeof error === "object" && error !== null && shownFailures.has(error);
}
