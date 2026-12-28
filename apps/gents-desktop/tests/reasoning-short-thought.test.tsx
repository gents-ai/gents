import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { Reasoning } from "@/ui/screens/ActivityGroup";
import { Reply } from "@/ui/screens/Transcript";
import { assistantMessage, liveAssistant } from "./timeline-fixture";

const LONG = "First read the failing test, then the code it covers, then fix it.";

describe("a thought in the transcript", () => {
  it("reads as a line of text when short, with nothing to open", () => {
    render(<Reasoning text="Check the tests first." stateKey="a1" />);
    expect(screen.queryByRole("button")).toBeNull();
    expect(
      screen.getByText("Check the tests first.").closest("[data-find-part]"),
    ).toHaveAttribute("data-find-part", "reasoning:a1");
  });

  it("stays behind its toggle when longer", () => {
    render(<Reasoning text={LONG} />);
    const toggle = screen.getByRole("button", { name: /Thinking/ });
    expect(toggle).toHaveTextContent("13 words");
    expect(screen.queryByText(LONG)).toBeNull();
    fireEvent.click(toggle);
    expect(screen.getByText(LONG)).toBeInTheDocument();
  });

  it("keeps its toggle while it is still arriving, however few words have come", () => {
    const { unmount } = render(
      <Reply
        item={liveAssistant({
          itemKey: "a1",
          reasoning: "Check the tests",
          content: "",
        })}
      />,
    );
    expect(screen.getByRole("button", { name: /Thinking/ })).toBeInTheDocument();
    expect(screen.queryByText("Check the tests")).toBeNull();
    unmount();

    /* saved, the same three words are the whole thought */
    render(
      <Reply
        item={assistantMessage({
          itemKey: "a1",
          sequence: 1,
          reasoning: "Check the tests",
          content: "Done.",
        })}
      />,
    );
    expect(screen.queryByRole("button", { name: /Thinking/ })).toBeNull();
    expect(screen.getByText("Check the tests")).toBeInTheDocument();
  });
});
