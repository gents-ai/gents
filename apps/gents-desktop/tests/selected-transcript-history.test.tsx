import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import {
  BridgeInvokeError,
  type SessionRowsView,
} from "@source-inc/gents-desktop-client";
import { writeSession } from "../src/hooks/sessionStore";
import { useHeldRows } from "../src/ui/lib/useHeldRows";
import { messagePlaces, openAt } from "../src/ui/app/messagePlaces";
import { resetSessionViews, sessionViews } from "../src/ui/app/sessionViews";
import { useSelectedSession } from "../src/ui/hooks/useSelectedSession";
import { TranscriptPanel } from "../src/ui/screens/Transcript";
import { NO_PARENT } from "../src/ui/screens/parentWork";
import { NO_WORKERS } from "../src/ui/screens/workers";
import { node, publish, renderRouted, testApp } from "./app-fixture";
import { deferred } from "./deferred";
import { assistantMessage, sessionSnapshot } from "./timeline-fixture";

const nodeDid = node().nodeDid;
const sessionId = "selected-chat";
const summary = { sessionId, nodeDid, requesterDid: "requester" };
const deployment = node({ sessions: [summary] });
const messages = (from: number, count: number) =>
  Array.from({ length: count }, (_, i) => {
    const sequence = from + i;
    return assistantMessage({
      itemKey: `row-${sequence}`,
      content: `Reply ${sequence}`,
      sequence,
    });
  });
const tip = sessionSnapshot({
  sessionId,
  nodeDid,
  timelineItems: messages(80, 16),
  timelinePage: {
    totalItems: 96,
    pageItems: 16,
    hasOlder: true,
    hasNewer: false,
    oldestItemKey: "row-80",
    newestItemKey: "row-95",
  },
});
const page: SessionRowsView = {
  sessionId,
  nodeDid,
  rows: messages(40, 40),
  coveredFrom: 40,
  coveredThrough: 79,
  hasOlder: true,
  hasNewer: true,
  complete: true,
  unreadable: null,
  queryCount: 1,
};

function Transcript({
  mode = "selected",
}: {
  mode?: "selected" | "preview" | "readOnly";
}) {
  const session = useSelectedSession();
  return (
    <TranscriptPanel
      readOnly={mode === "readOnly"}
      session={
        mode === "preview"
          ? { nodeDid, sessionId, timelineItems: messages(88, 8) }
          : session
      }
      scroller={null}
      inFlight={false}
      workers={NO_WORKERS}
      parentWork={NO_PARENT}
      workerActions={{ interrupt: () => {} }}
    />
  );
}

afterEach(() => {
  cleanup();
  const pending = messagePlaces.request();
  if (pending) messagePlaces.landed(pending.id, false);
  resetSessionViews();
});

it("reopens the still selected chat with all 56 rows and no second read of the saved place", async () => {
  const around = deferred<SessionRowsView>();
  const fetchSessionRows = vi
    .fn()
    .mockResolvedValue(null)
    .mockReturnValueOnce(around.promise);
  const app = testApp({
    api: { fetchSessionRows },
    deployments: [deployment],
    session: tip,
  });
  sessionViews.setPlace(sessionId, { key: "row-61", sequence: 61, offset: 40 });
  const { nav, container } = renderRouted(app, { name: "sessions" }, (route) =>
    route.name === "session" ? <Transcript /> : null,
  );
  const open = () => act(() => nav().navigate({ name: "session", sessionId, nodeDid }));
  const list = () => container.querySelector("[data-transcript-list]");
  open();
  expect(list()).toHaveAttribute("data-rows", "16");
  await act(async () => around.resolve(page));
  expect(list()).toHaveAttribute("data-rows", "56");
  act(() => nav().back());
  expect(list()).toBeNull();
  open();
  expect(list()).toHaveAttribute("data-rows", "56");
  expect(fetchSessionRows).toHaveBeenCalledTimes(1);
});

function chat(initial: ReturnType<typeof node> | null = deployment) {
  const fetchSessionRows = vi.fn().mockResolvedValue(page);
  const app = testApp({
    api: { fetchSessionRows },
    deployments: initial ? [initial] : [],
    selection: { nodeDid: initial?.nodeDid ?? null },
    session: tip,
  });
  const mount = () =>
    renderHook(() => {
      const selected = app.stores.session.getState().session!;
      return useHeldRows(
        nodeDid,
        sessionId,
        selected.timelineItems,
        true,
        app.actions.loadSessionRows,
        app.stores,
      );
    });
  return { app, mount, fetchSessionRows };
}

