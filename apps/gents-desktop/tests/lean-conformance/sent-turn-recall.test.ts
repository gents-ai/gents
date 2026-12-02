import { describe, expect, it } from "vitest";

import type { ChatWorkflowState } from "@source-inc/gents-desktop-chat";

import {
  retireObservedTurns,
  workflowOnSelect,
  type SentTurnRecall,
} from "../../src/hooks/sentTurnRecall";
import { loadLeanFamilyCases } from "./leanGenerator";

type Entry = { session: number; request: number };
type Workflow = { kind: string; session: number | null; request: number | null };
type Observation = {
  latest: number | null;
  queued: number[];
  pending_queue: number[];
  folded: number[];
};

const NODE = "node";
const session = (id: number) => `s${id}`;
const request = (id: number) => `r${id}`;

const recallOf = (entries: Entry[]): SentTurnRecall =>
  entries.map((entry) => ({
    nodeDid: NODE,
    sessionId: session(entry.session),
    requestId: request(entry.request),
    rememberedAt: 0,
  }));

function workflowOf(w: Workflow): ChatWorkflowState {
  switch (w.kind) {
    case "submittingRequest":
      return {
        kind: "submittingRequest",
        nodeDid: NODE,
        sessionId: w.session === null ? null : session(w.session),
      };
    case "awaitingObservation":
      return {
        kind: "awaitingObservation",
        nodeDid: NODE,
        sessionId: session(w.session!),
        requestId: request(w.request!),
      };
    case "blocked":
      return { kind: "blocked", reason: "inconsistentTurnObservation" };
    default:
      return { kind: "ready" };
  }
}

function named(w: ChatWorkflowState): Workflow {
  switch (w.kind) {
    case "submittingRequest":
      return {
        kind: w.kind,
        session: w.sessionId ? Number(w.sessionId.slice(1)) : null,
        request: null,
      };
    case "awaitingObservation":
      return {
        kind: w.kind,
        session: Number(w.sessionId.slice(1)),
        request: Number(w.requestId.slice(1)),
      };
    default:
      return { kind: w.kind, session: null, request: null };
  }
}

describe("generated sent turn recall", () => {
  it("drives workflowOnSelect with every Lean case", async () => {
    const cases = await loadLeanFamilyCases<{
      input: { recall: Entry[]; selected: number; workflow: Workflow };
      expected: Workflow;
    }>("families::sent_turn_recall_contracts_select::cases()");
    expect(cases).toHaveLength(56);
    for (const { input, expected } of cases) {
      const next = workflowOnSelect(
        recallOf(input.recall),
        NODE,
        session(input.selected),
        workflowOf(input.workflow),
      );
      expect(named(next), JSON.stringify(input)).toEqual(expected);
    }
  }, 600_000);

  it("drives retireObservedTurns with every Lean case", async () => {
    const cases = await loadLeanFamilyCases<{
      input: { recall: Entry[]; observation: Observation };
      expected: Entry[];
    }>("families::sent_turn_recall_contracts_retire::cases()");
    expect(cases).toHaveLength(28);
    for (const { input, expected } of cases) {
      const o = input.observation;
      /* the read of session 1 shows a request as its latest, queued or folded turn */
      const shown = new Set(
        [o.latest, ...o.queued, ...o.pending_queue, ...o.folded]
          .filter((id): id is number => id !== null)
          .map(request),
      );
      const kept = retireObservedTurns(
        recallOf(input.recall),
        { nodeDid: NODE, sessionId: session(1) },
        (requestId) => shown.has(requestId),
      );
      expect(
        kept.map((turn) => ({
          session: Number(turn.sessionId.slice(1)),
          request: Number(turn.requestId.slice(1)),
        })),
        JSON.stringify(input),
      ).toEqual(expected);
    }
  }, 600_000);
});
