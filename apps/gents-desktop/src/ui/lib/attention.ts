import type { SessionSummary } from "@source-inc/gents-desktop-client";
import { seenMarks } from "@/app/sessionViews";
import { sessionKeyOf, type FleetState } from "../../hooks/fleetStore";
import { stateOf } from "./live";
import { isNew } from "./seen";

/** A failure of a top-level session, kept and not yet on screen here
    (Lean `Attention.sessionWaits`). */
export const sessionWaits = (s: SessionSummary) =>
  stateOf(s.turnState) === "failed" &&
  !s.archivedAt &&
  isNew(s, seenMarks.of(sessionKeyOf(s)), seenMarks.since());

/** How many things in the fleet wait on the person, as this device has
    seen them (Lean `Attention.count`). The menu bar icon is marked
    exactly while it is above zero. */
export function attentionCount(fleet: Pick<FleetState, "sessions">) {
  return Object.values(fleet.sessions).filter(sessionWaits).length;
}

/** How many sessions in the fleet are working, archived ones aside. */
export const workingCount = (fleet: Pick<FleetState, "sessions">) =>
  Object.values(fleet.sessions).filter(
    (s) => !s.archivedAt && stateOf(s.turnState) === "working",
  ).length;