it.each(["saved", "explicit"])(
  "lands the %s place once when the selection is first listed during the jump",
  async (source) => {
    const { app, mount, fetchSessionRows } = chat(node());
    const around = deferred<SessionRowsView>();
    fetchSessionRows.mockReturnValueOnce(around.promise);
    if (source === "saved")
      sessionViews.setPlace(sessionId, { key: "row-61", sequence: 61, offset: 40 });
    const view = renderRouted(app, { name: "session", sessionId, nodeDid }, () => (
      <Transcript />
    ));
    if (source === "explicit")
      act(() => openAt({ sessionId, nodeDid, itemKey: "row-61", sequence: 61 }));
    expect(fetchSessionRows).toHaveBeenCalledWith(
      expect.objectContaining({ window: { kind: "around", sequence: 61 } }),
    );
    act(() => {
      publish(app, [deployment]);
      writeSession(app.stores.session, { ...tip });
    });
    await act(async () => around.resolve(page));
    expect(view.container.querySelector("[data-transcript-list]")).toHaveAttribute(
      "data-rows",
      "56",
    );
    expect(messagePlaces.request()).toBeNull();
    expect(fetchSessionRows).toHaveBeenCalledTimes(1);
    view.unmount();
    expect(mount().result.current.items).toEqual(tip.timelineItems);
  },
);

it("keeps an accepted unlisted page on screen but never shares it", async () => {
  const { app, mount, fetchSessionRows } = chat(node());
  const first = mount();
  await act(async () => first.result.current.loadOlder());
  expect(first.result.current.items).toHaveLength(56);
  act(() => publish(app, [deployment]));
  first.rerender();
  expect(first.result.current.items).toHaveLength(56);
  expect(first.result.current.olderBefore).toBe(40);
  expect(mount().result.current.items).toEqual(tip.timelineItems);
  expect(fetchSessionRows).toHaveBeenCalledTimes(1);
});

it("can still page a selected snapshot privately before the fleet names a node", async () => {
  const { mount } = chat(null);
  const first = mount();
  await act(async () => first.result.current.loadOlder());
  expect(first.result.current.items).toHaveLength(56);
  expect(mount().result.current.items).toEqual(tip.timelineItems);
});

it("lets an explicit place already on screen supersede a pending jump without a replacement read", async () => {
  const { app, fetchSessionRows } = chat();
  const around = deferred<SessionRowsView>();
  fetchSessionRows.mockReturnValueOnce(around.promise);
  sessionViews.setPlace(sessionId, { key: "row-10", sequence: 10, offset: 40 });
  const view = renderRouted(app, { name: "session", sessionId, nodeDid }, () => (
    <Transcript />
  ));
  act(() => openAt({ sessionId, nodeDid, itemKey: "row-92", sequence: 92 }));
  expect(messagePlaces.request()).toBeNull();
  await act(async () =>
    around.resolve({
      ...page,
      rows: messages(0, 40),
      coveredFrom: 0,
      coveredThrough: 39,
    }),
  );
  expect(view.container.querySelector("[data-transcript-list]")).toHaveAttribute(
    "data-rows",
    "16",
  );
  expect(fetchSessionRows).toHaveBeenCalledTimes(1);
});

it("does not share the selected history with previews, read-only transcripts or a second app", async () => {
  const { app, mount } = chat();
  const first = mount();
  await act(async () => first.result.current.loadOlder());
  first.unmount();
  for (const mode of ["preview", "readOnly"] as const) {
    const view = renderRouted(app, { name: "session", nodeDid, sessionId }, () => (
      <Transcript mode={mode} />
    ));
    expect(view.container.querySelector("[data-transcript-list]")).toHaveAttribute(
      "data-rows",
      mode === "preview" ? "8" : "16",
    );
    view.unmount();
  }
  expect(chat().mount().result.current.items).toHaveLength(16);
  expect(mount().result.current.items).toHaveLength(56);
});

it("does not keep an unfinished page through navigation", async () => {
  const { mount, fetchSessionRows } = chat();
  const late = deferred<SessionRowsView>();
  fetchSessionRows.mockReturnValueOnce(late.promise);
  const first = mount();
  act(() => first.result.current.loadOlder());
  first.unmount();
  const second = mount();
  await act(async () => late.resolve(page));
  expect(second.result.current.items).toEqual(tip.timelineItems);
});

it("keeps the history cursors through a refresh off screen, without treating a gap as read", async () => {
  const { app, mount, fetchSessionRows } = chat();
  const first = mount();
  await act(async () => first.result.current.loadOlder());
  first.unmount();
  publish(app, [node({ sessions: [{ ...summary, title: "Renamed" }] })]);
  writeSession(app.stores.session, { ...tip, timelineItems: messages(100, 16) });
  const next = mount();
  expect(next.result.current.items).toEqual(page.rows);
  expect(next.result.current.olderBefore).toBe(40);
  expect(next.result.current.newerAfter).toBe(79);
  fetchSessionRows.mockResolvedValueOnce({
    ...page,
    rows: messages(80, 20),
    coveredFrom: 80,
    coveredThrough: 99,
  });
  await act(async () => next.result.current.loadNewer());
  expect(next.result.current.items).toEqual(messages(40, 76));
  expect(next.result.current.newerAfter).toBeNull();
});

