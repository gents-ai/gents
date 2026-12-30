import { type ReactNode } from "react";
import { Button } from "@gents/ui/components/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@gents/ui/components/dialog";
import { useExclusivePopover } from "@/ui/hooks/useExclusivePopover";
import { useChosenKeys } from "@/ui/commands/keys";
import { currentRoute, navigate } from "@/ui/lib/router";
import { COMMAND_GROUPS, fixedKeys } from "./fixedKeys";
import { useSendKey } from "@/ui/preferences";
import { useHomeDid, useSelectedNodeDid } from "@/ui/hooks/useClient";
import { ArrowLeft, ArrowRight, BellDot, History, PanelLeft } from "lucide-react";
import { sidebar } from "@/ui/app/sidebarChange";
import { useApp } from "@/ui/app/AppContext";
import { switchToNode } from "@/ui/app/NodeSwitcher";
import { previousNode } from "@/hooks/activeNode";
import { sessionBack, sessionForward, stepTo } from "@/hooks/sessionTrail";
import { seenMarks } from "@/ui/app/sessionViews";
import { isNew } from "@/ui/lib/seen";
import { defaultScope, recentInScope, scopeContextOf } from "@/ui/lib/scope";
import { nodeOf, sessionKeyOf } from "@/hooks/fleetStore";
import "@/ui/commands/app";
import { keysOf, useCommand, useCommands, type Command } from "@/ui/commands/commands";
import { useCommandKeys } from "@/ui/commands/dispatch";
import "./SearchPalette";
import { ChordCaps, WrittenKeycaps } from "./settings/KeyEditor";
import { IN_DESKTOP, IS_MAC } from "./shortcutKeys";

/* Turn steps: ⌥⌘↑/↓ on a Mac. Elsewhere Ctrl+Alt+↑/↓ rotates the screen on
   many Windows PCs (Intel graphics) and switches workspace on some Linux
   desktops, and Ctrl+Shift+↑/↓ selects by paragraph in a text field, so
   they are Alt+↑/↓, outside text fields. */
const TURN_KEYS = {
  previous: {
    mac: { key: "ArrowUp", mod: true, alt: true },
    other: { key: "ArrowUp", alt: true },
  },
  next: {
    mac: { key: "ArrowDown", mod: true, alt: true },
    other: { key: "ArrowDown", alt: true },
  },
};

/* the session a route shows, if it shows one */
const openSessionId = () => {
  const here = currentRoute();
  return here?.name === "session" ? here.sessionId : null;
};

const transcriptScroller = () =>
  document.querySelector<HTMLElement>(
    '[data-slot="scroll-area-viewport"][data-following]',
  );

/* the composer on screen, New session's or an open session's; its field is
   an editable element, not a textarea */
const shownComposerField = () =>
  [
    ...document.querySelectorAll<HTMLElement>(
      '[data-slot="composer"] [contenteditable="true"]',
    ),
  ].find((field) => !field.closest("[hidden]")) ?? null;

const step = (by: -1 | 1) => {
  const scroller = transcriptScroller();
  if (!scroller) return false;
  scroller.dispatchEvent(new CustomEvent("transcript:step", { detail: by }));
};

/** The app's key listener, the commands that belong to no one page, and the
    reference that lists every command's keys. */
