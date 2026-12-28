import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useLayoutEffect } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { BridgeInvokeError } from "@source-inc/gents-desktop-client";

import { useDraft } from "../src/ui/screens/agent/draft";
import { DraftActions, TextRow } from "../src/ui/screens/agent/editors";

function Harness({
  persist,
  saved = { name: "Saved", enabled: true },
}: {
  persist: (next: { name: string; enabled: boolean }) => Promise<unknown>;
  saved?: { name: string; enabled: boolean };
}) {
  const draft = useDraft(saved, persist);
  return (
    <>
      <output data-testid="name">{draft.draft.name}</output>
      <output data-testid="enabled">{String(draft.draft.enabled)}</output>
      <button onClick={() => draft.set("name", "Draft")}>Edit text</button>
      <button onClick={() => draft.set("enabled", false)}>Edit choice</button>
      <TextRow
        id="name"
        label="Name"
        value={draft.draft.name}
        onChange={(v) => draft.set("name", v)}
      />
      <DraftActions draft={draft} />
    </>
  );
}

describe("configuration drafts", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("keeps Save in place, and floats it over the form only while there are edits", async () => {
    let seen: (ratio: number) => void = () => {};
    vi.stubGlobal(
      "IntersectionObserver",
      class {
        constructor(callback: IntersectionObserverCallback) {
          seen = (intersectionRatio) =>
            callback(
              [{ intersectionRatio } as IntersectionObserverEntry],
              this as never,
            );
        }
        observe() {}
        disconnect() {}
      },
    );
    const user = userEvent.setup();
    render(<Harness persist={vi.fn(async () => undefined)} />);
    const bar = () => screen.getByTestId("draft-actions");
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    expect(bar()).not.toHaveClass("sticky");

    await user.click(screen.getByRole("button", { name: "Edit text" }));
    expect(bar()).toHaveClass("sticky");
    expect(bar()).not.toHaveAttribute("data-floating");
    act(() => seen(0.5));
    expect(bar()).toHaveAttribute("data-floating");
    act(() => seen(1));
    expect(bar()).not.toHaveAttribute("data-floating");

    act(() => seen(0.5));
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    expect(bar()).toHaveClass("sticky", "animate-out");
    fireEvent.animationEnd(bar());
    expect(bar()).not.toHaveClass("sticky");
    expect(bar()).not.toHaveAttribute("data-floating");
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
  });

  it("does not persist text or choices until Save and Cancel restores the baseline", async () => {
    const user = userEvent.setup();
    const persist = vi.fn(async () => undefined);
    render(<Harness persist={persist} />);

    await user.click(screen.getByRole("button", { name: "Edit text" }));
    await user.click(screen.getByRole("button", { name: "Edit choice" }));
    /* an input method's Enter only confirms its text */
    const name = screen.getByLabelText("Name");
    act(() => name.focus());
    fireEvent.keyDown(name, { key: "Enter", keyCode: 229 });
    expect(name).toHaveFocus();
    await user.type(name, "{Enter}");
    expect(name).not.toHaveFocus();
    await user.tab();

    expect(persist).not.toHaveBeenCalled();
    expect(screen.getByTestId("name")).toHaveTextContent("Draft");
    expect(screen.getByTestId("enabled")).toHaveTextContent("false");

    await user.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.getByTestId("name")).toHaveTextContent("Saved");
    expect(screen.getByTestId("enabled")).toHaveTextContent("true");
    expect(persist).not.toHaveBeenCalled();
  });

  it("persists the complete reviewed draft and exposes save errors", async () => {
    const user = userEvent.setup();
    const persist = vi
      .fn<(next: { name: string; enabled: boolean }) => Promise<unknown>>()
      .mockRejectedValueOnce(new Error("Name is required"))
      .mockResolvedValueOnce(undefined);
    render(<Harness persist={persist} />);

    await user.click(screen.getByRole("button", { name: "Edit text" }));
    await user.click(screen.getByRole("button", { name: "Edit choice" }));
    await user.click(screen.getByRole("button", { name: "Save" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("Name is required");
    expect(persist).toHaveBeenLastCalledWith(
      { name: "Draft", enabled: false },
      undefined,
    );

    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(persist).toHaveBeenCalledTimes(2);
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
  });

  it("shows an owner Tools refusal with its command and copy action", async () => {
    const user = userEvent.setup();
    const refusal = {
      nodeDid: "did:key:node",
      runtimeOwnerDid: "did:key:owner",
      agentDid: "did:key:agent",
      toolsId: "tools-yolo",
      permissions: ["patch-collection"],
      command: "gents config agent tools did:key:agent tools-yolo",
    };
    const error = new BridgeInvokeError({
      code: "ownerToolsGrantRequired",
      message: "Tools tools-yolo needs permissions held by the runtime owner.",
      retryable: false,
      endpoint: null,
      operationCode: null,
      nextCall: null,
      ownerToolsRefusal: refusal,
    });
    render(<Harness persist={vi.fn(async () => Promise.reject(error))} />);

    await user.click(screen.getByRole("button", { name: "Edit text" }));
    await user.click(screen.getByRole("button", { name: "Save" }));

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent(error.message);
    expect(alert).toHaveTextContent(refusal.command);
    expect(screen.getByRole("button", { name: "Copy" })).toBeTruthy();
  });

  it("accepts fresh snapshots without discarding an unsaved draft", async () => {
    const user = userEvent.setup();
    const persist = vi.fn(async () => undefined);
    const view = render(<Harness persist={persist} />);

    view.rerender(
      <Harness persist={persist} saved={{ name: "Remote", enabled: false }} />,
    );
    expect(screen.getByTestId("name")).toHaveTextContent("Remote");
    expect(screen.getByTestId("enabled")).toHaveTextContent("false");

    await user.click(screen.getByRole("button", { name: "Edit text" }));
    view.rerender(
      <Harness persist={persist} saved={{ name: "New remote", enabled: true }} />,
    );
    expect(screen.getByTestId("name")).toHaveTextContent("Draft");

    await user.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.getByTestId("name")).toHaveTextContent("New remote");
    expect(screen.getByTestId("enabled")).toHaveTextContent("true");
  });

  it("shows a fresh snapshot in the frame it arrives, never the previous one under it", () => {
    const frames: string[] = [];
    function Frames({ saved }: { saved: { name: string } }) {
      const draft = useDraft(saved, async () => undefined);
      useLayoutEffect(() => {
        frames.push(
          `${saved.name} shows ${draft.draft.name}, ${draft.dirty ? "edited" : "clean"}`,
        );
      });
      return null;
    }
    const view = render(<Frames saved={{ name: "First" }} />);
    view.rerender(<Frames saved={{ name: "Second" }} />);
    expect(frames).toEqual(["First shows First, clean", "Second shows Second, clean"]);
  });
});

