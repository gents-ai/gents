import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { Toaster } from "@gents/ui/components/sonner";
import { toast } from "sonner";
import { afterEach, describe, expect, it } from "vitest";

import { plainError } from "../src/lib/plainError";
import { shownFailure } from "../src/hooks/actionFailure";
import { toastFailure } from "../src/ui/lib/failure";

const bridge = (code: string, message: string) =>
  Object.assign(new Error(message), { code });

afterEach(() => {
  toast.dismiss();
  cleanup();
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
