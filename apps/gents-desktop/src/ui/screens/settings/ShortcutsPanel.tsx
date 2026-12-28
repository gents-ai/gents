import { Fragment, useRef, useState, type ReactNode } from "react";
import { Keyboard, Search, X } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@gents/ui/components/button";
import {
  FieldContent,
  FieldDescription,
  FieldLabel,
  FieldRow,
} from "@gents/ui/components/field";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupButton,
  InputGroupInput,
} from "@gents/ui/components/input-group";
import { Kbd } from "@gents/ui/components/kbd";
import { keysHere, otherWith, useCommands, type Command } from "@/commands/commands";
import { chordKeys, chordText, useChosenKeys, type Chord } from "@/commands/keys";
import { queryWords } from "@/lib/search";
import { SEARCH_FIELD } from "@/lib/textAssist";
import { isOn, preferences, usePreferences } from "@/preferences";
import { Group } from "../agent/rows";
import { COMMAND_GROUPS, fixedKeys } from "../fixedKeys";
import { Hint } from "../Hint";
import { Keycaps, KeyEditor, useKeyCapture } from "./KeyEditor";

/* what a key is called when it is typed out */
const CALLED: Record<string, string> = {
  "⌘": "cmd command",
  "⌥": "option alt",
  "⌃": "ctrl control",
  "⇧": "shift",
  "↵": "enter return",
  "↑": "up",
  "↓": "down",
  "←": "left",
  "→": "right",
};
const searchText = (chord: Chord) =>
  [chordText(chord), ...chordKeys(chord).map((key) => CALLED[key] ?? key)].join(" ");

