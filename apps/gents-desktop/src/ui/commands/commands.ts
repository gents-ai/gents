import { useEffect, useRef, type ComponentType } from "react";
import { createRegistry } from "@/ui/app/registry";
import type { FlagId } from "@/ui/lib/flags";
import { IN_DESKTOP, IS_MAC } from "@/ui/screens/shortcutKeys";
import {
  chordAria,
  chordOn,
  chordText,
  chosenKeys,
  useChosenKeys,
  type Chord,
  type KeyChoices,
  type KeySpec,
} from "./keys";

export type CommandGroup = "Pages" | "Nodes" | "Panel" | "Session" | "Help";

/** Something a person can do from a key, the shortcuts reference and the
    search palette, declared once. */
export type Command = {
  id: string;
  title: string;
  group: CommandGroup;
  /** its key, or a family of keys (each passed to `run` by its index) */
  keys?: KeySpec | readonly KeySpec[];
  /** how a family of keys is written, e.g. "⌘1–9" */
  keysText?: string;
  /** a browser keeps the key for itself, so it works only in the app */
  desktopOnly?: boolean;
  /** the key belongs to a control that has focus and arrow keys of its own
      (a list, a menu, a divider) before it belongs to the command */
  yieldsToControls?: boolean;
  /** the key is typing's in a text field, so it acts only outside one */
  notInFields?: boolean;
  /** the experimental feature it belongs to: while that is off it can't run,
      and isn't named among the actions to give keys to */
  flag?: FlagId;
  /** whether it can run here and now; a key it can't use goes on to the page */
  when?: () => boolean;
  /** runs it; returning false leaves the key to the page */
  run: (index: number) => boolean | void;
  icon?: ComponentType<{ className?: string }>;
  /** listed in the search palette's Actions; true unless said otherwise */
  palette?: boolean;
};

const registry = createRegistry<Command>();

export const registerCommand = registry.register;
export const getCommand = registry.get;
export const listCommands = registry.list;
export const useCommands = registry.useList;
export const clearCommands = registry.clear;

/** Registers a command for as long as the component is mounted. Its `run`
    and `when` are read when it's invoked, so they may close over state. */
export function useCommand(command: Command) {
  const latest = useRef(command);
  latest.current = command;
  const {
    id,
    title,
    group,
    keysText,
    desktopOnly,
    yieldsToControls,
    notInFields,
    icon,
    palette,
  } = command;
  const keys = JSON.stringify(command.keys ?? null);
  useEffect(
    () =>
      registerCommand({
        ...latest.current,
        when: () => latest.current.when?.() ?? true,
        run: (index) => latest.current.run(index),
      }),
    // the key spec is compared by value; run and when are read through `latest`
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [
      id,
      title,
      group,
      keys,
      keysText,
      desktopOnly,
      yieldsToControls,
      notInFields,
      icon,
      palette,
    ],
  );
}

const specs = (keys: Command["keys"]): readonly KeySpec[] =>
  !keys ? [] : Array.isArray(keys) ? keys : [keys as KeySpec];

const ownChords = (command: Pick<Command, "keys">, mac: boolean) =>
  specs(command.keys).map((spec) => chordOn(spec, mac));

/** The chords a command answers to on this platform, by index: the ones a
    person chose, else those it came with. */
export const chordsOf = (command: Pick<Command, "id" | "keys">, mac = IS_MAC) =>
  chosenKeys()[command.id] ?? ownChords(command, mac);

/** The same, without the places a family leaves empty here. */
export const keysOf = (command: Pick<Command, "id" | "keys">, mac = IS_MAC) =>
  chordsOf(command, mac).filter((c): c is Chord => c !== null);

/* in a browser, a desktop-only key stays with the browser */
const ownWork = (command: Pick<Command, "desktopOnly">) =>
  IN_DESKTOP || !command.desktopOnly;

/** Whether the command's keys work here. One a person chose always does. */
export const keysWorkHere = (command: Pick<Command, "id" | "desktopOnly">) =>
  ownWork(command) || command.id in chosenKeys();

/** The chords that work here. */
export const keysHere = (
  command: Pick<Command, "id" | "keys" | "desktopOnly">,
  mac = IS_MAC,
) => (keysWorkHere(command) ? keysOf(command, mac) : []);

const own = (command: Command, mac: boolean) =>
  ownWork(command) ? ownChords(command, mac).filter((c): c is Chord => c !== null) : [];

const written = (chords: readonly Chord[], mac: boolean) =>
  chords.map((c) => chordText(c, mac)).join(" ");

const holds = (chords: readonly Chord[], chord: Chord, mac: boolean) =>
  chords.some((c) => chordText(c, mac) === chordText(chord, mac));

