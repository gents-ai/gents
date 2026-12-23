import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import {
  BridgeInvokeError,
  type SessionRowsView,
} from "@source-inc/gents-desktop-client";
import { writeSession } from "../src/hooks/sessionStore";
import { useHeldRows } from "../src/ui/lib/useHeldRows";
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

function chat() {
  const fetchSessionRows = vi.fn().mockResolvedValue(page);
  const app = testApp({
    api: { fetchSessionRows },
    deployments: [deployment],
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

it.each(withdrawals)(
  "cannot resurrect history after %s while the transcript is unmounted",
  async (_, withdraw) => {
    const { app, mount } = chat();
    const first = mount();
    await act(async () => first.result.current.loadOlder());
    expect(first.result.current.items).toHaveLength(56);
    first.unmount();
    withdraw(app);
    app.stores.client.setState({ stopping: false });
    publish(app, [deployment]);
    app.stores.selection.setState({ sessionId, nodeDid });
    writeSession(app.stores.session, tip);
    expect(mount().result.current.items).toEqual(tip.timelineItems);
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
