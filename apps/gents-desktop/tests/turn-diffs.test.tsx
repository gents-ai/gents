import { act, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { resetViewedFiles } from "@/ui/app/viewedFiles";
import type { ChangedFile } from "@/ui/lib/turnChanges";
import { TurnDiffs } from "@/ui/screens/TurnDiffs";
import { renderIn, testApp } from "./app-fixture";

/* a diff itself is drawn only in a browser */
vi.mock("@/ui/screens/RecordedDiffView", () => ({ default: () => null }));

const SCOPE = { nodeDid: "did:node", sessionId: "s" };
const file = (name: string): ChangedFile => ({
  path: `/p/${name}`,
  added: 1,
  removed: 0,
  edits: [
    {
      path: `/p/${name}`,
      requestId: "r",
      toolCallDocId: `edit-${name}`,
      added: 1,
      removed: 0,
    },
  ],
  whole: true,
});
const files = [file("parser.rs"), file("lexer.rs")];

/* a turn's changes, opened at `name` */
async function open(name: string) {
  const view = await act(async () =>
    renderIn(
      testApp(),
      <TurnDiffs
        shown={{ scope: SCOPE, turn: "t", files, path: `/p/${name}` }}
        onChoose={vi.fn()}
      />,
    ),
  );
  return { ...view, user: userEvent.setup() };
}
const section = (name: string) =>
  within(screen.getByRole("region", { name: `/p/${name}` }));
/* the header that folds the file comes before its menu */
const header = (name: string) => section(name).getAllByRole("button")[0]!;
const mark = async (
  user: ReturnType<typeof userEvent.setup>,
  name: string,
  item: string,
) => {
  await user.click(section(name).getByRole("button", { name: `${name} actions` }));
  await user.click(await screen.findByRole("menuitem", { name: item }));
};

describe("a turn's files", () => {
  beforeEach(() => {
    vi.stubGlobal(
      "IntersectionObserver",
      class {
        observe() {}
        disconnect() {}
      },
    );
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    resetViewedFiles();
  });

  it("opens a collapsed file again when it is chosen", async () => {
    const { user } = await open("parser.rs");
    await user.click(header("parser.rs"));
    expect(header("parser.rs")).toHaveAttribute("aria-expanded", "false");
    await user.click(screen.getByRole("button", { name: /^Choose a file/ }));
    await user.click(await screen.findByRole("menuitem", { name: /parser\.rs/ }));
    expect(header("parser.rs")).toHaveAttribute("aria-expanded", "true");
  });

  it("folds a viewed file away with a check, still so on a later visit, until not viewed", async () => {
    const first = await open("lexer.rs");
    expect(header("lexer.rs")).toHaveAttribute("aria-expanded", "true");
    await mark(first.user, "lexer.rs", "Mark as viewed");
    expect(header("lexer.rs")).toHaveAttribute("aria-expanded", "false");
    expect(section("lexer.rs").getByRole("img", { name: "Viewed" })).toBeVisible();
    first.unmount();

    const { user } = await open("parser.rs");
    expect(header("parser.rs")).toHaveAttribute("aria-expanded", "true");
    expect(header("lexer.rs")).toHaveAttribute("aria-expanded", "false");
    expect(section("lexer.rs").getByRole("img", { name: "Viewed" })).toBeVisible();
    await mark(user, "lexer.rs", "Mark as not viewed");
    expect(header("lexer.rs")).toHaveAttribute("aria-expanded", "true");
    expect(section("lexer.rs").queryByRole("img", { name: "Viewed" })).toBeNull();
  });
});
