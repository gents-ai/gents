import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { SetupScreen } from "@/ui/screens/setup/SetupScreen";
import { renderIn, testApp } from "./app-fixture";
import { createDesktopUiHarness } from "./ui-harness/desktopHarness";

async function welcome() {
  const { adapter } = createDesktopUiHarness({ scenario: "empty-fleet" });
  const start = vi.spyOn(adapter, "startManagedServer");
  renderIn(testApp({ api: adapter, snapshot: null }), <SetupScreen onDone={vi.fn()} />);
  const user = userEvent.setup();
  const root = () => screen.getByRole("textbox", { name: "Tool root" });
  const setRoot = async (path: string) => {
    await user.clear(root());
    await user.type(root(), path);
    await user.tab();
  };
  const setCeiling = async (name: string) => {
    await user.click(screen.getByRole("combobox", { name: "Tool ceiling" }));
    await user.click(await screen.findByRole("option", { name }));
  };
  const next = screen.getByTestId("setup-next");
  await waitFor(() => expect(next).toBeEnabled());
  return { start, user, root, setRoot, setCeiling, next };
}
/* the node started, then the next page */
const goOn = async (user: ReturnType<typeof userEvent.setup>) => {
  await user.click(screen.getByTestId("setup-next"));
  await user.click(
    await screen.findByTestId("setup-continue", undefined, { timeout: 4_000 }),
  );
  await screen.findByRole("heading", { name: "Choose an inference provider" });
};

describe("the first page of setup", () => {
  it("refuses a tool root it cannot open, and needs none for metatools", async () => {
    const { start, user, root, setRoot, setCeiling, next } = await welcome();
    await setRoot("/missing folder");
    expect(await screen.findByText(/Cannot access \/missing folder/)).toBeVisible();
    expect(next).toBeDisabled();
    await setCeiling("Metatools only");
    expect(root()).toBeDisabled();
    await goOn(user);
    expect(start).toHaveBeenCalledWith("Forge", {
      toolCeiling: "meta-only",
      toolRoot: null,
    });
  });

  it("keeps the local choices while a remote node is looked at, and starts with them", async () => {
    const { start, user, root, setRoot, setCeiling, next } = await welcome();
    const name = screen.getByRole("textbox", { name: "Node name" });
    await user.clear(name);
    await user.type(name, "Read-only helper");
    await setCeiling("Read only");
    await setRoot("/tmp/my workspace");
    await waitFor(() => expect(next).toBeEnabled());
    await user.click(screen.getByRole("radio", { name: /Remote connect/ }));
    expect(screen.queryByRole("textbox", { name: "Tool root" })).toBeNull();
    await user.click(screen.getByRole("radio", { name: /Local node/ }));
    expect(root()).toHaveValue("/tmp/my workspace");
    expect(screen.getByRole("combobox", { name: "Tool ceiling" })).toHaveTextContent(
      "Read only",
    );
    await goOn(user);
    expect(start).toHaveBeenCalledWith("Read-only helper", {
      toolCeiling: "readonly",
      toolRoot: "/tmp/my workspace",
    });
  });

  it("asks for a server's address in place, and keeps it", async () => {
    const { user } = await welcome();
    const remote = () => screen.getByRole("radio", { name: /Remote connect/ });
    await user.click(remote());
    expect(screen.getByRole("heading", { name: "Let’s get set up" })).toBeVisible();
    expect(screen.queryByRole("heading", { name: "Connect to a server" })).toBeNull();
    expect(screen.getByRole("button", { name: "Request access" })).toBeDisabled();
    const address = () => screen.getByRole("textbox", { name: "Server address" });
    await user.type(address(), "https://agent.example.net:8787");
    expect(screen.getByRole("button", { name: "Request access" })).toBeEnabled();
    await user.click(screen.getByRole("radio", { name: /Local node/ }));
    await user.click(remote());
    expect(address()).toHaveValue("https://agent.example.net:8787");
  });
});
