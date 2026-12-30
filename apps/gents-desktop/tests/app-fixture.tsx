import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { expect } from "vitest";
import { MemoryNavProvider, useNav, type Nav } from "@gents/shell";
import { useEffect, type ReactElement, type ReactNode } from "react";

import type {
  DesktopApiAdapter,
  DesktopClientSnapshot,
  DesktopSessionSnapshot,
} from "@source-inc/gents-desktop-client";

import { createDesktopApp, type DesktopApp } from "@/hooks/desktopApp";
import type { SharingAdapter } from "@/hooks/sharing";
import { applyFleetSnapshot } from "@/hooks/fleetStore";
import type { SelectionState } from "@/hooks/selectionStore";
import { sessionGoalReadOf } from "@source-inc/gents-desktop-client";
import { writeSession, writeSessionGoalRead } from "@/hooks/sessionStore";
import { AppProvider } from "@/ui/app/AppContext";
import type { FlagId } from "@/ui/lib/flags";
import { bindNav, type Route } from "@/ui/lib/router";
import { resetPreferences } from "@/ui/preferences";
import { deployment } from "./config-panel-wiring/fixtures";
import type { SendAttachmentStore } from "@/hooks/sendAttachments";
import { memorySendAttachments } from "./send-attachments-fixture";

export function node(overrides: Record<string, unknown> = {}) {
  return { ...deployment, sessions: [], ...overrides };
}

export function publish(app: DesktopApp, deployments: unknown[]) {
  publishSnapshot(app, {
    bootstrap: app.stores.client.getState().snapshot?.bootstrap ?? {},
    client: { clientDid: "test-client", deployments },
  } as unknown as DesktopClientSnapshot);
}

export function publishSnapshot(app: DesktopApp, snapshot: DesktopClientSnapshot) {
  app.stores.client.setState({ snapshot });
  applyFleetSnapshot(app.stores.fleet, snapshot);
}

export function testApp({
  api = {},
  snapshot,
  deployments,
  session,
  selection,
  reportFailure,
  supportsManagedServer,
  sharing,
  sendAttachments = memorySendAttachments(),
}: {
  api?: object;
  sharing?: SharingAdapter;
  sendAttachments?: SendAttachmentStore;
  supportsManagedServer?: boolean;
  snapshot?: unknown;
  reportFailure?: (message: string) => void;
  deployments?: unknown[];
  session?: DesktopSessionSnapshot | null;
  selection?: Partial<SelectionState>;
} = {}): DesktopApp {
  const desktopApi = Object.create(api) as DesktopApiAdapter;
  desktopApi.listRuntimeAccess ??= async () => [];
  const app = createDesktopApp({
    api: desktopApi,
    reportFailure,
    supportsManagedServer,
    sharing,
    sendAttachments,
  });
  if (snapshot) publishSnapshot(app, snapshot as DesktopClientSnapshot);
  if (deployments) publish(app, deployments);
  app.stores.selection.setState({
    ...(session
      ? { nodeDid: session.nodeDid ?? null, sessionId: session.sessionId }
      : {}),
    ...selection,
  });
  if (session) {
    writeSession(app.stores.session, session);
    writeSessionGoalRead(app.stores.session, sessionGoalReadOf(session));
  }
  return app;
}

/** Starts the test as if the app launched with these experimental features
    switched; the rest keep their defaults. */
export function withFlags(flags: Partial<Record<FlagId, boolean>>) {
  resetPreferences(
    Object.fromEntries(
      Object.entries(flags).map(([id, on]) => [id, on ? "on" : "off"]),
    ) as Partial<Record<FlagId, "on" | "off">>,
  );
}

export function withApp(app: DesktopApp) {
  return function AppWrapper({ children }: { children: ReactNode }) {
    return <AppProvider value={app}>{children}</AppProvider>;
  };
}

export function renderIn(app: DesktopApp, ui: ReactElement) {
  return render(ui, { wrapper: withApp(app) });
}

export function renderRouted(
  app: DesktopApp,
  initial: Route,
  page: (route: Route) => ReactElement | null,
) {
  let nav: Nav | null = null;
  function Routed() {
    nav = useNav();
    bindNav(nav);
    /* a later test's navigate must not drive this unmounted nav */
    useEffect(() => () => bindNav(null), []);
    /* the kit's nav carries the desktop's routes (the plugin page among them) */
    return page(nav.route as Route);
  }
  const view = renderIn(
    app,
    <MemoryNavProvider
      initial={initial as Parameters<typeof MemoryNavProvider>[0]["initial"]}
    >
      <Routed />
    </MemoryNavProvider>,
  );
  return {
    ...view,
    nav: () =>
      nav! as Omit<Nav, "route" | "navigate"> & {
        readonly route: Route;
        navigate: (route: Route) => void;
      },
  };
}

/** Answers the question titled `title` with one of its buttons, and says what
    it asked. */
export async function answer(title: string, button: string) {
  const dialog = await screen.findByRole("alertdialog", { name: title });
  const asked = within(dialog).getByText(
    (_, element) => element?.getAttribute("data-slot") === "alert-dialog-description",
  ).textContent;
  const pressed = within(dialog).getByRole("button", { name: button });
  /* its yes is held for a moment */
  await waitFor(() => expect(pressed).toBeEnabled());
  await act(async () => {
    fireEvent.click(pressed);
  });
  return asked;
}
