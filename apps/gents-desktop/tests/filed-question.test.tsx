import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { RenderedToolCallView } from "@source-inc/gents-desktop-client";
import { FiledQuestion, filedQuestion } from "../src/ui/screens/FiledQuestion";
import { node, testApp, withApp } from "./app-fixture";
import { asked } from "./question-fixture";

const question = {
  prompt: "Which colour should the button be?",
  options: [
    { id: "red", label: "Red", description: "Matches the logo" },
    { id: "blue", label: "Blue" },
  ],
  allow_free_text: true,
  optional: true,
};

const call = (
  output: unknown,
  toolName = "ask",
  input: unknown = { title: "Colour", question },
) =>
  ({
    toolName,
    statusKind: "success",
    presentation: {
      kind: "generic",
      summary: null,
      input: JSON.stringify(input),
      output: output === null ? null : JSON.stringify(output),
    },
  }) as unknown as RenderedToolCallView;

const receipt = {
  outcome: "asked",
  question: { doc_id: "question-1", title: "Colour", status: "open" },
};

const show = (open: boolean) => {
  const filed = filedQuestion(call(receipt))!;
  const app = testApp({
    deployments: [
      node({
        nodeDid: "did:key:node",
        questions: open ? [asked("question-1", question)] : [],
      }),
    ],
  });
  render(<FiledQuestion questionId={filed.questionId} question={filed.question} />, {
    wrapper: withApp(app),
  });
};

describe("a question in the transcript", () => {
  it("reads the question an ask call put, under the id its result names", () => {
    expect(filedQuestion(call(receipt))).toMatchObject({
      questionId: "question-1",
      question: { prompt: "Which colour should the button be?" },
    });
    expect(filedQuestion(call(null))).toBeNull();
    expect(filedQuestion(call({ error: "refused" }))).toBeNull();
    expect(filedQuestion(call(receipt, "web_request"))).toBeNull();
    expect(filedQuestion(call(receipt, "ask", { title: "Colour" }))).toBeNull();
  });

  it("reads no question from a mailbox call, whatever it filed", () => {
    expect(
      filedQuestion(
        call(
          {
            item: { _docID: "item-1", kind: "ask", payload: JSON.stringify(question) },
          },
          "mailbox",
          { argv: ["ask"] },
        ),
      ),
    ).toBeNull();
  });

  it("shows the prompt, the choices and how it may be answered", () => {
    show(false);
    expect(screen.getByText("Which colour should the button be?")).toBeVisible();
    expect(screen.getByText("Red")).toBeVisible();
    expect(screen.getByText("Matches the logo")).toBeVisible();
    expect(screen.getByText("Blue")).toBeVisible();
    expect(screen.getByText("Or a written answer · Optional")).toBeVisible();
  });

  it("shows an open optional question without claiming the session is waiting", () => {
    show(true);
    expect(
      screen.getByText("Or a written answer · Optional · Open question"),
    ).toBeVisible();
    expect(screen.queryByText(/Waiting for your answer/)).toBeNull();
  });
});