export function Shortcuts() {
  const nodeDid = useSelectedNodeDid();
  const homeDid = useHomeDid();
  const { actions, stores } = useApp();
  const sessionById = (id: string | null) =>
    id === null
      ? null
      : (Object.values(stores.fleet.getState().sessions).find(
          (s) => s.sessionId === id,
        ) ?? null);
  const goToSession = (s: { sessionId: string; nodeDid: string }) =>
    navigate({ name: "session", sessionId: s.sessionId, nodeDid: s.nodeDid });
  /* sessions in the sidebar's scope that finished since they were last on
     screen here, newest first, other than the one open */
  const newSessions = () => {
    const ctx = scopeContextOf(stores.fleet.getState(), nodeDid, homeDid ?? null);
    const open = openSessionId();
    const since = seenMarks.since();
    return recentInScope(defaultScope("recents"), ctx, Infinity).filter(
      (s) =>
        !s.archivedAt &&
        s.sessionId !== open &&
        isNew(s, seenMarks.of(sessionKeyOf(s)), since),
    );
  };
  const listed = (did: string) => nodeOf(stores.fleet.getState(), did) !== null;
  const dialog = useExclusivePopover();
  useCommandKeys();
  useCommand({
    id: "page.configuration",
    title: "Go to the node's configuration",
    group: "Pages",
    keys: { key: "3", mod: true },
    desktopOnly: true,
    run: () =>
      navigate(
        nodeDid ? { name: "agent", nodeDid, section: "agent" } : { name: "agents" },
      ),
  });
  useCommand({
    id: "node.last",
    title: "Switch to last node",
    group: "Nodes",
    keys: { key: "o", mod: true, shift: true },
    desktopOnly: true,
    icon: History,
    when: () => {
      const last = previousNode();
      return last !== null && last !== nodeDid && listed(last);
    },
    run: () => {
      const last = previousNode();
      if (last) switchToNode(last, actions.selectNode);
    },
  });
  useCommand({
    id: "session.previous",
    title: "Go to previous session",
    group: "Session",
    keys: {
      mac: { key: "[", code: "BracketLeft", mod: true, shift: true },
      other: { key: "Tab", mod: true, shift: true },
    },
    desktopOnly: true,
    icon: ArrowLeft,
    when: () => sessionById(sessionBack(openSessionId())) !== null,
    run: () => {
      const here = openSessionId();
      const s = sessionById(sessionBack(here));
      if (!s) return;
      stepTo(s.sessionId, here === null ? 0 : -1);
      goToSession(s);
    },
  });
  useCommand({
    id: "session.next",
    title: "Go to next session",
    group: "Session",
    keys: {
      mac: { key: "]", code: "BracketRight", mod: true, shift: true },
      other: { key: "Tab", mod: true },
    },
    desktopOnly: true,
    icon: ArrowRight,
    when: () => sessionById(sessionForward(openSessionId())) !== null,
    run: () => {
      const s = sessionById(sessionForward(openSessionId()));
      if (!s) return;
      stepTo(s.sessionId, 1);
      goToSession(s);
    },
  });
  useCommand({
    id: "session.next-new",
    title: "Go to next new session",
    group: "Session",
    keys: {
      mac: { key: "u", code: "KeyU", mod: true, alt: true },
      other: { key: "a", mod: true, shift: true },
    },
    desktopOnly: true,
    icon: BellDot,
    when: () => newSessions().length > 0,
    run: () => {
      const next = newSessions()[0];
      if (next) goToSession(next);
    },
  });
  useCommand({
    id: "composer.focus",
    title: "Focus the composer",
    group: "Session",
    keys: { key: "l", mod: true },
    desktopOnly: true,
    when: () => shownComposerField() !== null,
    run: () => shownComposerField()?.focus(),
  });
  useCommand({
    id: "transcript.previous-turn",
    title: "Previous turn",
    group: "Session",
    keys: TURN_KEYS.previous,
    yieldsToControls: true,
    notInFields: !IS_MAC,
    when: () => transcriptScroller() !== null,
    run: () => step(-1),
  });
  useCommand({
    id: "transcript.next-turn",
    title: "Next turn",
    group: "Session",
    keys: TURN_KEYS.next,
    yieldsToControls: true,
    notInFields: !IS_MAC,
    when: () => transcriptScroller() !== null,
    run: () => step(1),
  });
  useCommand({
    id: "sidebar.toggle",
    title: "Expand or collapse the sidebar",
    group: "Pages",
    /* ⌃⌘S as well, as the platform's own sidebars use */
    keys: [{ key: "b", mod: true }, { mac: { key: "s", mod: true, ctrl: true } }],
    icon: PanelLeft,
    run: () => sidebar.toggle(),
  });
  useCommand({
    id: "help.shortcuts",
    title: "Show keyboard shortcuts",
    group: "Help",
    keys: { key: "/", mod: true },
    run: () => dialog.onOpenChange(!dialog.open),
  });
  const commands = useCommands();
  const sendKey = useSendKey();
  useChosenKeys();
  return (
    <Dialog
      open={dialog.open}
      onOpenChange={dialog.onOpenChange}
      onOpenChangeComplete={dialog.onOpenChangeComplete}
    >
      <DialogContent
        ref={dialog.popupRef}
        className="sm:max-w-md"
        data-testid="shortcuts-help"
      >
        <DialogHeader>
          <DialogTitle>Keyboard shortcuts</DialogTitle>
          <DialogDescription>
            {IN_DESKTOP
              ? "The app’s keys, by where they act."
              : "The desktop app’s keys. In a browser, tab and window keys stay with the browser."}
          </DialogDescription>
        </DialogHeader>
        {/* out to the dialog's edges, so the scroll bar stays off the keys */}
        <div className="-mx-6 grid max-h-[60vh] gap-5 overflow-y-auto px-6">
          {COMMAND_GROUPS.map((group) => (
            <KeyRows
              key={group}
              title={group}
              rows={rowsOf(commands.filter((c) => c.group === group))}
            />
          ))}
          {fixedKeys(sendKey).map(({ title, rows }) => (
            <KeyRows
              key={title}
              title={title}
              rows={rows.map(([keys, does]) => ({
                does,
                keys: <WrittenKeycaps keys={keys} />,
              }))}
            />
          ))}
        </div>
        <Button
          variant="outline"
          size="sm"
          className="justify-self-end"
          onClick={() => {
            dialog.onOpenChange(false);
            navigate({ name: "settings", section: "shortcuts" });
          }}
        >
          Change shortcuts
        </Button>
      </DialogContent>
    </Dialog>
  );
}

/* each command with keys, as written on this platform */
const rowsOf = (commands: readonly Command[]): KeyRow[] =>
  commands.flatMap((c) => {
    const chords = keysOf(c);
    if (c.keysText)
      return [{ does: c.title, keys: <WrittenKeycaps keys={c.keysText} /> }];
    return chords.length
      ? [{ does: c.title, keys: <ChordCaps chords={chords} /> }]
      : [];
  });

type KeyRow = { does: string; keys: ReactNode };

/* names down one edge and keys down the other, so both line up through every
   group, however long a key is */
function KeyRows({ title, rows }: { title: string; rows: KeyRow[] }) {
  if (!rows.length) return null;
  return (
    <section className="grid gap-1">
      <h3 className="text-xs font-medium tracking-wide text-muted-foreground uppercase">
        {title}
      </h3>
      <dl className="text-sm">
        {rows.map(({ does, keys }) => (
          <div key={does} className="flex min-h-8 items-center justify-between gap-4">
            <dt>{does}</dt>
            <dd className="flex shrink-0 items-center gap-2">{keys}</dd>
          </div>
        ))}
      </dl>
    </section>
  );
}
