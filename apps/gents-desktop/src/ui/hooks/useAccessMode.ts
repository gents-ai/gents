import { useCallback, useEffect, useRef, useState } from "react";
import type {
  AccessMode,
  AccessModeScope,
  AccessModeState,
} from "@source-inc/gents-desktop-client";

import { useApp } from "../app/AppContext";
import { errorText } from "../../lib/errorText";
import {
  type AccessRead,
  type LocalAccess,
  sameEntry,
} from "../screens/session/accessMode";

export type AccessTarget = {
  nodeDid: string;
  agentDid: string;
  folder: string;
  /** the chat, once its first message started it */
  sessionId: string | null;
};

const scopeOf = (target: AccessTarget): AccessModeScope => ({
  nodeDid: target.nodeDid,
  agentDid: target.agentDid,
  workspacePath: target.folder,
  ...(target.sessionId ? { sessionId: target.sessionId } : {}),
});

/** How long after a read that failed the next one goes out by itself. A
    chat the node does not list yet answers within the first of these; after
    the last, the read waits to be asked for. */
export const ACCESS_RETRY_AFTER_MS = [1_000, 3_000, 10_000] as const;

/** The access mode a chat runs under in its folder. There is no change feed
    for it: it is read when the chat, agent or folder changes and whenever
    `refresh` is called, and a write against a stale read is refused by the
    node. Writes go to the chat's own entry, never to the folder's default.
    A read that fails is reported as failed: no other read stands in for it. */
export function useAccessMode(target: AccessTarget | null) {
  const { actions } = useApp();
  const [state, setState] = useState<{ key: string; read: AccessRead } | null>(null);
  /* both belong to the chat they were about, and stay behind with it */
  const [writing, setWriting] = useState<string | null>(null);
  const [refused, setRefused] = useState<{ key: string; why: string } | null>(null);
  const key = target
    ? JSON.stringify([target.nodeDid, target.agentDid, target.folder, target.sessionId])
    : null;
  const latest = useRef({
    key,
    target,
    reads: 0,
    failures: 0,
    retry: undefined as ReturnType<typeof setTimeout> | undefined,
  });
  latest.current.key = key;
  latest.current.target = target;

  const read = useCallback(
    async (again: () => void) => {
      const { key: asked, target } = latest.current;
      clearTimeout(latest.current.retry);
      if (!asked || !target) return;
      const turn = ++latest.current.reads;
      let answer: AccessRead;
      try {
        answer = await actions.readAccessMode(scopeOf(target));
      } catch (error) {
        answer = { failed: errorText(error) };
      }
      if (latest.current.key !== asked || latest.current.reads !== turn) return;
      setState({ key: asked, read: answer });
      if (!("failed" in answer)) {
        latest.current.failures = 0;
        return;
      }
      const wait = ACCESS_RETRY_AFTER_MS[latest.current.failures];
      if (wait === undefined) return;
      latest.current.failures += 1;
      latest.current.retry = setTimeout(again, wait);
    },
    [actions],
  );
  /** a read someone asked for: it starts the count of automatic ones over */
  const refresh = useCallback(async () => {
    latest.current.failures = 0;
    const retry = () => void read(retry);
    await read(retry);
  }, [read]);

  useEffect(() => {
    setRefused(null);
    void refresh();
    const held = latest.current;
    return () => clearTimeout(held.retry);
  }, [key, refresh]);

  const write = useCallback(
    async (based: LocalAccess, mode: AccessMode | null): Promise<boolean> => {
      const { key: asked, target } = latest.current;
      const shown = state?.key === asked ? state.read : null;
      const sessionId = target?.sessionId;
      /* only against the read on screen: one that was replaced since is no
         longer what the choice was made on */
      if (
        !asked ||
        !target ||
        !sessionId ||
        writing === asked ||
        !shown ||
        "failed" in shown ||
        shown.kind !== "local" ||
        !sameEntry(shown, based)
      )
        return false;
      const request = {
        scope: {
          nodeDid: target.nodeDid,
          agentDid: target.agentDid,
          workspacePath: target.folder,
          sessionId,
        },
        expectedRevision: based.revision,
        expectedWorkspacePath: based.workspacePath,
      };
      setWriting(asked);
      setRefused(null);
      let done = false;
      try {
        const next: AccessModeState = mode
          ? await actions.saveAccessMode({
              ...request,
              expectedInherited: based.inherited,
              mode,
            })
          : await actions.forgetRememberedCommands(request);
        done = true;
        if (latest.current.key === asked) {
          /* the write answers with the entry as it now stands; a read that
             went out before it must not land over that */
          latest.current.reads += 1;
          setState({ key: asked, read: next });
        }
      } catch (error) {
        if (latest.current.key === asked) {
          setRefused({ key: asked, why: errorText(error) });
          /* refused against what was read, so read again */
          await refresh();
        }
      }
      setWriting((now) => (now === asked ? null : now));
      return done && latest.current.key === asked;
    },
    [actions, refresh, state, writing],
  );

  return {
    /** null until the first read for this target answers */
    read: state && state.key === key ? state.read : null,
    /** a save or forget for this chat is out */
    busy: writing !== null && writing === key,
    /** why the last save or forget for this chat was refused */
    refusal: refused && refused.key === key ? refused.why : null,
    refresh,
    /** both go out against `based`, the read the choice was made on, and
        only while it is still the one shown */
    save: (based: LocalAccess, mode: AccessMode) => write(based, mode),
    forgetCommands: (based: LocalAccess) => write(based, null),
  };
}
