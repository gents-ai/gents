import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Profiler } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ProviderRecoveryPlan } from "@source-inc/gents-desktop-client";
import {
  ProviderRecovery,
  resetDescription,
} from "@/ui/screens/session/ProviderRecovery";

const api = vi.hoisted(() => ({
  signInToProvider: vi.fn(),
  fetchProviderRecovery: vi.fn(),
  applyProviderRecovery: vi.fn(),
}));
vi.mock("@/ui/app/AppContext", () => ({
  useApp: () => ({ api, actions: { signInToProvider: api.signInToProvider } }),
}));
/* no node in the fleet unless a test lists one's operator access: the card
   names nothing it can't find */
const fleet = vi.hoisted(() => ({
  operatorAccess: null as boolean | null,
  providerKind: "ChatGptCodex",
}));
const useSetupCatalog = vi.hoisted(() => vi.fn());
vi.mock("@/ui/hooks/useProviders", () => ({ useSetupCatalog }));
vi.mock("@/ui/hooks/useFleet", () => ({
  useFleet: (select: (state: unknown) => unknown) =>
    fleet.operatorAccess === null
      ? null
      : select({
          nodeKeys: ["node-1"],
          nodes: {
            "node-1": {
              operatorAccess: fleet.operatorAccess,
              inferenceProfiles: [
                { profile_id: "profile-main", backend_id: "primary" },
              ],
              inferenceBackends: [
                { backendId: "primary", providerKind: fleet.providerKind },
              ],
            },
          },
        }),
}));

function plan(overrides: Partial<ProviderRecoveryPlan> = {}): ProviderRecoveryPlan {
  return {
    reason: "usage_limit",
    accountLabel: "Work",
    profileId: "profile-main",
    affectedAgents: ["Engineer", "Reviewer"],
    resetsAt: null,
    candidates: [{ backendId: "backend-backup", label: "Backup" }],
    companionProfiles: ["compact", "summary"],
    switchCost: "The new account's prompt cache starts empty.",
    unavailableReason: null,
    goal: { goalId: "goal-1", status: "usage_limited", autoResumeAtReset: false },
    ...overrides,
  };
}
function mount() {
  return render(
    <ProviderRecovery
      nodeDid="node-1"
      sessionId="session-1"
      requestId="request-1"
      turnState="failed"
    />,
  );
}

beforeEach(() => {
  api.fetchProviderRecovery.mockReset().mockResolvedValue(plan());
  api.applyProviderRecovery
    .mockReset()
    .mockResolvedValue({ outcome: "applied", message: "Saved", requestId: null });
});
afterEach(() => {
  cleanup();
  fleet.operatorAccess = null;
  fleet.providerKind = "ChatGptCodex";
  useSetupCatalog.mockReset();
});

