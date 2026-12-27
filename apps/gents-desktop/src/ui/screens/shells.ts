/* The Terminal panel's shells: one for each session, on this computer. A
   shell outlives the panel, which unmounts whenever another panel tab or
   session is shown, and ends with its tab, or with the app. */
import type { FitAddon } from "@xterm/addon-fit";
import type { Terminal } from "@xterm/xterm";
import { createStore } from "zustand/vanilla";
import { useStore } from "zustand";
import { errorText } from "../../lib/errorText";
import { isExternalUrl } from "../../lib/externalLinks";
import { isMacTauriShell } from "../../lib/shellPlatform";
import {
  terminalAllow,
  terminalClose,
  terminalDisallow,
  terminalDrawn,
  terminalInput,
  terminalNow,
  terminalOpen,
  terminalReset,
  terminalResize,
  type TerminalNow,
  windowLabel,
} from "../../lib/nativeShell";
import { fontFamily, onThemeChange, terminalTheme } from "./terminal";

export type ShellState =
  | { kind: "starting" }
  | ({ kind: "running" } & TerminalNow)
  | ({ kind: "ended"; code: number } & TerminalNow)
  | { kind: "failed"; error: string };

type Shell = {
  id: string;
  /** what xterm draws in; moved between hosts as the panel comes and goes */
  el: HTMLElement;
  term: Terminal | null;
  fit: FitAddon | null;
  begun: boolean;
  onLink: (url: string) => void;
  dispose: () => void;
};

const STARTING: ShellState = { kind: "starting" };
/* output is reported as drawn in steps, well under what the native side
   lets go undrawn */
const DRAWN_STEP = 64 * 1024;
/* a program starting or ending, or a new folder, shows in what the shell
   prints; how long after it to look, at most once in that time */
const LOOK_AFTER_MS = 250;

const shells = new Map<string, Shell>();
const states = createStore<Record<string, ShellState>>(() => ({}));
let made = 0;
/* shells left by a page that was reloaded end before a new one starts */
let cleared: Promise<unknown> = Promise.resolve();

export const useShellState = (sessionId: string): ShellState =>
  useStore(states, (all) => all[sessionId] ?? STARTING);

/** Whether this window can have shells: they only answer the main view
    (capabilities/terminal.json). */
export const hasShells = () => isMacTauriShell() && windowLabel() === "main";

export function resetShells() {
  cleared = terminalReset().catch(() => {});
}

/** Asks for the terminal as it is switched on. A window that can't ask leaves
    it to the first shell. */
export async function allowShells(): Promise<boolean> {
  return !hasShells() || terminalAllow().catch(() => true);
}

/** Takes the person's permission back, for a page started with it off. */
export function disallowShells() {
  void terminalDisallow().catch(() => {});
}

/** Sends what is typed one call at a time: calls made together may be
    handled in any order. */
export function inOrder(send: (data: string) => Promise<unknown>) {
  let waiting = "";
  let sending = false;
  const next = async () => {
    if (sending) return;
    sending = true;
    while (waiting) {
      const data = waiting;
      waiting = "";
      await send(data).catch(() => {});
    }
    sending = false;
  };
  return (data: string) => {
    waiting += data;
    void next();
  };
}

/** Pastes text without its control characters. A shell holds pasted text for
    the person to look over, up to a marker that starts with an escape: left
    in, a page's copied text could end the paste early and run the rest. */
function pasteSafely(event: ClipboardEvent, term: Terminal) {
  event.preventDefault();
  event.stopPropagation();
  const text = event.clipboardData?.getData("text/plain") ?? "";
  term.paste(text.replace(/[^\P{Cc}\t\n\r]/gu, ""));
}

function create(sessionId: string): Shell {
  const el = document.createElement("div");
  el.className = "size-full";
  const shell: Shell = {
    id: `shell-${Date.now().toString(36)}-${++made}`,
    el,
    term: null,
    fit: null,
    begun: false,
    onLink: () => {},
    dispose: () => {},
  };
  shells.set(sessionId, shell);
  states.setState({ [sessionId]: STARTING });
  return shell;
}

