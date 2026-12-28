import { Fragment, useEffect, useRef, useState, type MouseEvent } from "react";
import { Pencil, X } from "lucide-react";
import { Button } from "@gents/ui/components/button";
import { Kbd, KbdGroup } from "@gents/ui/components/kbd";
import {
  Popover,
  PopoverContent,
  PopoverTitle,
  PopoverTrigger,
} from "@gents/ui/components/popover";
import {
  choosing,
  keysHere,
  otherWith,
  resetting,
  type Command,
} from "@/ui/commands/commands";
import {
  chordKeys,
  chordOf,
  chordText,
  isKept,
  isUsable,
  useChosenKeys,
  type Chord,
} from "@/ui/commands/keys";
import { useExclusivePopover } from "@/ui/hooks/useExclusivePopover";
import { preferences } from "@/ui/preferences";
import { Hint } from "@/ui/screens/Hint";
import { IS_MAC } from "@/ui/screens/shortcutKeys";

/** A chord as its keycaps. */
export function Keycaps({ chord }: { chord: Chord }) {
  return (
    <KbdGroup role="img" aria-label={chordText(chord)} className="gap-0.5">
      {chordKeys(chord).map((key) => (
        <Kbd key={key}>{key}</Kbd>
      ))}
    </KbdGroup>
  );
}

/** The chords that do one thing, with "or" between them. */
export function ChordCaps({ chords }: { chords: readonly Chord[] }) {
  return chords.map((chord, i) => (
    <Fragment key={chordText(chord)}>
      {i > 0 && <span className="text-xs text-muted-foreground">or</span>}
      <Keycaps chord={chord} />
    </Fragment>
  ));
}

/* a chord as it is written, key by key: ⇧⌘G, ⌃Tab, Shift+F3 */
const writtenKeys = (chord: string) => {
  const held = /^[⌃⌥⇧⌘]+/.exec(chord)?.[0] ?? "";
  return held ? [...held, chord.slice(held.length)] : chord.split("+");
};

/** Keys that are only written down, as keycaps: "⌘G / ⇧⌘G" is a pair that
    does two things, so the stroke stays. */
export function WrittenKeycaps({ keys }: { keys: string }) {
  return keys.split(" / ").map((chord, i) => (
    <Fragment key={chord}>
      {i > 0 && <span className="text-xs text-muted-foreground">/</span>}
      <KbdGroup role="img" aria-label={chord} className="gap-0.5">
        {writtenKeys(chord).map((key) => (
          <Kbd key={key}>{key}</Kbd>
        ))}
      </KbdGroup>
    </Fragment>
  ));
}

/** Takes every key while `on`, before the page, the commands and an open
    popover's Esc see it. Esc on its own stops it. */
export function useKeyCapture(
  on: boolean,
  then: { chord: (chord: Chord, e: KeyboardEvent) => void; stop: () => void },
) {
  const latest = useRef(then);
  latest.current = then;
  useEffect(() => {
    if (!on) return;
    const onKey = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopImmediatePropagation();
      if (e.isComposing || e.repeat) return;
      const bare = !e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey;
      if (bare && e.key === "Escape") return latest.current.stop();
      const chord = chordOf(e);
      if (chord) latest.current.chord(chord, e);
    };
    window.addEventListener("keydown", onKey, { capture: true });
    return () => window.removeEventListener("keydown", onKey, { capture: true });
  }, [on]);
}

/* why a key can't be a command's, or null when it can */
function refusal(chord: Chord, e: KeyboardEvent): string | null {
  if (!isUsable(chord) || (!IS_MAC && e.metaKey) || e.getModifierState("AltGraph"))
    return IS_MAC
      ? "Hold ⌘ with another key, or press a function key."
      : "Hold Ctrl or Alt with another key, or press a function key.";
  return isKept(chord) ? `${chordText(chord)} already does something else.` : null;
}

const without = (keys: readonly Chord[], at: number) => keys.filter((_, i) => i !== at);
/* keep the recorder focused through mousedown so its blur doesn't collapse
   the status or extra row and shift the button away before click */
const keepRecorder = (event: MouseEvent) => event.preventDefault();

/** The pencil beside a command's keys: change one, add another, take one away,
    or go back to the ones it came with. */
