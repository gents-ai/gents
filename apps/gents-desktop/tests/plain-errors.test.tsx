import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { Toaster } from "@gents/ui/components/sonner";
import { toast } from "sonner";
import { afterEach, describe, expect, it, vi } from "vitest";

import { plainError } from "@/lib/plainError";
import { shownFailure } from "@/hooks/actionFailure";
import { toastFailure } from "@/ui/lib/failure";

const bridge = (code: string, message: string, retryable?: boolean) =>
  Object.assign(new Error(message), {
    code,
    ...(retryable !== undefined && { retryable }),
  });

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  toast.dismiss();
  cleanup();
});

it("measures a pop-up again when its Details open", async () => {
  /* the page has no layout here, so the sizes are given */
  let sized = () => {};
  let height = 40;
  vi.stubGlobal(
    "ResizeObserver",
    class {
      constructor(run: () => void) {
        sized = run;
      }
      observe() {}
      disconnect() {}
    },
  );
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(
    () => height,
  );
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(
    () => ({ height }) as DOMRect,
  );
  render(<Toaster />);
  act(() => toastFailure("save it", bridge("endpointUnreachable", "os error 61")));
  const popup = (await screen.findByText("Details")).closest("li")!;
  const held = () => popup.style.getPropertyValue("--initial-height");
  expect(held()).toBe("40px");
  fireEvent.click(screen.getByText("Details"));
  height = 120;
  await act(async () => sized());
  await waitFor(() => expect(held()).toBe("120px"));
  expect(screen.getByText("os error 61")).toBeVisible();
  expect(screen.getAllByText("Details")).toHaveLength(1);
});

describe("a failure in plain words", () => {
  it("keeps text written for a person as it is", () => {
    expect(plainError(new Error("That name is taken"))).toEqual({
      reason: "That name is taken",
      detail: null,
    });
    expect(
      plainError(bridge("permissionDenied", "Only the owner can do that")),
    ).toEqual({ reason: "Only the owner can do that", detail: null });
  });

  it("says what a known failure means, keeping its own text", () => {
    expect(
      plainError(bridge("endpointUnreachable", "tcp connect error: os error 61")),
    ).toEqual({
      reason: "The node can’t be reached right now.",
      detail: "tcp connect error: os error 61",
    });
    expect(
      plainError(
        bridge(
          "storageFull",
          "Storage is full. Free disk space, then restart Gents to reopen the same store.",
        ),
      ),
    ).toEqual({
      reason:
        "The disk is full. Free some space, then restart Gents to reopen the same store.",
      detail:
        "Storage is full. Free disk space, then restart Gents to reopen the same store.",
    });
  });

  it("warns before retrying when a transaction conflict isn't repeatable", () => {
    expect(
      plainError(bridge("transactionConflict", "tx conflict (retryable)", true)),
    ).toEqual({
      reason: "Something else changed it at the same time. Try again.",
      detail: "tx conflict (retryable)",
    });
    expect(
      plainError(bridge("transactionConflict", "tx conflict (may have saved)", false)),
    ).toEqual({
      reason:
        "Something else changed it at the same time, and this change may already have been saved. Check before trying again.",
      detail: "tx conflict (may have saved)",
    });
  });

  it.each([
    "gents_store::Error: missing",
    'Backend({ "errors": [] })',
    "no document did:key:z6Mk",
    "one\ntwo",
    "word ".repeat(60),
  ])("puts technical text aside: %s", (text) => {
    expect(plainError(new Error(text))).toEqual({ reason: null, detail: text.trim() });
  });
});

describe("a failure's pop-up", () => {
  it("opens to the original text", async () => {
    render(<Toaster />);
    act(() => toastFailure("save", new Error("defra::Error: head mismatch")));
    expect(await screen.findByText("Couldn’t save.")).toBeTruthy();
    expect(screen.queryByText("defra::Error: head mismatch")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Details" }));
    expect(await screen.findByText("defra::Error: head mismatch")).toBeTruthy();
  });

  it("stays one line without more to say, and isn't shown twice", async () => {
    render(<Toaster />);
    act(() => toastFailure("stop", shownFailure(new Error("already told"))));
    act(() => toastFailure("save", new Error("That name is taken")));
    expect(await screen.findByText("Couldn’t save: That name is taken")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Details" })).toBeNull();
    expect(screen.queryByText(/already told/)).toBeNull();
  });
});