describe("draft save results", () => {
  function Probe({
    persist,
    isNew,
    onResult,
  }: {
    persist: (next: { name: string }) => Promise<unknown>;
    isNew?: boolean;
    onResult: (ok: boolean) => void;
  }) {
    const draft = useDraft({ name: "Prefilled" }, persist, { isNew });
    return (
      <>
        <output data-testid="dirty">{String(draft.dirty)}</output>
        <button onClick={() => void draft.save().then(onResult)}>Save it</button>
      </>
    );
  }

  it("resolves false on a failed persist and true once it succeeds", async () => {
    const user = userEvent.setup();
    const onResult = vi.fn();
    const persist = vi
      .fn<(next: { name: string }) => Promise<unknown>>()
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValueOnce(undefined);
    render(<Probe persist={persist} isNew onResult={onResult} />);
    await user.click(screen.getByRole("button", { name: "Save it" }));
    expect(onResult).toHaveBeenLastCalledWith(false);
    await user.click(screen.getByRole("button", { name: "Save it" }));
    expect(onResult).toHaveBeenLastCalledWith(true);
    expect(screen.getByTestId("dirty")).toHaveTextContent("false");
  });

  it("treats an untouched new document as saveable and an untouched saved one as not", async () => {
    const user = userEvent.setup();
    const persist = vi.fn(async () => undefined);
    const onResult = vi.fn();
    const view = render(<Probe persist={persist} isNew onResult={onResult} />);
    expect(screen.getByTestId("dirty")).toHaveTextContent("true");
    view.unmount();
    render(<Probe persist={persist} onResult={onResult} />);
    expect(screen.getByTestId("dirty")).toHaveTextContent("false");
    await user.click(screen.getByRole("button", { name: "Save it" }));
    expect(onResult).toHaveBeenLastCalledWith(false);
    expect(persist).not.toHaveBeenCalled();
  });
});