export function KeyEditor({ command }: { command: Command }) {
  const popover = useExclusivePopover();
  const keys = keysHere(command);
  const changed = command.id in useChosenKeys();
  /* which of the keys is being pressed anew; one past the last adds one */
  const [recording, setRecording] = useState<number | null>(null);
  const [refused, setRefused] = useState<string | null>(null);
  const [clash, setClash] = useState<{
    keys: readonly Chord[];
    chord: Chord;
    title: string;
  } | null>(null);
  const recorder = useRef<HTMLButtonElement>(null);
  const add = useRef<HTMLButtonElement>(null);

  const record = (at: number) => {
    setRefused(null);
    setClash(null);
    setRecording(at);
  };
  const choose = (next: readonly Chord[]) => {
    preferences.setKeys(choosing(command.id, next));
    setClash(null);
  };
  const stop = () => {
    setRecording(null);
    /* the field leaves with it, and focus must not */
    add.current?.focus();
  };
  useEffect(() => {
    if (recording !== null) recorder.current?.focus();
  }, [recording]);
  useKeyCapture(popover.open && recording !== null, {
    stop,
    chord: (chord, e) => {
      if (recording === null) return;
      const why = refusal(chord, e);
      setRefused(why);
      if (why) return;
      const others = without(keys, recording);
      const next = others.some((k) => chordText(k) === chordText(chord))
        ? others
        : [...others.slice(0, recording), chord, ...others.slice(recording)];
      const other = otherWith(command.id, chord);
      if (other) setClash({ keys: next, chord, title: other.title });
      else choose(next);
      stop();
    },
  });

  const field = (
    <button
      ref={recorder}
      type="button"
      aria-label={`Press the keys for ${command.title}`}
      onBlur={() => setRecording(null)}
      className="flex h-8 w-full items-center rounded-lg px-2 text-sm text-muted-foreground ring-1 ring-ring outline-none"
    >
      Press the keys…
    </button>
  );
  return (
    <Popover
      open={popover.open}
      onOpenChange={(open) => {
        /* one key or none is changed by pressing the new one at once */
        if (open) record(0);
        if (open && keys.length > 1) setRecording(null);
        popover.onOpenChange(open);
      }}
      onOpenChangeComplete={popover.onOpenChangeComplete}
    >
      <PopoverTrigger
        render={
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={`Change the keys for ${command.title}`}
          />
        }
      >
        <Pencil />
      </PopoverTrigger>
      <PopoverContent
        ref={popover.popupRef}
        initialFocus={keys.length > 1 ? undefined : recorder}
        align="end"
        className="w-72 gap-2 p-3"
      >
        <PopoverTitle className="px-2 text-sm">{command.title}</PopoverTitle>
        <ul className="grid gap-1">
          {keys.map((chord, i) => (
            <li key={chordText(chord)} className="flex items-center gap-1">
              {recording === i ? (
                field
              ) : (
                <>
                  <button
                    type="button"
                    aria-label={`Change ${chordText(chord)}`}
                    onMouseDown={keepRecorder}
                    onClick={() => record(i)}
                    className="flex h-8 flex-1 cursor-pointer items-center rounded-lg px-2 outline-none hover:bg-accent focus-visible:bg-accent"
                  >
                    <Keycaps chord={chord} />
                  </button>
                  <Hint label="Remove">
                    <Button
                      variant="ghost"
                      size="icon-sm"
                      aria-label={`Remove ${chordText(chord)}`}
                      onMouseDown={keepRecorder}
                      onClick={() => {
                        choose(without(keys, i));
                        stop();
                      }}
                    >
                      <X />
                    </Button>
                  </Hint>
                </>
              )}
            </li>
          ))}
          {recording === keys.length && <li>{field}</li>}
        </ul>
        {(recording !== null || clash) && (
          <div role="status" className="px-2 text-xs text-muted-foreground">
            {clash ? (
              <>
                {chordText(clash.chord)} is used by “{clash.title}”.
                <span className="mt-2 flex gap-1">
                  <Button
                    variant="outline"
                    size="xs"
                    onClick={() => choose(clash.keys)}
                  >
                    Use it here
                  </Button>
                  <Button variant="ghost" size="xs" onClick={() => setClash(null)}>
                    Cancel
                  </Button>
                </span>
              </>
            ) : (
              (refused ?? "Esc to cancel")
            )}
          </div>
        )}
        <div className="flex gap-1">
          <Button
            ref={add}
            variant="ghost"
            size="sm"
            onMouseDown={keepRecorder}
            onClick={() => record(keys.length)}
          >
            {keys.length ? "Add another" : "Add keys"}
          </Button>
          {changed && (
            <Button
              variant="ghost"
              size="sm"
              className="ml-auto"
              onMouseDown={keepRecorder}
              onClick={() => {
                setClash(null);
                preferences.setKeys(resetting(command.id));
                stop();
              }}
            >
              Reset
            </Button>
          )}
        </div>
      </PopoverContent>
    </Popover>
  );
}