type App = ReturnType<typeof testApp>;
const withdrawals: [string, (app: App) => void][] = [
  ["selection", ({ stores }) => stores.selection.setState({ sessionId: "other" })],
  ["node", ({ stores }) => stores.selection.setState({ nodeDid: "other" })],
  ["null session", ({ stores }) => writeSession(stores.session, null)],
  ["logout", ({ stores }) => stores.client.setState({ snapshot: null })],
  [
    "client change",
    ({ stores }) => {
      const snapshot = stores.client.getState().snapshot!;
      stores.client.setState({
        snapshot: { ...snapshot, client: { ...snapshot.client!, clientDid: "other" } },
      });
    },
  ],
  ["observer stopped", (app) => app.actions.invalidateSessionReads()],
  ["client restart", ({ stores }) => stores.client.setState({ stopping: true })],
  ["node removal", (app) => publish(app, [])],
  [
    "runtime refusal",
    (app) => publish(app, [{ ...deployment, runtimeConnection: "refused" }]),
  ],
  ["access change", (app) => publish(app, [{ ...deployment, operatorAccess: false }])],
  ["session removal", (app) => publish(app, [node()])],
  [
    "requester change",
    (app) =>
      publish(app, [node({ sessions: [{ ...summary, requesterDid: "other" }] })]),
  ],
  [
    "unreadable session",
    (app) =>
      publish(app, [
        node({ sessions: [{ ...summary, unreadableReason: "unavailable" }] }),
      ]),
  ],
];

function restore(app: App) {
  app.stores.client.setState({ stopping: false });
  publish(app, [deployment]);
  app.stores.selection.setState({ sessionId, nodeDid });
  writeSession(app.stores.session, tip);
}

it.each(withdrawals)(
  "cannot resurrect history after %s while the transcript is unmounted",
  async (_, withdraw) => {
    const { app, mount } = chat();
    const first = mount();
    await act(async () => first.result.current.loadOlder());
    expect(first.result.current.items).toHaveLength(56);
    first.unmount();
    withdraw(app);
    restore(app);
    expect(mount().result.current.items).toEqual(tip.timelineItems);
  },
);

it.each(withdrawals)(
  "drops private pages and pending jumps after first listing then %s before the next draw",
  async (_, withdraw) => {
    const { app, mount, fetchSessionRows } = chat(node());
    const first = mount();
    await act(async () => first.result.current.loadOlder());
    const late = deferred<SessionRowsView>();
    const landed = vi.fn();
    fetchSessionRows.mockReturnValueOnce(late.promise);
    act(() => first.result.current.jump(61, landed));
    act(() => {
      publish(app, [deployment]);
      withdraw(app);
      restore(app);
    });
    expect(first.result.current.items).toEqual(tip.timelineItems);
    await act(async () => late.resolve(page));
    expect(landed).not.toHaveBeenCalled();
    expect(first.result.current.items).toEqual(tip.timelineItems);
  },
);

it("discards both accepted and deferred history on reset", async () => {
  const { mount, fetchSessionRows } = chat();
  const first = mount();
  await act(async () => first.result.current.loadOlder());
  const deferredPage = {
    ...page,
    rows: messages(0, 40),
    coveredFrom: 0,
    coveredThrough: 39,
    hasOlder: false,
  };
  fetchSessionRows.mockResolvedValueOnce(deferredPage);
  let land!: () => void;
  await act(async () =>
    first.result.current.loadOlder((apply) => {
      land = apply;
    }),
  );
  act(() => {
    first.result.current.reset();
    land();
  });
  expect(first.result.current.items).toEqual(tip.timelineItems);
  first.unmount();
  expect(mount().result.current.items).toEqual(tip.timelineItems);
});

it("rejects same-id rows from a different node and a page that outlived its client", async () => {
  const { app, mount, fetchSessionRows } = chat();
  const late = deferred<SessionRowsView>();
  fetchSessionRows
    .mockResolvedValueOnce({ ...page, nodeDid: "different" })
    .mockReturnValueOnce(late.promise);
  const first = mount();
  await act(async () => first.result.current.loadOlder());
  expect(first.result.current.items).toEqual(tip.timelineItems);
  act(() => first.result.current.loadOlder());
  await act(async () => {
    app.stores.client.setState({ snapshot: null });
    publish(app, [deployment]);
    late.resolve(page);
  });
  expect(first.result.current.items).toEqual(tip.timelineItems);
  first.unmount();
  expect(mount().result.current.items).toEqual(tip.timelineItems);
});

it("cannot restore previously accepted rows after a history refusal", async () => {
  const { app, mount, fetchSessionRows } = chat();
  const first = mount();
  await act(async () => first.result.current.loadOlder());
  first.unmount();
  fetchSessionRows.mockRejectedValueOnce(
    new BridgeInvokeError({
      code: "permissionDenied",
      message: "No access",
      endpoint: null,
      retryable: false,
    }),
  );
  await expect(
    app.actions.loadSessionRows({ kind: "before", sequence: 40 }),
  ).rejects.toMatchObject({ code: "permissionDenied" });
  writeSession(app.stores.session, tip);
  expect(mount().result.current.items).toEqual(tip.timelineItems);
});
