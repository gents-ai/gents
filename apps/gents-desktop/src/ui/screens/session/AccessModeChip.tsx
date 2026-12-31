/* What an agent may do in a chat's folder without asking. A chat chooses its
   own mode once its first message started it, and until then follows the
   folder's default, as with an attached editor. Only a node this desktop
   hosts can be read or set here. */
import {
  Hand,
  Settings,
  Shield,
  ShieldAlert,
  ShieldCheck,
  ShieldOff,
} from "lucide-react";
import { type ReactNode, useId, useMemo, useRef, useState } from "react";
import type { AccessMode } from "@source-inc/gents-desktop-client";
import { Button } from "@gents/ui/components/button";
import { Popover, PopoverContent, PopoverTrigger } from "@gents/ui/components/popover";
import { ToggleGroup, ToggleGroupItem } from "@gents/ui/components/toggle-group";
import { cn } from "@gents/ui/lib/utils";
import type { NodeView } from "@/hooks/fleetStore";
import { canPickDirectory } from "@/lib/nativeShell";
import { useApp } from "@/ui/app/AppContext";
import { useAccessMode } from "@/ui/hooks/useAccessMode";
import { useChatFolder, useHomeDid } from "@/ui/hooks/useClient";
import { useExclusivePopover } from "@/ui/hooks/useExclusivePopover";
import { useHomeFolder } from "@/ui/hooks/useHomeFolder";
import { isLocalNode } from "@/ui/lib/firstRun";
import { href } from "@/ui/lib/router";
import { shortPath } from "@/ui/lib/paths";
import { Hint } from "@/ui/screens/Hint";
import {
  ACCESS_MODES,
  AFTER_FIRST_MESSAGE,
  type AccessChip,
  FULL_ACCESS_WARNING,
  type LocalAccess,
  NOT_SET,
  accessChip,
  accessNote,
  awaitsFirstMessage,
  canChooseAccess,
  rememberedLine,
  sameEntry,
} from "./accessMode";
import { CHIP } from "./ModelChip";

const ICONS = {
  ask: Hand,
  autoReview: ShieldCheck,
  fullAccess: ShieldOff,
} as const;

const TEXT_BUTTON =
  "cursor-pointer rounded-sm underline decoration-border underline-offset-4 outline-none hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/30 disabled:pointer-events-none disabled:opacity-50";

/** The access mode of the selected chat's folder, for the agent its
    messages go to. */
export function SelectedAccessMode({
  deployment,
  agentDid,
}: {
  deployment: NodeView | null;
  agentDid: string | null;
}) {
  const sessionId = useApp().stores.selection.use.sessionId();
  const folder = useChatFolder();
  const home = useHomeFolder();
  const homeDid = useHomeDid();
  /* a folder is picked only where the folder chip is drawn */
  if (!canPickDirectory() || !deployment || !agentDid) return null;
  return (
    <AccessModeChip
      nodeDid={deployment.nodeDid}
      agentDid={agentDid}
      folder={folder}
      sessionId={sessionId}
      local={isLocalNode(deployment, homeDid)}
      home={home}
    />
  );
}

export function AccessModeChip({
  nodeDid,
  agentDid,
  folder,
  sessionId,
  local = true,
  home = null,
}: {
  nodeDid: string;
  agentDid: string;
  /** whether the node is this computer's, as the app lists it */
  local?: boolean;
  /** the chat's working folder; a mode attaches to nothing without one */
  folder: string | null;
  /** the chat, once its first message started it */
  sessionId: string | null;
  home?: string | null;
}) {
  const target = useMemo(
    () => (folder ? { nodeDid, agentDid, folder, sessionId } : null),
    [nodeDid, agentDid, folder, sessionId],
  );
  const access = useAccessMode(target);
  const chip = accessChip(folder, access.read, local);
  if (!chip) return null;
  const read = access.read;
  /* a read that did not answer says nothing about the mode: the chip says
     so and reads again when pressed, rather than showing one it guessed */
  if (chip.kind === "failed")
    return <FailedChip hint={chip.hint} retry={access.refresh} />;
  if (
    chip.kind === "disabled" ||
    !folder ||
    !read ||
    "failed" in read ||
    read.kind !== "local"
  ) {
    return <DisabledChip hint={chip.kind === "disabled" ? chip.hint : ""} />;
  }
  return (
    <AccessPopover
      /* a popover, and a choice pending in it, belong to one chat */
      key={`${nodeDid}\n${agentDid}\n${folder}\n${sessionId ?? ""}`}
      chip={chip}
      read={read}
      nodeDid={nodeDid}
      folder={folder}
      home={home}
      access={access}
    />
  );
}