describe("provider account recovery", () => {
  it("waits for the catalog and directs mobile Codex recovery to desktop", async () => {
    fleet.operatorAccess = true;
    api.fetchProviderRecovery.mockResolvedValue(plan({ candidates: [] }));
    useSetupCatalog.mockReturnValue({ catalog: null });
    const view = mount();
    await screen.findByText(/Work has reached/);
    expect(screen.queryByRole("button", { name: /Add a Codex account/ })).toBeNull();
    useSetupCatalog.mockReturnValue({
      catalog: { providers: [{ id: "openai", authMethods: ["api_key"] }] },
    });
    view.rerender(
      <ProviderRecovery
        nodeDid="node-1"
        sessionId="session-1"
        requestId="request-1"
        turnState="failed"
      />,
    );
    expect(screen.getByText("Sign in from the desktop app.")).toBeVisible();
    expect(screen.queryByRole("button", { name: /Add a Codex account/ })).toBeNull();
  });

  it.each([
    ["ChatGptCodex", "openai", "chat_gpt_oauth", "Codex"],
    ["XaiGrokOAuth", "grok", "grok_oauth", "xAI"],
  ])("offers supported %s recovery", async (kind, id, method, title) => {
    fleet.operatorAccess = true;
    fleet.providerKind = kind;
    api.fetchProviderRecovery.mockResolvedValue(plan({ candidates: [] }));
    useSetupCatalog.mockReturnValue({
      catalog: { providers: [{ id, authMethods: [method] }] },
    });
    mount();
    await userEvent.click(
      await screen.findByRole("button", { name: `Add a ${title} account` }),
    );
    expect(api.signInToProvider).toHaveBeenCalledWith("node-1", id);
  });

  it("isn't read on a node whose operator endpoint this app doesn't hold", async () => {
    fleet.operatorAccess = false;
    const { container } = mount();
    await act(async () => {});
    expect(api.fetchProviderRecovery).not.toHaveBeenCalled();
    expect(container).toBeEmptyDOMElement();
  });

  it("drops one request's plan in the frame another request is shown", async () => {
    const frames: boolean[] = [];
    const shown = (requestId: string) => (
      <Profiler
        id="recovery"
        onRender={() => frames.push(screen.queryByText(/Work has reached/) !== null)}
      >
        <ProviderRecovery
          nodeDid="node-1"
          sessionId="session-1"
          requestId={requestId}
          turnState="failed"
        />
      </Profiler>
    );
    const view = render(shown("request-1"));
    expect(await screen.findByText(/Work has reached/)).toBeVisible();
    api.fetchProviderRecovery.mockReturnValue(new Promise(() => {}));
    frames.length = 0;
    view.rerender(shown("request-2"));
    expect([...new Set(frames)]).toEqual([false]);
    expect(api.fetchProviderRecovery).toHaveBeenLastCalledWith(
      expect.objectContaining({ requestId: "request-2" }),
    );
  });

  it.each([
    ["usage_limit", "has reached its usage limit"],
    ["account_disabled", "is disabled"],
    ["account_removed", "is no longer on this node"],
    ["account_signed_out", "needs to sign in again"],
  ])("shows the native %s state without switching", async (reason, text) => {
    api.fetchProviderRecovery.mockResolvedValue(plan({ reason }));
    mount();
    expect(await screen.findByText(`Work ${text}`)).toBeInTheDocument();
    expect(api.applyProviderRecovery).not.toHaveBeenCalled();
  });

  it("shows unknown resets, affected agents, cache cost, and a default-off goal opt-in", async () => {
    mount();
    expect(
      await screen.findByText(/It didn't report when it resets\./),
    ).toBeInTheDocument();
    expect(screen.getByText(/Its profile is used by 2 agents\./)).toBeInTheDocument();
    expect(
      screen.getByText("The new account's prompt cache starts empty."),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("checkbox", { name: /Resume this goal automatically/ }),
    ).not.toBeChecked();
    expect(
      screen.getByRole("checkbox", {
        name: /profiles it works with \(compact, summary\)/,
      }),
    ).not.toBeChecked();
  });

  it("moves the profile and named companion profiles exactly once per click", async () => {
    const user = userEvent.setup();
    let finish!: (result: unknown) => void;
    api.applyProviderRecovery.mockImplementation(
      () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    );
    mount();
    await screen.findByText(/Work has reached/);
    await user.click(
      screen.getByRole("checkbox", {
        name: /profiles it works with \(compact, summary\)/,
      }),
    );
    await user.dblClick(screen.getByRole("button", { name: "Move profile" }));
    expect(api.applyProviderRecovery).toHaveBeenCalledTimes(1);
    expect(api.applyProviderRecovery).toHaveBeenCalledWith({
      scope: { nodeDid: "node-1", sessionId: "session-1", requestId: "request-1" },
      action: {
        kind: "move_profile",
        profileId: "profile-main",
        backendId: "backend-backup",
        withCompaction: true,
      },
    });
    await act(async () => {
      finish({ outcome: "applied", message: "Moved", requestId: null });
    });
  });

  it("resumes a usage-limited Goal through the account recovery operation", async () => {
    mount();
    fireEvent.click(await screen.findByRole("button", { name: "Resume on Backup" }));
    await waitFor(() => expect(api.applyProviderRecovery).toHaveBeenCalledTimes(1));
    expect(api.applyProviderRecovery.mock.calls[0][0].action).toEqual({
      kind: "resume_goal",
      goalId: "goal-1",
      backendId: "backend-backup",
      withCompaction: false,
    });
  });

  it("keeps reset opt-in off after a native refusal and shows its reason", async () => {
    api.applyProviderRecovery.mockResolvedValue({
      outcome: "refused",
      reason: "The Goal changed.",
    });
    mount();
    const checkbox = await screen.findByRole("checkbox", {
      name: /Resume this goal automatically/,
    });
    fireEvent.click(checkbox);
    expect(await screen.findByRole("alert")).toHaveTextContent("The Goal changed.");
    expect(checkbox).not.toBeChecked();
    expect(api.applyProviderRecovery.mock.calls[0][0].action).toEqual({
      kind: "set_auto_resume",
      goalId: "goal-1",
      enabled: true,
    });
  });

  it("refreshes a stale observation without retrying its action", async () => {
    api.applyProviderRecovery.mockResolvedValue({
      outcome: "stale",
      reason: "Refresh the stopped profile.",
    });
    mount();
    fireEvent.click(await screen.findByRole("button", { name: "Move profile" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Refresh the stopped profile.",
    );
    await waitFor(() => expect(api.fetchProviderRecovery).toHaveBeenCalledTimes(2));
    expect(api.applyProviderRecovery).toHaveBeenCalledTimes(1);
  });

  it("does not offer a move when no enabled account advertises the model", async () => {
    api.fetchProviderRecovery.mockResolvedValue(
      plan({ candidates: [], unavailableReason: "No eligible account." }),
    );
    mount();
    expect(await screen.findByText("No eligible account.")).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Move profile" }),
    ).not.toBeInTheDocument();
  });

  it("shows a countdown only for a reported future reset", () => {
    const now = Date.parse("2026-10-23T18:00:00Z");
    expect(resetDescription("2026-10-23T19:10:00Z", now)).toBe("Resets in 1h 10m.");
    expect(resetDescription("2026-10-23T17:59:00Z", now)).toBe(
      "Its reported reset time has passed.",
    );
    expect(resetDescription(null, now)).toBe("It didn't report when it resets.");
  });

  it("offers to add an account instead of a command to type, and names no command", async () => {
    api.fetchProviderRecovery.mockResolvedValue(
      plan({
        candidates: [],
        unavailableReason:
          "no other Claude account offers claude-sonnet-5-5; add one with `gents accounts login claude --label <label>`",
      }),
    );
    mount();
    expect(
      await screen.findByText("No other Claude account offers claude-sonnet-5-5."),
    ).toBeInTheDocument();
    expect(screen.queryByText(/gents accounts login/)).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Refresh account state" })).toBeEnabled();
  });
});
