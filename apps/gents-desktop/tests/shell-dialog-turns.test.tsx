import { act, render, screen } from "@testing-library/react";
import { useState } from "react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  DesktopSessionSnapshot,
  SyncHealthView,
} from "@source-inc/gents-desktop-client";

const popoverControl = vi.hoisted(() => ({
  completions: new Map<string, () => void>(),
}));

vi.mock("@gents/ui/components/popover", async () => {
  const React = await import("react");
  type RootProps = {
    open: boolean;
    onOpenChange: (open: boolean) => void;
    onOpenChangeComplete?: (open: boolean) => void;
    children: React.ReactNode;
  };
  const Context = React.createContext<
    RootProps & { mounted: boolean; triggerRef: React.RefObject<HTMLElement | null> }
  >({
    open: false,
    onOpenChange: () => undefined,
    mounted: false,
    children: null,
    triggerRef: { current: null },
  });
  function Popover(props: RootProps) {
    const id = React.useId();
    const triggerRef = React.useRef<HTMLElement | null>(null);
    const [mounted, setMounted] = React.useState(props.open);
    const { onOpenChangeComplete } = props;
    React.useEffect(() => {
      if (props.open) {
        setMounted(true);
        popoverControl.completions.delete(id);
      } else if (mounted) {
        popoverControl.completions.set(id, () => {
          setMounted(false);
          popoverControl.completions.delete(id);
          onOpenChangeComplete?.(false);
        });
      }
      return () => {
        popoverControl.completions.delete(id);
      };
    }, [id, mounted, props.open, onOpenChangeComplete]);
    const { open, onOpenChange } = props;
    React.useEffect(() => {
      if (!open) return;
      const outside = (event: PointerEvent) => {
        const target = event.target as Node;
        if (triggerRef.current?.contains(target)) return;
        if ((target as Element).closest?.("[data-test-popup]")) return;
        onOpenChange(false);
      };
      document.addEventListener("pointerdown", outside, true);
      return () => document.removeEventListener("pointerdown", outside, true);
    }, [open, onOpenChange]);
    return (
      <Context.Provider value={{ ...props, mounted, triggerRef }}>
        {props.children}
      </Context.Provider>
    );
  }
  function PopoverTrigger({
    render,
    children,
    onMouseEnter: _e,
    onMouseLeave: _l,
    ...props
  }: any) {
    const root = React.useContext(Context);
    return React.cloneElement(render ?? <button />, {
      ...props,
      ref: root.triggerRef,
      "aria-expanded": root.open,
      onClick: () => root.onOpenChange(!root.open),
      children,
    });
  }
  const PopoverContent = React.forwardRef<HTMLDivElement, any>(function Content(
    {
      align: _align,
      side: _side,
      onMouseEnter: _e,
      onMouseLeave: _l,
      children,
      ...props
    },
    ref,
  ) {
    const root = React.useContext(Context);
    return root.mounted ? (
      <div ref={ref} role="dialog" data-test-popup="" {...props}>
        {children}
      </div>
    ) : null;
  });
  return { Popover, PopoverTrigger, PopoverContent };
});

vi.mock("../src/ui/screens/Markdown", () => ({
  CopyButton: () => null,
  Markdown: ({ children }: { children: string }) => <div>{children}</div>,
}));
vi.mock("../src/ui/screens/BehaviorPicker", () => ({ AgentPicker: () => null }));
vi.stubGlobal(
  "IntersectionObserver",
  class {
    observe() {}
    disconnect() {}
  },
);

import { AppShell } from "../src/ui/app/AppShell";
import { TooltipProvider } from "@gents/ui/components/tooltip";
import { SessionScreen } from "../src/ui/screens/SessionScreen";
import { MemoryNavProvider } from "@gents/shell";
import { testApp } from "./app-fixture";
import { AppProvider } from "../src/ui/app/AppContext";

const healthy: SyncHealthView = {
  state: "healthy",

  runtimeCount: 1,
  connectedRuntimeCount: 1,

  cause: null,
  nextAction: null,
};

const context = {
  estimatedDurableTokens: 0,
  estimatedConversationTokens: 0,
  contextWindow: 128_000,
  compactionThreshold: 0.8,
  compactionThresholdTokens: 102_400,
  durableMessageCount: 0,
  providerMessageCount: 0,
  totalCompactedMessages: 0,
  sessionCompactionCount: null,
  requestReductionHistoryLoaded: false,
  compactions: [],
  lastRequest: null,
};

function sessionApp() {
  return testApp({
    snapshot: { bootstrap: {}, client: { deployments: [], syncHealth: healthy } },
    api: {
      sessionProvenance: vi.fn().mockResolvedValue(null),
      fetchOperationsSnapshot: vi.fn().mockResolvedValue(null),
    },
    session: {
      sessionId: "session",
      nodeDid: "did:key:node",
      agentDid: "agent",
      title: "Session",
      turnState: "completed",
      timelineItems: [],
      timelinePage: { hasOlder: false },
      latestRequestId: "request",
      latestRequestOutcome: null,
      goal: null,
      context,
    } as unknown as DesktopSessionSnapshot,
    selection: { agentDid: "agent" },
  });
}

function Harness() {
  const [app] = useState(sessionApp);
  return (
    <AppProvider value={app}>
      <MemoryNavProvider initial={{ name: "session", sessionId: "session-1" }}>
        <TooltipProvider>
          <AppShell route={{ name: "session", sessionId: "session-1" }}>
            <SessionScreen />
          </AppShell>
        </TooltipProvider>
      </MemoryNavProvider>
    </AppProvider>
  );
}

async function acknowledgeClose() {
  await act(async () => {
    for (const complete of [...popoverControl.completions.values()]) complete();
  });
}

const dialogs = () => document.querySelectorAll('[role="dialog"]');

describe("shell dialogs take turns (#1778)", () => {
  afterEach(() => vi.restoreAllMocks());

  it("sync popover, then context meter, then the side panel never stack", async () => {
    /* a window wide enough for the rail, whose sync status opens a popover,
       and too narrow to dock the side panel, which opens as a sheet */
    vi.spyOn(window, "matchMedia").mockImplementation(
      (query) =>
        ({
          matches: query === "(min-width: 768px)",
          media: query,
          addEventListener: () => {},
          removeEventListener: () => {},
        }) as unknown as MediaQueryList,
    );
    const user = userEvent.setup();
    render(<Harness />);

    await user.click(screen.getByRole("button", { name: /Show connection details/ }));
    expect(screen.getByRole("dialog", { name: "Connection details" })).toBeVisible();

    await user.click(screen.getByTestId("context-meter"));
    expect(dialogs().length).toBeLessThanOrEqual(1);
    await acknowledgeClose();
    expect(
      await screen.findByRole("dialog", { name: "Session context details" }),
    ).toBeVisible();
    expect(dialogs()).toHaveLength(1);

    const [more] = screen.getAllByRole("button", { name: "More" });
    await user.click(more!);
    await user.click(await screen.findByRole("menuitem", { name: "Started sessions" }));
    expect(dialogs()).toHaveLength(1);
    expect(
      screen.queryByRole("dialog", { name: "Side panel" }),
    ).not.toBeInTheDocument();

    await acknowledgeClose();
    expect(
      await screen.findByRole("dialog", { name: "Side panel" }),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("dialog", { name: "Session context details" }),
    ).not.toBeInTheDocument();
    expect(dialogs()).toHaveLength(1);
  });
});
