import { useState } from "react";
import { useStore } from "zustand";
import { useShallow } from "zustand/react/shallow";

import {
  configIsRead,
  hasSavedRemote,
  needsFirstRunSetup,
  projectFirstRunPhase,
  type FirstRunPhase,
} from "../lib/firstRun";
import { useApp } from "./AppContext";
import { supportsLocalManagedServer } from "../../lib/shellPlatform";

/** A client without a local init.json completes setup from its persisted
 * enrollment, independently of live route readiness after a restart, unless
 * this launch's repair retired a local node whose home is gone. */
export function useFirstRun(startupReady: boolean) {
  const { stores } = useApp();
  const localRuntimeAllowed = supportsLocalManagedServer();
  const facts = useStore(
    stores.client,
    useShallow((state) => {
      const snapshot = state.snapshot;
      const initConfigStatus = snapshot?.bootstrap.initConfigStatus;
      const initNodeDid = snapshot?.bootstrap.initNodeDid;
      return {
        generation: state.home.generation,
        hasSnapshot: snapshot !== null,
        initConfigStatus,
        needsSetup: snapshot !== null && needsFirstRunSetup(snapshot),
        remoteConfigured: snapshot !== null && hasSavedRemote(snapshot),
        authoritative:
          initConfigStatus === "configured" &&
          snapshot !== null &&
          configIsRead(snapshot, initNodeDid),
        localHomeLost: state.localNodeLost,
      };
    }),
  );
  const { generation } = facts;
  const isCurrent = () => stores.client.getState().home.generation === generation;
  const [held, setHeld] = useState<{ generation: number; phase: FirstRunPhase }>({
    generation,
    phase: "unknown",
  });
  let phase: FirstRunPhase = held.generation === generation ? held.phase : "unknown";
  if (phase === "unknown") {
    phase = projectFirstRunPhase(
      phase,
      startupReady && facts.hasSnapshot,
      facts.initConfigStatus,
      facts.needsSetup,
      facts.authoritative,
      localRuntimeAllowed,
      facts.remoteConfigured,
      facts.localHomeLost,
    );
  }
  if (held.generation !== generation || held.phase !== phase) {
    setHeld({ generation, phase });
  }
  return {
    phase,
    initConfigStatus: facts.initConfigStatus,
    settled: phase !== "unknown",
    isCurrent,
    finish: () => {
      if (!isCurrent()) return false;
      setHeld({ generation, phase: "done" });
      return true;
    },
  };
}
