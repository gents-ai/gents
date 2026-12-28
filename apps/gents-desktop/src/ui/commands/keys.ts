import { useStore } from "zustand";
import { createStore } from "zustand/vanilla";
import { IS_MAC } from "@/ui/screens/shortcutKeys";

/** A key and the modifiers held with it. `mod` is the app's command key: ⌘
    on a Mac, Ctrl elsewhere. `ctrl` is the Control key itself, which on a
    Mac is ⌃ and elsewhere is the same key as `mod`. `key` is the key's value
    (`KeyboardEvent.key`), lowercased for letters, and how the chord is
    written. `code` matches the physical key instead (`KeyboardEvent.code`),
    for a key whose value changes with a modifier or the layout: ⇧⌘[ reports
    "{" on a US keyboard and "[" needs ⌥ on some others, and on a Mac ⌥
    turns letters and digits into other characters (⌥B is "∫"). */
export type Chord = {
  key: string;
  code?: string;
  mod?: boolean;
  ctrl?: boolean;
  alt?: boolean;
  shift?: boolean;
};

/** A command's keys: one chord on every platform, or one each. */
export type KeySpec = Chord | { mac?: Chord; other?: Chord };

const isChord = (spec: KeySpec): spec is Chord => "key" in spec;

/** the chord a spec gives this platform, if any */
export const chordOn = (spec: KeySpec | undefined, mac = IS_MAC): Chord | null =>
  !spec ? null : isChord(spec) ? spec : ((mac ? spec.mac : spec.other) ?? null);

/* the physical modifiers a chord asks for */
const held = (chord: Chord, mac: boolean) => ({
  meta: mac && !!chord.mod,
  ctrl: mac ? !!chord.ctrl : !!(chord.mod || chord.ctrl),
  alt: !!chord.alt,
  shift: !!chord.shift,
});

/** Whether a key press is exactly this chord: the same key and the same
    modifiers, no more, so ⌃⌘J is not ⌘J and ⌃K stays with text editing. */
export function matches(
  chord: Chord,
  e: Pick<KeyboardEvent, "key" | "metaKey" | "ctrlKey" | "altKey" | "shiftKey"> &
    Partial<Pick<KeyboardEvent, "code">>,
  mac = IS_MAC,
): boolean {
  const want = held(chord, mac);
  return (
    e.metaKey === want.meta &&
    e.ctrlKey === want.ctrl &&
    e.altKey === want.alt &&
    e.shiftKey === want.shift &&
    (chord.code
      ? e.code === chord.code
      : e.key.toLowerCase() === chord.key.toLowerCase())
  );
}

const SHOWN: Record<string, string> = {
  arrowup: "↑",
  arrowdown: "↓",
  arrowleft: "←",
  arrowright: "→",
  enter: "↵",
  escape: "Esc",
  tab: "Tab",
  backspace: "Backspace",
  delete: "Delete",
  space: "Space",
  pageup: "Page Up",
  pagedown: "Page Down",
};
const shownKey = (key: string) => SHOWN[key.toLowerCase()] ?? key.toUpperCase();

/** The keys of a chord, in the order they are written: ⌃⌥⇧⌘K on a Mac,
    Ctrl Alt Shift K elsewhere. */
export function chordKeys(chord: Chord, mac = IS_MAC): string[] {
  const h = held(chord, mac);
  const keys = mac
    ? [h.ctrl && "⌃", h.alt && "⌥", h.shift && "⇧", h.meta && "⌘"]
    : [h.ctrl && "Ctrl", h.alt && "Alt", h.shift && "Shift"];
  return [...keys, shownKey(chord.key)].filter((key): key is string => Boolean(key));
}

/** How a chord is written: "⌃⌥⇧⌘K" on a Mac, "Ctrl+Alt+Shift+K" elsewhere. */
export const chordText = (chord: Chord, mac = IS_MAC) =>
  chordKeys(chord, mac).join(mac ? "" : "+");

/** The same for `aria-keyshortcuts`, e.g. "Meta+Shift+J". */
export function chordAria(chord: Chord, mac = IS_MAC): string {
  const h = held(chord, mac);
  const key = chord.key.length === 1 ? chord.key.toUpperCase() : chord.key;
  return [
    h.ctrl && "Control",
    h.alt && "Alt",
    h.shift && "Shift",
    h.meta && "Meta",
    key,
  ]
    .filter(Boolean)
    .join("+");
}

/** Keys a person has changed on this device, by command id: every key the
    command answers to now, or none. */
export type KeyChoices = Readonly<Record<string, readonly Chord[]>>;

/* The preferences keep these and set them here, so the commands don't read
   storage themselves. */
const chosen = createStore<{ keys: KeyChoices }>(() => ({ keys: {} }));
export const setChosenKeys = (keys: KeyChoices) => chosen.setState({ keys });
export const chosenKeys = () => chosen.getState().keys;
export const useChosenKeys = () => useStore(chosen, (s) => s.keys);

/* a key's name on a US keyboard, for one pressed with a modifier that
   changes what it types: ⌥B is "∫" and ⇧[ is "{" */
