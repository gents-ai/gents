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

/** Claim the request row before the first await, including address discovery. */
export async function runNodeOperation(
  store: ClientStore,
  nodeDid: string,
  intent: string,
  requestAgain: boolean,
  work: () => Promise<void>,
) {
  const current = store.getState().nodeOperations.get(nodeDid);
  if (nodeOperation(current, intent).disabled) return;
  function publish(op: NodeOperation | null) {
    store.setState(({ nodeOperations }) => {
      const next = new Map(nodeOperations);
      if (op) next.set(nodeDid, op);
      else next.delete(nodeDid);
      return { nodeOperations: next };
    });
  }
  publish({ intent, requestAgain, error: null });
  try {
    await work();
    publish(null);
  } catch (cause) {
    publish({ intent, requestAgain, error: errorText(cause) });
  }
}
