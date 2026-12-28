import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type {
  GoalControlRequest,
  GoalSubmissionRecovery,
} from "@source-inc/gents-desktop-client";
import { GoalDeliveryFeedback } from "../src/ui/screens/session/GoalDeliveryFeedback";
import { retainGoalDraft, saveGoalDraft } from "../src/hooks/goalDrafts";
import { appliedGoalResult } from "./goal-delivery-fixture";
import { goalDeliveryStorage } from "./goal-delivery-storage";
import { goalDraftKey, loadGoalDrafts } from "../src/hooks/goalDrafts";
import { navigate } from "../src/ui/lib/router";
import { node, publishSnapshot, testApp, withApp } from "./app-fixture";
import { toast } from "sonner";
import { act } from "@testing-library/react";
import type {
  DesktopClientSnapshot,
  SubmissionWithdrawal,
} from "@source-inc/gents-desktop-client";

vi.mock("sonner", () => ({ toast: { info: vi.fn() } }));
vi.mock("@/lib/router", async (original) => ({
  ...(await original<typeof import("../src/ui/lib/router")>()),
  navigate: vi.fn(),
}));
beforeEach(() => {
  vi.mocked(navigate).mockClear();
  vi.stubGlobal("localStorage", goalDeliveryStorage());
});
afterEach(() => vi.unstubAllGlobals());

function fixture() {
  const nodeDid = node().nodeDid;
  const request: GoalControlRequest = {
    clientDid: "client",
    nodeDid,
    commandId: "original-command",
    sessionId: "original-session",
    sessionDocId: null,
    expected: null,
    agentDid: "default",
    action: { kind: "create", objective: "Original objective", tokenBudget: null },
    cwd: "/original",
  };
  const read = vi
    .fn<() => Promise<GoalSubmissionRecovery>>()
    .mockResolvedValue({ kind: "unconfirmed", nodeDid, commandId: "original-command" });
  const control = vi.fn(async (request: GoalControlRequest) =>
    appliedGoalResult(request),
  );
  const ack = vi.fn().mockRejectedValue(new Error("Lost acknowledgement"));
  const withdraw = vi.fn(async (): Promise<SubmissionWithdrawal> => "withdrawn");
  const app = testApp({
    api: {
      recoverGoalSubmission: read,
      controlGoal: control,
      acknowledgeGoalSubmission: ack,
      withdrawSubmission: withdraw,
      fetchSessionSnapshot: vi.fn().mockResolvedValue(null),
    },
    deployments: [node()],
    selection: { nodeDid, sessionId: null },
  });
  app.stores.client.setState((state) => ({
    snapshot: {
      ...state.snapshot!,
      client: { ...state.snapshot!.client!, clientDid: "client" },
    },
  }));
  app.drafts.setState({ drafts: { newer: "Keep this newer draft" } });
  saveGoalDraft(app.stores.chat, retainGoalDraft(request, null));
  const view = render(<GoalDeliveryFeedback />, { wrapper: withApp(app) });
  return { app, request, read, control, ack, withdraw, view };
}

const refusal =
  "Studio runs an older version of Gents that cannot take files from this app. Update Gents there, then retry.";

/** A Goal saved on this device whose connected runtime refuses its files. */
async function refusedFixture() {
  const f = fixture();
  f.read.mockResolvedValue({
    kind: "retained",
    nodeDid: f.request.nodeDid,
    commandId: "original-command",
    sessionId: "original-session",
    refusal,
  });
  const snapshot = f.app.stores.client.getState().snapshot!;
  act(() =>
    publishSnapshot(f.app, {
      ...snapshot,
      client: { ...snapshot.client!, deployments: [{ ...node(), label: "Studio" }] },
    } as unknown as DesktopClientSnapshot),
  );
  fireEvent.click(screen.getByRole("button", { name: "Check goal delivery" }));
  await screen.findByText(refusal);
  return f;
}

it("says why a saved goal waits, and takes it back", async () => {
  const f = await refusedFixture();
  screen.getByText("The goal change wasn't applied");
  fireEvent.click(screen.getByRole("button", { name: "Discard saved change" }));
  await waitFor(() =>
    expect(screen.queryByRole("status", { name: "Saved Goal change" })).toBeNull(),
  );
  expect(f.withdraw).toHaveBeenCalledWith({
    clientDid: "client",
    nodeDid: f.request.nodeDid,
    sessionId: "original-session",
    submissionId: "original-command",
  });
  expect(loadGoalDrafts().goalDrafts).toEqual([]);
  expect(toast.info).not.toHaveBeenCalled();
});

it("stops showing a refusal once the runtime takes the saved goal's files", async () => {
  const f = await refusedFixture();
  f.read.mockResolvedValue({
    kind: "retained",
    nodeDid: f.request.nodeDid,
    commandId: "original-command",
    sessionId: "original-session",
  });
  fireEvent.click(screen.getByRole("button", { name: "Check goal delivery" }));
  await screen.findByText("Goal saved on this device; waiting for the runtime");
  expect(screen.queryByText(refusal)).toBeNull();
  expect(screen.queryByRole("button", { name: "Discard saved change" })).toBeNull();
});

