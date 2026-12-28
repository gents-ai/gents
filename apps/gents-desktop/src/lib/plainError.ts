import type { BridgeInvokeError } from "@source-inc/gents-desktop-client";
import { errorText } from "./errorText";

type BridgeErrorCode = BridgeInvokeError["code"];

/* what went wrong, for the failures whose own text is the runtime's rather
   than something to act on */
const REASONS: Partial<Record<BridgeErrorCode, string>> = {
  clientNotRunning: "Gents isn’t connected yet. Try again in a moment.",
  endpointUnreachable: "The node can’t be reached right now.",
  runtimeStillBooting: "The node is still starting. Try again in a moment.",
  storageFull:
    "The disk is full. Free some space, then restart Gents to reopen the same store.",
  transactionConflict: "Something else changed it at the same time. Try again.",
  projectionPending: "The node is still catching up. Try again in a moment.",
};

const CONFLICT_MAY_HAVE_SAVED =
  "Something else changed it at the same time, and this change may already have been saved. Check before trying again.";

const reasons = new Map<string, string>(Object.entries(REASONS));

/* Text written for a person is short prose. Rust paths and debug output, JSON,
   ids and long or many-line reports are not. */
const TECHNICAL =
  /::|[{}]|\n|\bdid:|\bbae[a-z0-9]{20}|\b[A-Z][A-Za-z]+\(|\bError:|os error/;
const PROSE_LIMIT = 200;

const readsAsProse = (text: string) =>
  text.length <= PROSE_LIMIT && !TECHNICAL.test(text);

/** A failure in plain words. `reason` is null when nothing is known that a
    person could use; `detail` is the original text wherever `reason` isn't it. */
export function plainError(error: unknown): {
  reason: string | null;
  detail: string | null;
} {
  const text = errorText(error).trim();
  const bridge = error as { code?: unknown; retryable?: unknown } | null | undefined;
  const code = bridge?.code;
  const known =
    code === "transactionConflict" && bridge?.retryable === false
      ? CONFLICT_MAY_HAVE_SAVED
      : typeof code === "string"
        ? reasons.get(code)
        : undefined;
  if (known) return { reason: known, detail: text || null };
  return readsAsProse(text)
    ? { reason: text || null, detail: null }
    : { reason: null, detail: text };
}
