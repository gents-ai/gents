/* The open session's rows beyond its newest page, read by message number
   as the reader nears either end of what is drawn. One read at a time; a
   read that fails is made again shortly. */
import { useCallback, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useStore } from "zustand";
import { BridgeInvokeError } from "@source-inc/gents-desktop-client";
import type {
  RenderedTimelineItem,
  SessionRowsView,
  SessionRowsWindow,
} from "@source-inc/gents-desktop-client";
import { acceptsAsyncResult } from "../../hooks/observationOrdering";
import { createSessionHistory, historyScope } from "../../hooks/sessionStore";
import type { ShellStores } from "../../hooks/shellProjection";
import { applyRowsRead, drawnRows, noRows } from "./transcriptRows";

const RETRY_MS = [500, 1000, 2000, 4000];

const ownerKey = (nodeDid: string | null, sessionId: string | null) =>
  sessionId === null ? null : `${nodeDid ?? ""}\0${sessionId}`;

export function useHeldRows(
  nodeDid: string | null,
  sessionId: string | null,
  newest: readonly RenderedTimelineItem[],
  newestHasOlder: boolean,
  load: (window: SessionRowsWindow) => Promise<SessionRowsView | null>,
  stores?: ShellStores,
  oldestItemKey?: string | null,
) {
  const localKey = ownerKey(nodeDid, sessionId);
  const { local, shared } = useMemo(
    () => ({ local: createSessionHistory(localKey), shared: stores?.session.history }),
    [localKey, stores],
  );
  useLayoutEffect(() => local.clear, [local]);
  /* A first listing cannot vouch for pages already requested in this view.
     Keep their owner private until withdrawal or unmount. */
  const scope =
    stores && !local.following()
      ? (historyScope(stores, nodeDid, sessionId)?.shared ?? null)
      : null;
  const key = scope ?? localKey;
  const history = shared && scope ? shared : local;
  const { epoch, rows, owner } = useStore(history);
  const current = owner === key ? rows : null;
  const drawn = useMemo(
    () =>
      drawnRows(
        current ?? noRows(sessionId),
        [...newest],
        newestHasOlder,
        oldestItemKey,
      ),
    [current, sessionId, newest, newestHasOlder, oldestItemKey],
  );
  const [loading, setLoading] = useState<"older" | "newer" | "jump" | null>(null);
  const [failure, setFailure] = useState<{ message: string; denied: boolean } | null>(
    null,
  );
  const failedRead = useRef<(() => void) | null>(null);
  const busy = useRef(false);
  const lastWasJump = useRef(false);
  const failures = useRef(0);
  const retry = useRef<ReturnType<typeof setTimeout> | null>(null);

  const latest = useRef(0);
  const cancel = useCallback(() => {
    if (retry.current) clearTimeout(retry.current);
    latest.current += 1;
    busy.current = false;
    lastWasJump.current = false;
    failures.current = 0;
    failedRead.current = null;
    setLoading(null);
    setFailure(null);
  }, []);
  useLayoutEffect(() => cancel, [cancel, key, history, epoch]);

  /* `apply` lets the caller choose when the rows land, so rows added above
     the reader wait for the view to rest */
  const read = useCallback(
    (
      window: SessionRowsWindow,
      kind: "older" | "newer" | "jump",
      apply: (land: () => void) => void = (land) => land(),
      landed?: () => void,
    ) => {
      if (busy.current || history.getState().epoch !== epoch) return;
      if (stores && !history.follow(stores, nodeDid, sessionId, scope)) return;
      if (retry.current) clearTimeout(retry.current);
      busy.current = true;
      lastWasJump.current = kind === "jump";
      const mine = ++latest.current;
      setLoading(kind);
      setFailure(null);
      failedRead.current = null;
      const active = () =>
        acceptsAsyncResult(latest.current, mine) && history.getState().epoch === epoch;
      const settles = () => {
        if (!active()) return false;
        busy.current = false;
        setLoading(null);
        return true;
      };
      load(window).then(
        (view) => {
          if (!active()) return;
          if (!view || view.sessionId !== sessionId || view.nodeDid !== nodeDid) {
            settles();
            return;
          }
          if (view.unreadable) {
            settles();
            setFailure({ message: view.unreadable, denied: false });
            failedRead.current = () => read(window, kind, apply, landed);
            return;
          }
          failures.current = 0;

          apply(() => {
            if (!settles()) return;
            history.setState(({ owner, rows }) => ({
              owner: key,
              rows: applyRowsRead(
                owner === key && rows ? rows : noRows(sessionId),
                window,
                view,
              ),
            }));
            landed?.();
          });
        },
        (error: unknown) => {
          if (!settles()) return;
          const denied =
            error instanceof BridgeInvokeError && error.code === "permissionDenied";
          setFailure({
            message: denied
              ? "This conversation is not shared with this device."
              : "Couldn’t load these messages.",
            denied,
          });
          if (denied) {
            history.setState({ rows: null });
            return;
          }
          failedRead.current = () => read(window, kind, apply, landed);
          if (error instanceof BridgeInvokeError && error.retryable) {
            const delay = RETRY_MS[Math.min(failures.current, RETRY_MS.length - 1)]!;
            failures.current += 1;
            retry.current = setTimeout(() => read(window, kind, apply, landed), delay);
          }
        },
      );
    },
    [load, history, epoch, stores, nodeDid, sessionId, scope, key],
  );

  const { olderBefore, newerAfter } = drawn;
  const loadOlder = useCallback(
    (apply?: (land: () => void) => void) => {
      if (olderBefore !== null)
        read({ kind: "before", sequence: olderBefore }, "older", apply);
    },
    [olderBefore, read],
  );
  const loadNewer = useCallback(() => {
    if (newerAfter !== null) read({ kind: "after", sequence: newerAfter }, "newer");
  }, [newerAfter, read]);
  /* the page around a message, drawn apart from the newest page until the
     reads between close the gap */
  const jump = useCallback(
    (sequence: number, landed?: () => void) => {
      busy.current = false;
      read({ kind: "around", sequence }, "jump", undefined, landed);
    },
    [read],
  );
  const cancelJump = useCallback(() => {
    if (lastWasJump.current && (busy.current || failedRead.current)) cancel();
  }, [cancel]);
  const reset = useCallback(() => {
    if (history.getState().epoch === epoch) history.clear();
  }, [history, epoch]);

  const retryRead = useCallback(() => {
    if (retry.current) clearTimeout(retry.current);
    failedRead.current?.();
  }, []);

  return {
    ...drawn,
    loading,
    failure,
    retryRead,
    loadOlder,
    loadNewer,
    jump,
    cancelJump,
    reset,
  };
}