/** Another command that answers to a chord, if there is one. */
export const otherWith = (
  id: string,
  chord: Chord,
  commands: readonly Command[] = listCommands(),
  mac = IS_MAC,
) => commands.find((c) => c.id !== id && holds(keysHere(c, mac), chord, mac)) ?? null;

/* Once command `id` lets go of some chords, one that lost them to it has them
   back, as far as they're free. One a person changed since keeps its keys. */
function giveBack(
  next: Record<string, readonly Chord[]>,
  id: string,
  letGo: readonly Chord[],
  commands: readonly Command[],
  mac: boolean,
) {
  for (const other of commands) {
    const given = next[other.id];
    const had = own(other, mac);
    if (!given || other.id === id || !had.some((c) => holds(letGo, c, mac))) continue;
    const taken = commands.flatMap((c) =>
      c.id === other.id ? [] : (next[c.id] ?? own(c, mac)),
    );
    const free = had.filter((c) => !holds(taken, c, mac));
    const left = free.filter((c) => !holds(letGo, c, mac));
    if (written(given, mac) !== written(left, mac)) continue;
    if (free.length === had.length) delete next[other.id];
    else next[other.id] = free;
  }
}

/** The choices once a command answers to `keys`, and no other command to any
    of them. */
export function choosing(
  id: string,
  keys: readonly Chord[],
  commands: readonly Command[] = listCommands(),
  mac = IS_MAC,
): KeyChoices {
  const next: Record<string, readonly Chord[]> = { ...chosenKeys(), [id]: keys };
  for (const other of commands) {
    if (other.id === id) continue;
    const had = keysHere(other, mac);
    const left = had.filter((chord) => !holds(keys, chord, mac));
    if (left.length < had.length) next[other.id] = left;
  }
  /* back to what it came with is no change */
  const command = commands.find((c) => c.id === id);
  if (!command) return next;
  if (ownWork(command) && written(own(command, mac), mac) === written(keys, mac))
    delete next[id];
  const letGo = keysHere(command, mac).filter((chord) => !holds(keys, chord, mac));
  giveBack(next, id, letGo, commands, mac);
  return next;
}

/** The choices once a command has the keys it came with again. Another that
    was given one of them loses it; left with none, it has its own back, as
    far as they are free. */
export function resetting(
  id: string,
  commands: readonly Command[] = listCommands(),
  mac = IS_MAC,
): KeyChoices {
  const next: Record<string, readonly Chord[]> = { ...chosenKeys() };
  delete next[id];
  const command = commands.find((c) => c.id === id);
  if (!command) return next;
  const keys = own(command, mac);
  for (const other of commands) {
    const given = next[other.id];
    if (!given || other.id === id) continue;
    const left = given.filter((chord) => !holds(keys, chord, mac));
    if (left.length === given.length) continue;
    if (left.length > 0) {
      next[other.id] = left;
      continue;
    }
    const taken = commands.flatMap((c) =>
      c.id === other.id ? [] : (next[c.id] ?? own(c, mac)),
    );
    const had = own(other, mac);
    const free = had.filter((chord) => !holds(taken, chord, mac));
    if (free.length === had.length) delete next[other.id];
    else next[other.id] = free;
  }
  const letGo = keysHere(command, mac).filter((chord) => !holds(keys, chord, mac));
  giveBack(next, id, letGo, commands, mac);
  return next;
}

/** How a command's keys are written, for the reference and tooltips. */
export function keysTextOf(command: Command, mac = IS_MAC): string | undefined {
  if (command.keysText) return command.keysText;
  const chords = keysOf(command, mac);
  return chords.length ? chords.map((c) => chordText(c, mac)).join(" / ") : undefined;
}

const hintOf = (command: Command | null) =>
  command && keysWorkHere(command) ? keysTextOf(command) : undefined;

const ariaOf = (command: Command | null) => {
  if (!command || !keysWorkHere(command)) return undefined;
  const chords = keysOf(command);
  return chords.length ? chords.map((c) => chordAria(c)).join(" ") : undefined;
};

/** A command's key, for a tooltip, where the key works. */
export const keysHint = (id: string) => hintOf(getCommand(id));
/** The same, following the command as it's registered and unregistered, and
    its keys as they're changed. */
export const useKeysHint = (id: string) => {
  useChosenKeys();
  return hintOf(registry.useItem(id));
};

/** A command's keys for `aria-keyshortcuts`, where they work. */
export const ariaKeys = (id: string) => ariaOf(getCommand(id));
export const useAriaKeys = (id: string) => {
  useChosenKeys();
  return ariaOf(registry.useItem(id));
};
