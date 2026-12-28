import type { ClientStore, NodeOperation } from "./clientStore";
import { errorText } from "../lib/errorText";

/** ClientRuntimeAccess.rowOperation */
export function rowOperation(running: boolean, sameIntent: boolean, failed: boolean) {
  if (running) return sameIntent ? "busy" : "blocked";
  return sameIntent && failed ? "failed" : "idle";
}

export function nodeOperation(op: NodeOperation | undefined, intent: string | null) {
  const state = rowOperation(
    op?.error === null,
    op?.intent === intent,
    op?.error != null,
  );
  return {
    disabled: state === "busy" || state === "blocked",
    busy: state === "busy",
    error: state === "failed" ? op?.error : null,
  };
}

/** Claim before the first await, including address discovery. Dialog and
    menu actions (no request intent) report their own errors. */
export async function runNodeOperation(
  store: ClientStore,
  nodeDid: string,
  intent: string | null,
  work: () => Promise<unknown>,
) {
  const current = store.getState().nodeOperations.get(nodeDid);
  if (nodeOperation(current, intent).disabled) return false;
  function publish(op: NodeOperation | null) {
    store.setState(({ nodeOperations }) => {
      const next = new Map(nodeOperations);
      if (op) next.set(nodeDid, op);
      else next.delete(nodeDid);
      return { nodeOperations: next };
    });
  }
  publish({ intent, error: null });
  try {
    await work();
  } catch (cause) {
    if (intent === null) {
      publish(null);
      throw cause;
    }
    publish({ intent, error: errorText(cause) });
    return false;
  }
  publish(null);
  return true;
}