async function begin(sessionId: string, shell: Shell, folder: string | null) {
  shell.begun = true;
  const current = () => shells.get(sessionId) === shell;
  const become = (state: ShellState) => {
    if (current()) states.setState({ [sessionId]: state });
  };
  try {
    const [{ Terminal }, { FitAddon }, { WebLinksAddon }] = await Promise.all([
      import("@xterm/xterm"),
      import("@xterm/addon-fit"),
      import("@xterm/addon-web-links"),
      import("@xterm/xterm/css/xterm.css"),
      cleared,
    ]);
    if (!current()) return;
    const follow = (_event: MouseEvent, url: string) => {
      if (isExternalUrl(url)) shell.onLink(url);
    };
    const theme = () => {
      const colors = terminalTheme("--color-background");
      return { ...colors, cursor: colors.foreground };
    };
    const term = new Terminal({
      linkHandler: { activate: follow },
      scrollback: 10_000,
      fontFamily: fontFamily(),
      fontSize: 12,
      lineHeight: 1.2,
      /* programs pick colors for a dark screen; keep them readable on ours */
      minimumContrastRatio: 4.5,
      theme: theme(),
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.loadAddon(new WebLinksAddon(follow));
    const themes = onThemeChange(() => {
      term.options.theme = theme();
    });
    shell.dispose = () => {
      themes();
      term.dispose();
    };
    shell.term = term;
    shell.fit = fit;
    /* ahead of the terminal's own handling, which keeps the markers */
    shell.el.addEventListener("paste", (event) => pasteSafely(event, term), true);
    term.open(shell.el);
    fit.fit();

    let drawn = 0;
    let now: TerminalNow | null = null;
    let code: number | null = null;
    let looking = false;
    const look = () => {
      if (looking) return;
      looking = true;
      setTimeout(async () => {
        if (!current()) return;
        const seen = await terminalNow(shell.id).catch(() => null);
        looking = false;
        if (!seen || !now || code !== null) return;
        const next = {
          program: seen.program ?? now.program,
          cwd: seen.cwd ?? now.cwd,
        };
        if (next.program === now.program && next.cwd === now.cwd) return;
        now = next;
        become({ kind: "running", ...now });
      }, LOOK_AFTER_MS);
    };
    const opened = await terminalOpen(
      { id: shell.id, cwd: folder, cols: term.cols, rows: term.rows },
      (event) => {
        if (!current()) return;
        if (event instanceof ArrayBuffer) {
          const bytes = new Uint8Array(event);
          look();
          term.write(bytes, () => {
            drawn += bytes.length;
            if (drawn < DRAWN_STEP) return;
            void terminalDrawn(shell.id, drawn).catch(() => {});
            drawn = 0;
          });
          return;
        }
        code = event.exit;
        term.options.disableStdin = true;
        /* one that ended before its start was answered is told below */
        if (now) become({ kind: "ended", ...now, code });
      },
    );
    /* its tab closed while the person was being asked */
    if (!current()) return void terminalClose(shell.id).catch(() => {});
    now = opened;
    term.onData(inOrder((data) => terminalInput(shell.id, data)));
    term.onResize(({ cols, rows }) => {
      void terminalResize(shell.id, cols, rows).catch(() => {});
    });
    /* the panel may have changed size since */
    fit.fit();
    void terminalResize(shell.id, term.cols, term.rows).catch(() => {});
    become(
      code === null ? { kind: "running", ...now } : { kind: "ended", ...now, code },
    );
    if (document.activeElement === document.body) term.focus();
  } catch (error) {
    become({ kind: "failed", error: errorText(error) });
  }
}

/** Shows a session's shell in `host`, starting one in `folder` if it has
    none. Returns what takes it out again; the shell runs on. */
export function showShell(
  sessionId: string,
  host: HTMLElement,
  { folder, onLink }: { folder: string | null; onLink: (url: string) => void },
) {
  const shell = shells.get(sessionId) ?? create(sessionId);
  shell.onLink = onLink;
  host.append(shell.el);
  if (!shell.begun) void begin(sessionId, shell, folder);
  const sizes = new ResizeObserver(() => {
    if (shell.el.isConnected) shell.fit?.fit();
  });
  sizes.observe(host);
  return () => {
    sizes.disconnect();
    shell.el.remove();
  };
}

export function closeShell(sessionId: string) {
  const shell = shells.get(sessionId);
  if (!shell) return;
  shells.delete(sessionId);
  shell.el.remove();
  shell.dispose();
  states.setState(
    Object.fromEntries(
      Object.entries(states.getState()).filter(([id]) => id !== sessionId),
    ),
    true,
  );
  void terminalClose(shell.id).catch(() => {});
}

/** Ends the shells whose session no longer has the panel's tab. */
export function closeShellsWithoutTab(hasTab: (sessionId: string) => boolean) {
  for (const sessionId of [...shells.keys()])
    if (!hasTab(sessionId)) closeShell(sessionId);
}
