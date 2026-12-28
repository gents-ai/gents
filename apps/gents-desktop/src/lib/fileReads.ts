import type { DesktopApiAdapter } from "@source-inc/gents-desktop-client";
import { isUnreachable, type SessionScope } from "./recordedFiles";

type Fetch = NonNullable<DesktopApiAdapter["fetchToolFileChanges"]>;

/* The panel's reads go one at a time, the file the reader chose first and
   then the rest of its turn, so neither a turn with many files nor turns
   paged past hold up what is being looked at. Once a
   node cannot be reached, the reads still waiting for it fail at once
   rather than each waiting for the bridge to give up. */
const waiting: { file: string; call: string; start: () => Promise<void> }[] = [];
let running = false;
let preferred = "";
let shownCalls: ReadonlySet<string> = new Set();
const unreachable = new Map<string, string>();

export const fileId = (scope: SessionScope, path: string) =>
  [scope.nodeDid, scope.sessionId, path].join("\0");

/** Puts reads of `path` ahead of the other waiting reads. */
export function preferFile(scope: SessionScope, path: string) {
  preferred = fileId(scope, path);
}

export const forgetUnreachable = () => unreachable.clear();

/** Puts reads of these edits, the shown turn's, ahead of other turns'. */
export function preferEdits(edits: readonly { toolCallDocId: string }[]) {
  shownCalls = new Set(edits.map((edit) => edit.toolCallDocId));
}

const rank = ({ file, call }: { file: string; call: string }) =>
  (shownCalls.has(call) ? 2 : 0) + (file === preferred ? 1 : 0);

function next() {
  if (running || waiting.length === 0) return;
  const ranks = waiting.map(rank);
  const at = ranks.indexOf(Math.max(...ranks));
  const [read] = waiting.splice(at, 1);
  running = true;
  void read!.start().finally(() => {
    running = false;
    next();
  });
}

/** `fetch` for one file's reads, run through the panel's queue. */
export function queued(fetch: Fetch, file: string): Fetch {
  return (args) =>
    new Promise((resolve, reject) => {
      waiting.push({
        file,
        call: args.toolCallDocId,
        start: async () => {
          try {
            const reason = unreachable.get(args.nodeDid);
            if (reason) throw new Error(reason);
            resolve(await fetch(args));
          } catch (error) {
            if (isUnreachable(error)) unreachable.set(args.nodeDid, error.message);
            reject(error);
          }
        },
      });
      queueMicrotask(next);
    });
}