it("does not claim a goal change was never delivered when its runtime could not be asked", async () => {
  const f = await refusedFixture();
  f.withdraw.mockResolvedValueOnce("withdrawnUnasked");
  fireEvent.click(screen.getByRole("button", { name: "Discard saved change" }));
  await waitFor(() =>
    expect(toast.info).toHaveBeenCalledWith(
      "Taken back. If it had already reached Studio, it will still take effect there.",
    ),
  );
  expect(loadGoalDrafts().goalDrafts).toEqual([]);
});

it("keeps a goal change its runtime already has when the person takes it back", async () => {
  const f = await refusedFixture();
  f.withdraw.mockResolvedValueOnce("delivered");
  fireEvent.click(screen.getByRole("button", { name: "Discard saved change" }));
  await screen.findByText(
    /This change already reached Studio, so it was not taken back/,
  );
  expect(loadGoalDrafts().goalDrafts).toHaveLength(1);
});

it("checks without dispatch and explicitly resumes the retained Goal while preserving newer text", async () => {
  const f = fixture();
  const check = screen.getByRole("button", { name: "Check goal delivery" });
  check.focus();
  expect(check).toHaveFocus();
  fireEvent.click(check);
  await waitFor(() => expect(f.read).toHaveBeenCalledTimes(1));
  expect(f.control).not.toHaveBeenCalled();
  await screen.findByText(
    "This change is not confirmed yet. Check again or resume the saved change.",
  );
  fireEvent.click(screen.getByRole("button", { name: "Resume saved goal change" }));
  await screen.findByText("Goal change saved");
  expect(f.control).toHaveBeenCalledWith(f.request);
  expect(f.app.drafts.getState().drafts.newer).toBe("Keep this newer draft");
  expect(screen.queryByRole("button", { name: "Resume saved goal change" })).toBeNull();
});

it("shows a verified refusal and dismisses only that saved change", async () => {
  const f = fixture();
  f.read.mockResolvedValue({
    kind: "prepared",
    receipt: appliedGoalResult(f.request).submissionReceipt!,
    acknowledged: false,
    outcome: { kind: "rejected", reason: "The Goal was replaced" },
  });
  f.ack.mockResolvedValue(undefined);
  fireEvent.click(screen.getByRole("button", { name: "Check goal delivery" }));
  await screen.findByText("The Goal was replaced.");
  expect(screen.queryByRole("button", { name: "Resume saved goal change" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Dismiss saved change" }));
  await waitFor(() =>
    expect(screen.queryByRole("status", { name: "Saved Goal change" })).toBeNull(),
  );
  expect(f.control).not.toHaveBeenCalled();
  expect(f.app.drafts.getState().drafts.newer).toBe("Keep this newer draft");
});

it("disables recovery while the original call is still in flight", () => {
  const f = fixture();
  f.app.stores.chat.setState({ goalCommandsInFlight: new Set(["original-command"]) });
  return waitFor(() => {
    expect(screen.getByRole("button", { name: "Check goal delivery" })).toBeDisabled();
    expect(
      screen.getByRole("button", { name: "Resume saved goal change" }),
    ).toBeDisabled();
  });
});

it("retains a confirmed result after its recovery view closes without navigating", async () => {
  const f = fixture();
  let finish!: (value: GoalSubmissionRecovery) => void;
  f.read.mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        finish = resolve;
      }),
  );
  f.ack.mockResolvedValue(undefined);
  fireEvent.click(screen.getByRole("button", { name: "Check goal delivery" }));
  await waitFor(() => expect(f.read).toHaveBeenCalledTimes(1));
  f.view.unmount();
  finish({
    kind: "prepared",
    receipt: appliedGoalResult(f.request).submissionReceipt!,
    acknowledged: false,
    outcome: { kind: "applied", result: appliedGoalResult(f.request) },
  });
  await waitFor(() => expect(f.ack).toHaveBeenCalledTimes(1));
  expect(f.app.stores.selection.getState().sessionId).toBeNull();
  expect(navigate).not.toHaveBeenCalled();
  expect(loadGoalDrafts().goalDrafts[0].result).toEqual(appliedGoalResult(f.request));
  expect(f.app.drafts.getState().drafts.newer).toBe("Keep this newer draft");
});

it("follows a saved change another window discards while nothing shows it", () => {
  const f = fixture();
  f.view.unmount();
  const key = goalDraftKey(loadGoalDrafts().goalDrafts[0]!);
  localStorage.removeItem(key);
  window.dispatchEvent(new StorageEvent("storage", { key: "gents-session-views" }));
  expect(f.app.stores.chat.getState().goalDrafts).toHaveLength(1);
  window.dispatchEvent(new StorageEvent("storage", { key }));
  expect(f.app.stores.chat.getState().goalDrafts).toEqual([]);
});
