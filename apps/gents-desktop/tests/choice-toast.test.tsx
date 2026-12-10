import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { toast } from "sonner";
import { AppToaster } from "../src/ui/app/AppToaster";
import { showChoice } from "../src/ui/components/ChoiceToast";

afterEach(() => {
  act(() => void toast.dismiss());
  cleanup();
});

function ask() {
  const later = vi.fn();
  const now = vi.fn();
  render(<AppToaster />);
  act(() =>
    showChoice({
      id: "choice",
      title: "Turn on desktop notifications?",
      description: "Finished: Fix the login redirect",
      choices: [
        { label: "Not now", onSelect: later },
        { label: "Turn on", onSelect: now },
      ],
    }),
  );
  return { later, now };
}

const gone = () =>
  waitFor(() =>
    expect(
      screen.queryByRole("status", { name: "Turn on desktop notifications?" }),
    ).toBeNull(),
  );

describe("a notice that asks the person to choose", () => {
  it("shows its text with the choices under it, the one that acts last", async () => {
    ask();
    const notice = await screen.findByRole("status", {
      name: "Turn on desktop notifications?",
    });
    expect(notice.textContent).toContain("Finished: Fix the login redirect");
    const labels = [...notice.querySelectorAll("button")].map((b) => b.textContent);
    expect(labels).toEqual(["Not now", "Turn on", ""]);
  });

  it("runs only the chosen answer, and closes", async () => {
    const { later, now } = ask();
    fireEvent.click(await screen.findByRole("button", { name: "Turn on" }));
    expect(now).toHaveBeenCalledTimes(1);
    expect(later).not.toHaveBeenCalled();
    await gone();
  });

  it("closing it chooses nothing", async () => {
    const { later, now } = ask();
    const notice = await screen.findByRole("status", {
      name: "Turn on desktop notifications?",
    });
    fireEvent.click(notice.querySelector('button[aria-label="Close"]')!);
    expect(now).not.toHaveBeenCalled();
    expect(later).not.toHaveBeenCalled();
    await gone();
  });
});
