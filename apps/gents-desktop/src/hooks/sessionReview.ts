import { useCallback, useEffect, useMemo } from "react";
import { useStore } from "zustand";
import { createStore } from "zustand/vanilla";
import type {
  DesktopApiAdapter,
  SessionReview,
} from "@source-inc/gents-desktop-client";
import type { SessionScope } from "../lib/recordedFiles";
import { useApp } from "../ui/app/AppContext";
import { keptFiles, useKeptFiles, type KeptView } from "../ui/app/keptFiles";
import {
  pendingCommands,
  pendingFiles,
  withUndoNote,
  type PendingFile,
} from "../ui/lib/sessionReview";
import { writeDraft } from "./draftStore";
import { sessionDraftKey } from "./shellView";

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

/** The files of `review` left to review under the marks `kept`. */
export function pendingUnder(review: SessionReview, kept: KeptView): PendingFile[] {
  const at = { nodeDid: review.nodeDid, sessionId: review.sessionId };
  return pendingFiles(
    review,
    (path) => keptFiles.markOf(kept, at, path),
    keptFiles.horizonOf(kept, at),
  );
}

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
      files: pendingUnder(review, kept),
      commands: pendingCommands(
        review,
        keptFiles.commandMarkOf(kept, at),
        keptFiles.horizonOf(kept, at),
      ),
    };
  }, [held, kept]);
}

/** Undoing a reviewed file through the runtime, and telling the agent in
    the chat's draft which files were undone. */
export function useReviewUndo(scope: SessionScope) {
  const { api, drafts } = useApp();
  return useMemo(() => {
    const apply = api.undoReviewedFile;
    return {
      undo: apply
        ? (pending: PendingFile) =>
            apply({
              ...scope,
              path: pending.file.path,
              from: pending.from,
              through: pending.through,
            })
        : null,
      noteUndone: (paths: readonly string[]) =>
        writeDraft(drafts, sessionDraftKey(scope.nodeDid, scope.sessionId), (draft) =>
          withUndoNote(draft, paths),
        ),
    };
  }, [api, drafts, scope]);
}

export const resetSessionReviews = () => {
  reviews.setState({}, true);
  latest.clear();
};