const NAMED: Record<string, string> = {
  BracketLeft: "[",
  BracketRight: "]",
  Minus: "-",
  Equal: "=",
  Comma: ",",
  Period: ".",
  Slash: "/",
  Backslash: "\\",
  Semicolon: ";",
  Quote: "'",
  Backquote: "`",
  Space: "Space",
};
const codeName = (code: string) =>
  /^(?:Key([A-Z])|Digit([0-9]))$/.exec(code)?.slice(1).find(Boolean)?.toLowerCase() ??
  NAMED[code];

const MODIFIERS = ["Shift", "Control", "Alt", "Meta", "AltGraph", "CapsLock", "Fn"];

type Pressed = Pick<
  KeyboardEvent,
  "key" | "code" | "metaKey" | "ctrlKey" | "altKey" | "shiftKey"
>;

/** The chord a key press makes, or null for a modifier on its own. */
export function chordOf(e: Pressed, mac = IS_MAC): Chord | null {
  if (MODIFIERS.includes(e.key) || e.key === "Dead" || e.key === "Process") {
    /* a dead key (⌥E) still names its place on the keyboard */
    if (e.key !== "Dead" || !codeName(e.code)) return null;
  }
  const mods = {
    ...((mac ? e.metaKey : e.ctrlKey) && { mod: true }),
    ...(mac && e.ctrlKey && { ctrl: true }),
    ...(e.altKey && { alt: true }),
    ...(e.shiftKey && { shift: true }),
  };
  const name = codeName(e.code);
  const altered = e.altKey || (e.shiftKey && !/^[a-z]$/i.test(e.key));
  if (name && (altered || e.key === " ")) return { key: name, code: e.code, ...mods };
  return { key: e.key.length === 1 ? e.key.toLowerCase() : e.key, ...mods };
}

/** Whether a chord can be a command's: one that types nothing, which takes
    the command key (or, off a Mac, Alt) or a function key. */
export const isUsable = (chord: Chord, mac = IS_MAC) =>
  Boolean(chord.mod || (!mac && chord.alt)) || /^F([1-9]|1[0-9])$/.test(chord.key);

/* What the system, the window's own menus, text fields and the app's fixed
   keys answer to, as chordText writes them. */
const KEPT_ON_MAC =
  "⌘C ⌘V ⌘X ⌘A ⌘Z ⇧⌘Z ⌥⇧⌘V ⌘Q ⌘W ⌘T ⇧⌘N ⌘M ⌘H ⌥⌘H ⌃⌘F ⌃⌘Q ⌘Space ⌘Tab ⇧⌘Tab ⌘` ⇧⌘` ⇧⌘3 ⇧⌘4 ⇧⌘5 ⌘= ⇧⌘= ⌘+ ⌘- ⌘0 ⌘F ⌘G ⇧⌘G ⌘↵ ⌘← ⌘→ ⌘↑ ⌘↓ ⇧⌘← ⇧⌘→ ⇧⌘↑ ⇧⌘↓ ⌘[ ⌘] ⌘Backspace";
const KEPT_ELSEWHERE =
  "Ctrl+C Ctrl+V Ctrl+X Ctrl+A Ctrl+Z Ctrl+Y Ctrl+Shift+Z Ctrl+Shift+V Ctrl+= Ctrl+Shift+= Ctrl++ Ctrl+- Ctrl+0 Ctrl+F Ctrl+G Ctrl+Shift+G F3 Shift+F3 Ctrl+↵ Ctrl+← Ctrl+→ Ctrl+↑ Ctrl+↓ Ctrl+Shift+← Ctrl+Shift+→ Ctrl+Shift+↑ Ctrl+Shift+↓ Ctrl+Backspace Ctrl+Delete Alt+F4 Alt+Tab Alt+Space Alt+← Alt+→ Ctrl+Alt+Delete";
const kept = (mac: boolean) => (mac ? KEPT_ON_MAC : KEPT_ELSEWHERE).split(" ");

/** Whether something other than a command already answers to a chord. */
export const isKept = (chord: Chord, mac = IS_MAC) =>
  kept(mac).includes(chordText(chord, mac));

const flags = ["mod", "ctrl", "alt", "shift"] as const;

function restoreChord(stored: unknown): Chord[] {
  if (typeof stored !== "object" || stored === null) return [];
  const { key, code, ...held } = stored as Record<string, unknown>;
  if (typeof key !== "string" || !key) return [];
  return [
    {
      key,
      ...(typeof code === "string" && { code }),
      ...Object.fromEntries(
        flags.flatMap((f) => (held[f] === true ? [[f, true]] : [])),
      ),
    },
  ];
}

/** The choices read back from storage, without what isn't a chord. */
export function restoreKeys(stored: unknown): KeyChoices {
  if (typeof stored !== "object" || stored === null) return {};
  return Object.fromEntries(
    Object.entries(stored).flatMap(([id, keys]) =>
      Array.isArray(keys) ? [[id, keys.flatMap(restoreChord)]] : [],
    ),
  );
}