/** Every command of the app and its keys, to find and to change. */
export function ShortcutsPanel() {
  const commands = useCommands();
  const chosen = useChosenKeys();
  const flags = usePreferences((p) => p.flags);
  const [query, setQuery] = useState("");
  const [changedOnly, setChangedOnly] = useState(false);
  /* finding by pressing a key: waiting for one, then the one pressed */
  const [waiting, setWaiting] = useState(false);
  const [pressed, setPressed] = useState<Chord | null>(null);
  const input = useRef<HTMLInputElement>(null);
  useKeyCapture(waiting, {
    stop: () => setWaiting(false),
    chord: (chord) => {
      setPressed(chord);
      setQuery("");
      setWaiting(false);
    },
  });

  const words = queryWords(query.replace(/\+/g, " "));
  const has = (text: string) => {
    const hay = text.toLowerCase();
    return words.every((word) => hay.includes(word));
  };
  const shows = (c: Command) => {
    if (c.keysText || (c.flag && !isOn(flags, c.flag))) return false;
    if (changedOnly && !(c.id in chosen)) return false;
    const keys = keysHere(c);
    return pressed
      ? keys.some((chord) => chordText(chord) === chordText(pressed))
      : has([c.title, c.group, ...keys.map(searchText)].join(" "));
  };
  const listed = COMMAND_GROUPS.map((title) => ({
    title,
    commands: commands.filter((c) => c.group === title && shows(c)),
  })).filter((group) => group.commands.length > 0);
  const fixed = fixedKeys()
    .map(({ title, rows }) => ({
      title,
      rows: rows.filter(([keys, does]) =>
        pressed
          ? keys.split(" / ").includes(chordText(pressed))
          : has(`${does} ${title} ${keys}`),
      ),
    }))
    .filter((group) => !changedOnly && group.rows.length > 0);

  const resetAll = () => {
    const before = chosen;
    preferences.setKeys({});
    toast("Shortcuts reset", {
      action: { label: "Undo", onClick: () => preferences.setKeys(before) },
    });
  };

  return (
    <>
      <div className="mb-8 flex items-center gap-2">
        <InputGroup className="flex-1">
          <InputGroupAddon>
            <Search />
          </InputGroupAddon>
          {pressed && (
            <InputGroupAddon>
              <Keycaps chord={pressed} />
              <InputGroupButton
                size="icon-xs"
                aria-label={`Stop finding ${chordText(pressed)}`}
                onClick={() => {
                  setPressed(null);
                  input.current?.focus();
                }}
              >
                <X />
              </InputGroupButton>
            </InputGroupAddon>
          )}
          <InputGroupInput
            ref={input}
            {...SEARCH_FIELD}
            value={query}
            aria-label="Search shortcuts"
            placeholder={
              waiting ? "Press the keys to find…" : pressed ? "" : "Search shortcuts"
            }
            onChange={(e) => {
              setQuery(e.target.value);
              setPressed(null);
            }}
            onKeyDown={(e) => {
              if (e.key === "Backspace" && pressed && !query) setPressed(null);
            }}
          />
        </InputGroup>
        <Hint label="Find by pressing the keys">
          <Button
            variant={waiting ? "secondary" : "ghost"}
            size="icon"
            aria-label="Find by pressing the keys"
            aria-pressed={waiting}
            onClick={(e) => {
              setPressed(null);
              setQuery("");
              setWaiting(!waiting);
              /* WebKit doesn't focus a clicked button, and leaving it ends this */
              e.currentTarget.focus();
            }}
            onBlur={() => setWaiting(false)}
          >
            <Keyboard />
          </Button>
        </Hint>
        <Button
          variant={changedOnly ? "secondary" : "ghost"}
          aria-pressed={changedOnly}
          onClick={() => setChangedOnly(!changedOnly)}
        >
          Changed
        </Button>
      </div>
      {listed.map((group, i) => (
        <Group
          key={group.title}
          title={group.title}
          action={
            changedOnly && i === 0 ? (
              <Button variant="ghost" size="sm" onClick={resetAll}>
                Reset all
              </Button>
            ) : undefined
          }
        >
          {group.commands.map((command) => (
            <CommandRow key={command.id} command={command} commands={commands} />
          ))}
        </Group>
      ))}
      {fixed.map((group) => (
        <Group key={group.title} title={group.title}>
          {group.rows.map(([keys, does]) => (
            <KeyRow key={does} label={does}>
              <Hint label="Always these keys">
                <span className="mr-9 shrink-0">
                  <Kbd>{keys}</Kbd>
                </span>
              </Hint>
            </KeyRow>
          ))}
        </Group>
      ))}
      {listed.length === 0 && fixed.length === 0 && (
        <p className="py-8 text-center text-sm text-muted-foreground">
          {pressed
            ? `Nothing uses ${chordText(pressed)}`
            : words.length
              ? `Nothing matches “${query.trim()}”`
              : "You haven’t changed any shortcuts"}
        </p>
      )}
    </>
  );
}

/* one line each, so closer together than a setting's row, its keys level with
   its name; the kit puts a control at the top beside a label block */
function KeyRow({
  label,
  note,
  children,
}: {
  label: string;
  note?: string;
  children: ReactNode;
}) {
  return (
    <FieldRow className="min-h-11 py-1.5 has-[>[data-slot=field-content]]:items-center">
      <FieldContent>
        <FieldLabel>{label}</FieldLabel>
        {note && <FieldDescription>{note}</FieldDescription>}
      </FieldContent>
      {children}
    </FieldRow>
  );
}

function CommandRow({
  command,
  commands,
}: {
  command: Command;
  commands: readonly Command[];
}) {
  const keys = keysHere(command);
  const shared = keys.flatMap((chord) => {
    const other = otherWith(command.id, chord, commands);
    return other ? [`${chordText(chord)} is also used by “${other.title}”.`] : [];
  });
  return (
    <KeyRow label={command.title} note={shared[0]}>
      <div className="flex shrink-0 items-center gap-2">
        {keys.map((chord, i) => (
          <Fragment key={chordText(chord)}>
            {i > 0 && <span className="text-xs text-muted-foreground">or</span>}
            <Keycaps chord={chord} />
          </Fragment>
        ))}
        <KeyEditor command={command} />
      </div>
    </KeyRow>
  );
}
