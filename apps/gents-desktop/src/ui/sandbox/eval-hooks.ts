/* Reactive reads over `ctx.eval`, for eval-capable pages (`capabilities: ["eval"]`).
   `useEvalCatalog` loads installed eval definitions and configured inference
   profiles on the active connected node; `useEvalRun` loads a run's live detail
   and subscribes to its SSE stream until completion. */
import { useCallback, useEffect, useRef, useState } from "react";
import type {
  EvalCatalogResponse,
  EvalRunDetailResponse,
  EvalRunWatchEvent,
} from "@source-inc/gents-desktop-client";

import type { UxContext } from "./contract";

export type EvalStreamStatus =
  "off" | "live" | "reconnecting" | "complete" | "unavailable";

export interface EvalCatalogState {
  data: EvalCatalogResponse | null;
  error: string | null;
  loading: boolean;
  updatedAt: number | null;
  refresh: () => void;
}

export interface UseEvalCatalogOptions {
  /** skip while false */
  enabled?: boolean;
  /** poll interval in ms; 0 disables polling (default 0) */
  intervalMs?: number;
}

export function useEvalCatalog(
  ctx: UxContext,
  options: UseEvalCatalogOptions = {},
): EvalCatalogState {
  const { enabled = true, intervalMs = 0 } = options;
  const [state, setState] = useState<{
    data: EvalCatalogResponse | null;
    error: string | null;
    loading: boolean;
    updatedAt: number | null;
  }>({
    data: null,
    error: null,
    loading: enabled,
    updatedAt: null,
  });
  const [tick, setTick] = useState(0);
  const [node, setNode] = useState(() => ctx.eval?.nodeDid ?? null);
  const generation = useRef(0);

  const refresh = useCallback(() => setTick((n) => n + 1), []);

  useEffect(() => {
    const sync = () => {
      const next = ctx.eval?.nodeDid ?? null;
      setNode((prev) => (prev === next ? prev : next));
    };
    sync();
    return ctx.onEvent("shell-changed", sync);
  }, [ctx]);

  useEffect(() => {
    if (!enabled) return;
    const evalPort = ctx.eval;
    if (!evalPort) {
      setState({
        data: null,
        error: 'This page does not declare the "eval" capability.',
        loading: false,
        updatedAt: null,
      });
      return;
    }
    const mine = ++generation.current;
    let stale = false;
    setState((prev) => ({ ...prev, loading: true }));
    evalPort
      .catalog()
      .then((catalog) => {
        if (stale || generation.current !== mine) return;
        setState({
          data: catalog,
          error: null,
          loading: false,
          updatedAt: Date.now(),
        });
      })
      .catch((error: unknown) => {
        if (stale || generation.current !== mine) return;
        setState((prev) => ({
          ...prev,
          error: error instanceof Error ? error.message : String(error),
          loading: false,
        }));
      });
    return () => {
      stale = true;
    };
  }, [ctx, enabled, tick, node]);

  useEffect(() => {
    if (!enabled || intervalMs <= 0) return;
    const timer = setInterval(refresh, intervalMs);
    return () => clearInterval(timer);
  }, [enabled, intervalMs, refresh]);

  return { ...state, refresh };
}

export interface EvalRunState {
  data: EvalRunDetailResponse | null;
  error: string | null;
  loading: boolean;
  stream: EvalStreamStatus;
  streamError: string | null;
  updatedAt: number | null;
  refresh: () => void;
}

export interface UseEvalRunOptions {
  /** skip while false */
  enabled?: boolean;
  /** subscribe to SSE stream updates; default true */
  live?: boolean;
}

export function useEvalRun(
  ctx: UxContext,
  runId: string | null | undefined,
  options: UseEvalRunOptions = {},
): EvalRunState {
  const { enabled = true, live = true } = options;
  const activeRunId = runId?.trim() || null;
  const [state, setState] = useState<{
    data: EvalRunDetailResponse | null;
    error: string | null;
    loading: boolean;
    updatedAt: number | null;
  }>({
    data: null,
    error: null,
    loading: Boolean(enabled && activeRunId),
    updatedAt: null,
  });
  const [stream, setStream] = useState<{
    status: EvalStreamStatus;
    error: string | null;
  }>({ status: "off", error: null });
  const [tick, setTick] = useState(0);
  const [node, setNode] = useState(() => ctx.eval?.nodeDid ?? null);
  const generation = useRef(0);

  const refresh = useCallback(() => setTick((n) => n + 1), []);

  useEffect(() => {
    const sync = () => {
      const next = ctx.eval?.nodeDid ?? null;
      setNode((prev) => (prev === next ? prev : next));
    };
    sync();
    return ctx.onEvent("shell-changed", sync);
  }, [ctx]);

  useEffect(() => {
    if (!enabled || !activeRunId) {
      setState({ data: null, error: null, loading: false, updatedAt: null });
      return;
    }
    const evalPort = ctx.eval;
    if (!evalPort) {
      setState({
        data: null,
        error: 'This page does not declare the "eval" capability.',
        loading: false,
        updatedAt: null,
      });
      return;
    }
    const mine = ++generation.current;
    let stale = false;
    setState((prev) => ({ ...prev, loading: true }));
    evalPort
      .runDetail(activeRunId)
      .then((detail) => {
        if (stale || generation.current !== mine) return;
        setState({
          data: detail,
          error: null,
          loading: false,
          updatedAt: Date.now(),
        });
      })
      .catch((error: unknown) => {
        if (stale || generation.current !== mine) return;
        setState((prev) => ({
          ...prev,
          error: error instanceof Error ? error.message : String(error),
          loading: false,
        }));
      });
    return () => {
      stale = true;
    };
  }, [ctx, activeRunId, enabled, tick, node]);

  useEffect(() => {
    setStream({ status: "off", error: null });
    const evalPort = ctx.eval;
    if (!enabled || !live || !activeRunId || !evalPort) return;
    let disposed = false;
    let stop: (() => void) | undefined;
    const cancel = () => {
      const fn = stop;
      stop = undefined;
      fn?.();
    };
    evalPort
      .streamRun(activeRunId, (event: EvalRunWatchEvent) => {
        if (disposed) return;
        if (event.kind === "snapshot") {
          generation.current += 1;
          setStream({ status: "live", error: null });
          setState({
            data: event.detail,
            error: null,
            loading: false,
            updatedAt: Date.now(),
          });
        } else if (event.kind === "complete") {
          setStream({ status: "complete", error: null });
          cancel();
        } else if (event.kind === "reconnecting") {
          setStream({ status: "reconnecting", error: null });
        } else {
          setStream({ status: "unavailable", error: event.message });
          cancel();
        }
      })
      .then((dispose) => {
        if (disposed) dispose();
        else {
          stop = dispose;
          setStream((prev) =>
            prev.status === "off" ? { status: "live", error: null } : prev,
          );
        }
      })
      .catch((error: unknown) => {
        if (!disposed) {
          setStream({
            status: "unavailable",
            error: error instanceof Error ? error.message : String(error),
          });
        }
      });
    return () => {
      disposed = true;
      cancel();
    };
  }, [ctx, activeRunId, enabled, live, node]);

  return { ...state, stream: stream.status, streamError: stream.error, refresh };
}
