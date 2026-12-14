import { act, render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { TranscriptPanel } from "../src/ui/screens/Transcript";
import { NO_PARENT } from "../src/ui/screens/parentWork";
import { NO_WORKERS } from "../src/ui/screens/workers";
import { node, publish, testApp, withApp } from "./app-fixture";
import { sessionSnapshot, userMessage } from "./timeline-fixture";

const [profile] = node().inferenceProfiles;
const refused = sessionSnapshot({
  sessionId: "session-open",
  nodeDid: node().nodeDid,
  turnState: "running",
  inferenceActivity: "credits_required",
  inferenceRefusedModel: "model-a",
  timelineItems: [userMessage({ itemKey: "m1", content: "hello" })],
});

function panel(session = refused) {
  return (
    <TranscriptPanel
      inFlight
      scroller={null}
      workers={NO_WORKERS}
      parentWork={NO_PARENT}
      workerActions={{ interrupt: () => {} }}
      session={session}
    />
  );
}

describe("a request the provider refuses until the account buys credits", () => {
  it("keeps naming the refused model after the agent changes models", () => {
    const app = testApp({ deployments: [node()] });
    render(panel(), { wrapper: withApp(app) });
    expect(screen.getByTestId("credits-required")).toHaveTextContent(
      "model-a needs usage credits",
    );

    act(() =>
      publish(app, [
        node({
          inferenceProfiles: [
            { ...profile!, backend_id: "backend-b", model_name: "model-b" },
          ],
        }),
      ]),
    );
    expect(screen.getByTestId("credits-required")).toHaveTextContent(
      "model-a needs usage credits",
    );
  });

  it("clears once the request stops being refused", () => {
    const app = testApp({ deployments: [node()] });
    const view = render(panel(), { wrapper: withApp(app) });
    view.rerender(
      panel({ ...refused, inferenceActivity: "working", inferenceRefusedModel: null }),
    );
    expect(screen.queryByTestId("credits-required")).toBeNull();
  });
});