function DisabledChip({ hint }: { hint: string }) {
  return (
    <Hint label={hint}>
      <Button
        variant="ghost"
        size="sm"
        data-testid="composer-access"
        aria-disabled="true"
        aria-label={`Permissions. ${hint}`}
        className={cn(
          CHIP,
          "cursor-default opacity-60 hover:bg-transparent hover:text-muted-foreground",
        )}
      >
        <Shield className="size-3.5 shrink-0" />
        Permissions
      </Button>
    </Hint>
  );
}

function FailedChip({ hint, retry }: { hint: string; retry: () => unknown }) {
  return (
    <Hint label={`${hint} Click to retry.`}>
      <Button
        variant="ghost"
        size="sm"
        data-testid="composer-access"
        aria-label={`Permissions. ${hint}. Retry`}
        className={cn(CHIP, "opacity-60")}
        onClick={() => void retry()}
      >
        <ShieldAlert className="size-3.5 shrink-0" />
        Permissions
      </Button>
    </Hint>
  );
}

function AccessPopover({
  chip,
  read,
  nodeDid,
  folder,
  home,
  access,
}: {
  chip: Extract<AccessChip, { kind: "mode" }>;
  read: LocalAccess;
  nodeDid: string;
  folder: string;
  home: string | null;
  access: ReturnType<typeof useAccessMode>;
}) {
  /* the read Full access was picked on, until it is confirmed or dropped.
     It stands only while that read is the one shown: when another replaces
     it, the choice was made on something that no longer holds. */
  const [picked, setPicked] = useState<LocalAccess | null>(null);
  const confirming = picked && sameEntry(picked, read) ? picked : null;
  const describedBy = useId();
  const waits = useId();
  const describedByAll = awaitsFirstMessage(read)
    ? `${describedBy} ${waits}`
    : describedBy;
  /* the segment under the pointer or holding focus, described without
     being chosen */
  const [previewed, setPreviewed] = useState<AccessMode | null>(null);
  const popover = useExclusivePopover(() => setPicked(null));
  /* opening lands on the chosen segment, so the first thing described is
     the mode in force; with no segment to land on, on the heading */
  const group = useRef<HTMLDivElement>(null);
  const heading = useRef<HTMLParagraphElement>(null);

  const canChoose = canChooseAccess(read);
  const note = accessNote(read);
  /* a mode the chat only follows is shown, but not as its own */
  const own = canChoose && !read.inherited;
  const selected = confirming ? "fullAccess" : read.mode;
  const panel = confirming ? "confirm" : (previewed ?? read.mode ?? "notSet");
  const Icon = chip.mode ? ICONS[chip.mode] : Shield;

  const commit = async (mode: AccessMode, based: LocalAccess) => {
    setPicked(null);
    if (await access.save(based, mode)) popover.onOpenChange(false);
  };
  const pick = (mode: AccessMode) => {
    if (!canChoose || access.busy) return;
    /* a standing choice to stop asking takes a second step; a tighter one
       does not. Picking the mode a chat follows makes it the chat's own. */
    if (mode === read.mode && own) setPicked(null);
    else if (mode === "fullAccess") setPicked(read);
    else void commit(mode, read);
  };

  return (
    <Popover
      open={popover.open}
      onOpenChange={(next) => {
        popover.onOpenChange(next);
        setPreviewed(null);
        /* nothing reports a change made elsewhere, so each opening reads */
        if (next) void access.refresh();
      }}
      onOpenChangeComplete={popover.onOpenChangeComplete}
    >
      <PopoverTrigger
        render={
          <Button
            variant="ghost"
            size="sm"
            className={cn(CHIP, !canChoose && "opacity-60")}
          />
        }
        data-testid="composer-access"
        aria-label={`Permissions: ${chip.mode ? chip.name : NOT_SET.name}`}
        title={shortPath(folder, { home, max: 60 })}
      >
        <Icon className="size-3.5 shrink-0" />
        <span className="truncate">{chip.mode ? chip.name : "Permissions"}</span>
      </PopoverTrigger>
      <PopoverContent
        ref={popover.popupRef}
        role={popover.open ? "dialog" : "presentation"}
        aria-label={popover.open ? "Permissions" : undefined}
        aria-describedby={popover.open ? describedByAll : undefined}
        aria-hidden={popover.open ? undefined : true}
        initialFocus={() =>
          group.current?.querySelector<HTMLElement>(
            '[aria-pressed="true"]:not(:disabled)',
          ) ?? heading.current
        }
        align="start"
        side="top"
        className="w-75 gap-2 text-xs"
      >
        <div className="flex h-4 items-center justify-between text-muted-foreground">
          <p ref={heading} tabIndex={-1} className="outline-none">
            Permissions
          </p>
          <Hint label="Runtime settings">
            <a
              href={href({ name: "agent", nodeDid, section: "agent" })}
              aria-label="Runtime settings"
              className="-m-1 rounded-sm p-1 outline-none hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/30"
            >
              <Settings className="size-3.5" />
            </a>
          </Hint>
        </div>
        <ToggleGroup
          ref={group}
          aria-label="Permission mode"
          value={selected ? [selected] : []}
          onValueChange={(next) => {
            const mode = ACCESS_MODES.find((known) => known.mode === next[0])?.mode;
            if (mode) pick(mode);
            /* a pressed segment pressed again names no mode. On Full access
               awaiting its second step that is a change of mind; on the
               mode a chat follows it makes that mode the chat's own. */
            else if (confirming) setPicked(null);
            else if (!own && read.mode) pick(read.mode);
          }}
          className="w-full gap-0.5 rounded-xl bg-muted/60 p-0.5"
        >
          {ACCESS_MODES.map(({ mode, name }) => {
            const ModeIcon = ICONS[mode];
            return (
              <ToggleGroupItem
                key={mode}
                value={mode}
                aria-label={name}
                disabled={!canChoose || access.busy}
                onMouseEnter={() => setPreviewed(mode)}
                onMouseLeave={() => setPreviewed(null)}
                onFocus={(event) => {
                  /* focus the keys moved, not the focus a click leaves behind */
                  if (event.currentTarget.matches(":focus-visible")) setPreviewed(mode);
                }}
                onBlur={() => setPreviewed(null)}
                className={cn(
                  "h-7 flex-1 rounded-lg text-muted-foreground hover:bg-transparent hover:text-foreground aria-pressed:bg-background aria-pressed:text-foreground aria-pressed:shadow-sm",
                  !own &&
                    !confirming &&
                    "aria-pressed:bg-background/50 aria-pressed:text-muted-foreground aria-pressed:shadow-none",
                )}
              >
                <ModeIcon className="size-4" />
              </ToggleGroupItem>
            );
          })}
        </ToggleGroup>
        {/* every panel drawn in one cell and only one shown, so the popover
            keeps one height whichever is described */}
        <div className="grid">
          {ACCESS_MODES.map(({ mode, name, explains }) => (
            <Described
              key={mode}
              id={panel === mode ? describedBy : undefined}
              active={panel === mode}
              name={name}
              note={mode === read.mode ? note : null}
              explains={explains}
            />
          ))}
          <Described
            id={panel === "notSet" ? describedBy : undefined}
            active={panel === "notSet"}
            name={NOT_SET.name}
            note={read.mode ? null : note}
            explains={NOT_SET.explains}
          />
          {/* the warning and its two buttons take the room of a name and
              its line */}
          <Described
            id={panel === "confirm" ? describedBy : undefined}
            active={panel === "confirm"}
          >
            <p className="text-warning">{FULL_ACCESS_WARNING}</p>
            <div className="flex gap-1.5">
              <Button
                size="xs"
                className="h-5"
                disabled={access.busy}
                onClick={() => confirming && void commit("fullAccess", confirming)}
              >
                Use Full access
              </Button>
              <Button
                size="xs"
                variant="ghost"
                className="h-5"
                onClick={() => setPicked(null)}
              >
                Cancel
              </Button>
            </div>
          </Described>
        </div>
        {awaitsFirstMessage(read) && (
          <p id={waits} className="text-muted-foreground">
            {AFTER_FIRST_MESSAGE}
          </p>
        )}
        {access.refusal && (
          <p role="alert" className="text-destructive">
            {access.refusal}
          </p>
        )}
        {read.support.rememberedCommands && read.rememberedCommands > 0 && (
          <p className="text-muted-foreground">
            {rememberedLine(read.rememberedCommands)} ·{" "}
            <button
              type="button"
              className={TEXT_BUTTON}
              disabled={!own || access.busy}
              onClick={() => void access.forgetCommands(read)}
            >
              Forget all
            </button>
          </p>
        )}
      </PopoverContent>
    </Popover>
  );
}

/** One of the panels under the segments: a name and one line, or whatever
    stands in for them. A hidden one keeps its place in the layout but is
    out of reach of the pointer, the keys and a reader. */
function Described({
  id,
  active,
  name,
  note,
  explains,
  children,
}: {
  /** set on the one shown, which describes the popover */
  id: string | undefined;
  active: boolean;
  name?: string;
  note?: ReturnType<typeof accessNote>;
  explains?: string;
  children?: ReactNode;
}) {
  return (
    <div
      id={id}
      aria-hidden={active ? undefined : true}
      className={cn(
        "flex min-w-0 flex-col gap-0.5 [grid-area:1/1]",
        !active && "invisible",
      )}
    >
      {name && (
        <p className="truncate text-muted-foreground">
          <span className="text-[13px] font-medium text-foreground">{name}</span>
          {note && "beside" in note && ` · ${note.beside}`}
        </p>
      )}
      {explains && (
        <p className="truncate text-muted-foreground">
          {note && "instead" in note ? note.instead : explains}
        </p>
      )}
      {children}
    </div>
  );
}
