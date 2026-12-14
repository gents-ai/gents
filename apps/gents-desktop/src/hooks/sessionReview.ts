import { useCallback, useEffect, useMemo } from "react";
import { useStore } from "zustand";
import { createStore } from "zustand/vanilla";
import type {
  DesktopApiAdapter,
  SessionReview,
} from "@source-inc/gents-desktop-client";
import type { SessionScope } from "../lib/recordedFiles";
import { useApp } from "../ui/app/AppContext";
import { keptFiles, useKeptFiles } from "../ui/app/keptFiles";
import {
  pendingCommands,
  pendingFiles,
  type PendingFile,
} from "../ui/lib/sessionReview";

type Held = { review: SessionReview | null; failed: boolean };

const reviews = createStore<Record<string, Held>>(() => ({}));
const latest = new Map<string, number>();

const keyOf = ({ nodeDid, sessionId }: SessionScope) =>
  JSON.stringify([nodeDid, sessionId]);

async function load(
  fetch: NonNullable<DesktopApiAdapter["fetchSessionReview"]>,
  scope: SessionScope,
) {
  const key = keyOf(scope);
  const turn = (latest.get(key) ?? 0) + 1;
  latest.set(key, turn);
  const read = await fetch(scope).then(
    (review) => ({ review, failed: false }),
    () => ({ review: reviews.getState()[key]?.review ?? null, failed: true }),
  );
  if (latest.get(key) === turn) reviews.setState({ [key]: read });
}

/** Reads what the session changed when it is opened and each time `moment`
    changes, such as when a turn ends. */
export function useSessionReviewReads(scope: SessionScope | null, moment: string) {
  const { api } = useApp();
  const nodeDid = scope?.nodeDid;
  const sessionId = scope?.sessionId;
  useEffect(() => {
    if (nodeDid && sessionId && api.fetchSessionReview)
      void load(api.fetchSessionReview, { nodeDid, sessionId });
  }, [api, nodeDid, sessionId, moment]);
}

export function useReloadSessionReview(scope: SessionScope) {
  const { api } = useApp();
  return useCallback(
    () =>
      api.fetchSessionReview ? load(api.fetchSessionReview, scope) : Promise.resolve(),
    [api, scope],
  );
}

const NOTHING: PendingFile[] = [];

/** What is left to review in a session; null until it is first read. */
export function usePendingReview(scope: SessionScope | null) {
  const held = useStore(reviews, (state) => (scope ? state[keyOf(scope)] : undefined));
  const kept = useKeptFiles();
  return useMemo(() => {
    const review = held?.review;
    if (!review) return { review: null, failed: held?.failed ?? false, files: NOTHING };
    const at = { nodeDid: review.nodeDid, sessionId: review.sessionId };
    return {
      review,
      failed: held.failed,
      files: pendingFiles(review, (path) => keptFiles.markOf(kept, at, path)),
      commands: pendingCommands(review, keptFiles.commandMarkOf(kept, at)),
    };
  }, [held, kept]);
}

export const resetSessionReviews = () => {
  reviews.setState({}, true);
  latest.clear();
};
