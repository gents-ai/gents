import { createContext, useContext, useEffect, useMemo, useRef, useState } from "react";
import { ChevronDown } from "lucide-react";
import type { RenderedToolCallView } from "@source-inc/gents-desktop-client";
import { Button } from "@gents/ui/components/button";
import { cn } from "@gents/ui/lib/utils";
import { ToolStep, ToolSteps } from "@gents/ui/conversation";
import { messagePlaces, useOpeningAmong } from "@/ui/app/messagePlaces";
import {
  holdRow,
  scrollViewport,
  useFollowNewest,
  useScrollEdges,
} from "@/ui/lib/scroll";
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@gents/ui/components/collapsible";

import { BackgroundToolButton } from "./BackgroundToolButton";
import { JobProgressCell } from "./JobProgressCell";
import { isTerminalJob } from "./jobParts";
import { ToolIcon } from "./tool-icon";
import { ScrollArea } from "@gents/ui/components/scroll-area";
import { Spinner } from "@gents/ui/components/spinner";
import { AgentMark } from "./parts";
import { Markdown } from "./Markdown";
import { FiledQuestion, filedQuestion } from "./FiledQuestion";
import { ToolBody } from "./tool-views";
import {
  isWorkerStep,
  gatherWorkers,
  workerStory,
  type GatheredWorker,
} from "./worker-gathering";
import { WorkerStep } from "./WorkerStep";
import { type Workers } from "./workers";
import { diffTally, stepStatus, toolSummary } from "./tool-summary";
import {
  groupFailures,
  groupLabel,
  groupTools,
  isShortThought,
  liveGroup,
  thoughtWords,
  type GroupMember,
  type TranscriptEntry,
} from "./transcript-groups";
import { useSelectedNode } from "@/ui/hooks/useClient";
import { useNow } from "@/ui/lib/clock";
import { duration } from "@/ui/lib/duration";
import { groupTook, runningSince } from "@/ui/lib/turnWorked";
import { Hint } from "./Hint";
import { useTimeFormat } from "@/ui/lib/times";

function Step({
  tool,
  workers,
  note,
  shown = false,
}: {
  tool: RenderedToolCallView;
  workers: Workers;
  note?: string | null;
  /* just opened from elsewhere, such as the Background pane */
  shown?: boolean;
}) {
  useTimeFormat();
  if (isWorkerStep(tool) && tool.reconstruction.state === "ready")
    return <WorkerStep tool={tool} workers={workers} />;
  const job = !!(tool.jobProgress || tool.jobState);

  if (job && !isTerminalJob(tool.jobState))
    return (
      <div
        data-step-key={tool.itemKey}
        data-testid="job-step"
        className={cn("-mx-2 rounded-lg px-2 py-1", shown && "bg-accent duration-500")}
      >
        <JobProgressCell tool={tool} />
      </div>
    );
  const summary =
    tool.reconstruction.state === "ready"
      ? job && tool.jobProgress?.title
        ? { kind: "", primary: tool.jobProgress.title, secondary: null }
        : toolSummary(tool)
      : { kind: "", primary: tool.toolName, secondary: null };
  const open = tool.statusKind !== "running" || !!tool.partialOutputTail?.trim();
  const p = tool.presentation;
  const tally =
    tool.reconstruction.state === "ready" && p.kind === "fileEdit"
      ? diffTally(p.diff)
      : null;
  const status = stepStatus(tool);
  const asked = filedQuestion(tool);
  const outcome =
    status === "failed" || status === "stopped" ? summary.secondary : null;
  return (
    <ToolStep
      label={`${summary.kind} ${summary.primary}`.trim()}
      copyText={
        p.kind === "command" && tool.reconstruction.state === "ready" && !tool.denial
          ? p.command
          : undefined
      }
      icon={<ToolIcon tool={tool} />}
      meta={
        <span className="inline-flex items-center gap-1.5">
          {tally ?? outcome ?? undefined}
          <Elapsed since={runningSince(tool)} />
          <BackgroundToolButton tool={tool} />
        </span>
      }
      status={status}
      stepKey={tool.itemKey}
      className={cn(shown && "bg-accent duration-500 data-open:bg-accent")}
    >
      {open || note ? (
        <>
          {note && <p className="pb-2 text-xs text-muted-foreground">{note}</p>}
          {open ? (
            /* find counts a step's output on its own */
            <div data-find-part={`step:${tool.itemKey}`} className="contents">
              {asked ? (
                <FiledQuestion itemId={asked.itemId} question={asked.question} />
              ) : (
                <ToolBody tool={tool} />
              )}
            </div>
          ) : null}
        </>
      ) : undefined}
    </ToolStep>
  );
}

type ReasoningState = { open: boolean; all: boolean };
/* what the reader opened in a transcript, kept by row: a row the list stops
   drawing comes back as the reader left it */
type GroupState = {
  folded: Record<string, boolean>;
  openStep: Record<string, string | null>;
  reasoning: Record<string, ReasoningState>;
  /** groups first drawn while they still worked */
  seenLive: Record<string, boolean>;
  markSeenLive: (groupKey: string) => void;
  setFolded: (groupKey: string, folded: boolean) => void;
  setOpenStep: (groupKey: string, stepKey: string | null) => void;
  setReasoning: (key: string, state: ReasoningState) => void;
};
export const GroupStateContext = createContext<GroupState | null>(null);

export function useGroupState(sessionKey: string | null): GroupState {
  const [folded, setFoldedMap] = useState<Record<string, boolean>>({});
  const [openStep, setOpenStepMap] = useState<Record<string, string | null>>({});
  const [reasoning, setReasoningMap] = useState<Record<string, ReasoningState>>({});
  const [seenLive, setSeenLiveMap] = useState<Record<string, boolean>>({});
  const [session, setSession] = useState(sessionKey);
  if (session !== sessionKey) {
    setSession(sessionKey);
    setSeenLiveMap({});
    setFoldedMap({});
    setOpenStepMap({});
    setReasoningMap({});
  }
  return useMemo(
    () => ({
      folded,
      openStep,
      reasoning,
      seenLive,
      markSeenLive: (key) =>
        setSeenLiveMap((m) => (m[key] ? m : { ...m, [key]: true })),
      setFolded: (key, value) => setFoldedMap((m) => ({ ...m, [key]: value })),
      setOpenStep: (key, value) => setOpenStepMap((m) => ({ ...m, [key]: value })),
      setReasoning: (key, value) => setReasoningMap((m) => ({ ...m, [key]: value })),
    }),
    [folded, openStep, reasoning, seenLive],
  );
}

function WorkerRunStep({
  tools,
  workers,
}: {
  tools: RenderedToolCallView[];
  workers: Workers;
}) {
  const deployment = useSelectedNode();
  const first = tools[0]!;
  const p = first.presentation;
  const reached = workers.byToolCall(first);
  const name =
    reached?.summary?.title ?? (p.kind === "agent" ? p.name : null) ?? "a session";
  const statuses = new Set(tools.map(stepStatus));
  const status =
    (["running", "failed", "stopped", "pending"] as const).find((status) =>
      statuses.has(status),
    ) ?? "done";
  const agentDid = reached?.summary?.agentDid ?? null;
  return (
    <ToolStep
      label={name}
      icon={
        agentDid ? (
          <AgentMark
            agentDid={agentDid}
            deployment={deployment}
            className="size-4 text-[8px]"
          />
        ) : (
          <ToolIcon tool={first} />
        )
      }
      detail={workerStory(tools)}
      status={status}
    >
      <ToolSteps className="-mx-2">
        {tools.map((tool) => (
          <WorkerStep key={tool.itemKey} tool={tool} workers={workers} />
        ))}
      </ToolSteps>
    </ToolStep>
  );
}

type PlacedMember = GroupMember | ({ kind: "worker" } & GatheredWorker);

function placeWorkers(members: GroupMember[]): PlacedMember[] {
  const gathered = gatherWorkers(groupTools(members));
  const placed = new Set<string>();
  const out: PlacedMember[] = [];
  for (const m of members) {
    const worker = m.kind === "tool" ? gathered.get(m.key) : undefined;
    if (!worker) {
      out.push(m);
      continue;
    }
    if (placed.has(worker.key)) continue;
    placed.add(worker.key);
    out.push({ kind: "worker", ...worker });
  }
  return out;
}

const SHOWN_MS = 1600;

export function ActivityGroup({
  entry,
  workers,
  running = true,
}: {
  entry: Extract<TranscriptEntry, { kind: "group" }>;
  workers: Workers;
  /** whether its turn still runs: a turn that ended on this group leaves
      it unsettled, yet nothing in it is live any more */
  running?: boolean;
}) {
  const state = useContext(GroupStateContext)!;
  const single = entry.members.length === 1 && entry.members[0]!.kind === "tool";
  const chosen = state.folded[entry.key];
  const failed = groupFailures(entry.members) > 0;
  const firstFailed = entry.members.find(
    (member) => member.kind === "tool" && stepStatus(member.tool) === "failed",
  );
  const chosenStep = state.openStep[entry.key];
  const seenLive = state.seenLive[entry.key] === true;
  useEffect(() => {
    if (running && !entry.settled && state.seenLive[entry.key] === undefined)
      state.markSeenLive(entry.key);
  }, [running, entry.settled, entry.key, state]);
  const liveNow = running && !entry.settled;
  const openStep =
    chosenStep === undefined
      ? seenLive || liveNow
        ? null
        : (firstFailed?.key ?? null)
      : chosenStep;
  const folded = !single && (chosen ?? (!openStep && (seenLive || liveNow || !failed)));

  const active = liveNow ? liveGroup(entry.members) : null;
  const live = active?.label;
  const since = active ? runningSince(active.tool) : null;
  const took = live ? null : groupTook(groupTools(entry.members));
  const [animated, setAnimated] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const header = useRef<HTMLButtonElement>(null);

  const box = useRef<HTMLDivElement>(null);
  const capped = !single;
  const more = useScrollEdges(box);

  /* a step opened from elsewhere opens its group and shows it */
  const opening = useOpeningAmong(entry.members.map((m) => m.key));
  const [shown, setShown] = useState<string | null>(null);
  useEffect(() => {
    if (!opening) return;
    state.setFolded(entry.key, false);
    state.setOpenStep(entry.key, opening);
    messagePlaces.opened(opening);
    setShown(opening);
  }, [opening, state, entry.key]);
  useEffect(() => {
    if (!shown) return;
    const viewport = scrollViewport(box.current);
    const step = [...(box.current?.querySelectorAll("[data-step-key]") ?? [])].find(
      (el) => el.getAttribute("data-step-key") === shown,
    );
    /* the step's body opens over a few frames; its top is held in view
       until it has */
    let frame = 0;
    const until = performance.now() + 420;
    const hold = () => {
      if (!viewport || !step) return;
      viewport.scrollTop +=
        step.getBoundingClientRect().top - viewport.getBoundingClientRect().top;
      if (performance.now() < until) frame = requestAnimationFrame(hold);
    };
    hold();
    const done = setTimeout(() => setShown(null), SHOWN_MS);
    return () => {
      cancelAnimationFrame(frame);
      clearTimeout(done);
    };
  }, [shown]);
  useFollowNewest(box, {
    rows: entry.members.length,
    paused: openStep !== null,
    enabled: capped,
  });

  return (
    <div ref={root} data-anchor-key={entry.key}>
      {!single && (
        <button
          ref={header}
          type="button"
          onClick={() => {
            const stuckBy =
              header.current && root.current
                ? header.current.getBoundingClientRect().top -
                  root.current.getBoundingClientRect().top
                : 0;
            holdRow(root.current, stuckBy);
            /* folded from a stuck header, the view moves in the same frame:
               the body would slide from a place it was never drawn at */
            setAnimated(stuckBy < 1);
            state.setFolded(entry.key, !folded);
          }}
          aria-expanded={!folded}
          aria-busy={live ? true : undefined}
          data-failed={failed || undefined}
          className={cn(
            /* stuck under the transcript's top fade, where there is one; the
               band above it is filled, so no step passes over the header */
            "sticky top-[var(--transcript-fade,0px)] z-10 flex w-full cursor-pointer items-center gap-3 bg-background px-2 py-1 text-left text-sm hover:text-foreground",
            "before:absolute before:inset-x-0 before:bottom-full before:h-[var(--transcript-fade,0px)] before:bg-background",
            live ? "font-medium text-foreground" : "text-muted-foreground",
          )}
        >
          <span className="grid size-4 shrink-0 place-items-center">
            <ChevronDown
              className={cn(
                "size-3.5 transition-transform duration-150 motion-reduce:transition-none",
                folded && "-rotate-90",
              )}
            />
          </span>
          <span className="flex min-w-0 items-center gap-1.5">
            {/* the kit's spinner stops only when the system asks for less
                motion, so it is hidden only then, not as it still moves */}
            {live && (
              <Spinner className="size-3.5 shrink-0 [@media(prefers-reduced-motion:reduce)]:hidden" />
            )}
            {took === null ? (
              <span className="min-w-0 truncate">
                {live ?? groupLabel(entry.members)}
              </span>
            ) : (
              <Hint label={`Took ${duration(took)}`}>
                <span className="min-w-0 truncate">{groupLabel(entry.members)}</span>
              </Hint>
            )}
            <Elapsed since={since} />
          </span>
        </button>
      )}
      <div
        inert={folded || undefined}
        className={cn(
          "grid ease-out motion-reduce:transition-none",
          animated && "transition-[grid-template-rows] duration-200",
          folded ? "grid-rows-[0fr]" : "grid-rows-[1fr]",
        )}
      >
        {/* its own stacking context, so a control inside a step passes
            under the stuck header, not over it */}
        <div ref={box} className="relative isolate min-h-0 overflow-hidden">
          <ScrollArea
            className={cn(
              capped && "max-h-80",
              "[&>[data-slot=scroll-area-viewport]]:max-h-[inherit]",
            )}
          >
            <ToolSteps
              openId={openStep}
              onOpenIdChange={(id) => {
                if (chosen === undefined) state.setFolded(entry.key, false);
                state.setOpenStep(entry.key, id);
              }}
            >
              {placeWorkers(entry.members).map((m) =>
                m.kind === "tool" ? (
                  <Step
                    key={m.key}
                    tool={m.tool}
                    workers={workers}
                    shown={m.key === shown}
                  />
                ) : m.kind === "worker" ? (
                  <WorkerRunStep key={m.key} tools={m.tools} workers={workers} />
                ) : (
                  <div key={m.key} className="py-1">
                    <Reasoning text={m.text} stateKey={m.key} />
                  </div>
                ),
              )}
            </ToolSteps>
          </ScrollArea>
          <div
            aria-hidden
            className={cn(
              "pointer-events-none absolute inset-x-0 top-0 h-6 bg-linear-to-b/srgb from-background to-transparent transition-opacity duration-200",
              capped && more.above ? "opacity-100" : "opacity-0",
            )}
          />
          <div
            aria-hidden
            className={cn(
              "pointer-events-none absolute inset-x-0 bottom-0 h-8 bg-linear-to-t/srgb from-background to-transparent transition-opacity duration-200",
              capped && more.below ? "opacity-100" : "opacity-0",
            )}
          />
        </div>
      </div>
    </div>
  );
}

/* how long a running call has run, counting up each second */
function Elapsed({ since }: { since: number | null }) {
  const now = useNow(since !== null);
  if (since === null || now - since < 1000) return null;
  return (
    <span className="shrink-0 text-muted-foreground tabular-nums">
      {duration(now - since)}
    </span>
  );
}

export function Reasoning({
  text,
  stateKey,
  complete = true,
}: {
  text: string;
  stateKey?: string;
  /** false while the thought is still arriving: every thought is short for
      its first words, so it keeps its toggle until it is whole */
  complete?: boolean;
}) {
  if (complete && isShortThought(text))
    return (
      <div
        data-find-part={stateKey ? `reasoning:${stateKey}` : undefined}
        className="mb-5 text-xs text-muted-foreground"
      >
        <Markdown>{text}</Markdown>
      </div>
    );
  return <LongReasoning text={text} stateKey={stateKey} />;
}

function LongReasoning({ text, stateKey }: { text: string; stateKey?: string }) {
  const group = useContext(GroupStateContext);
  const [local, setLocal] = useState<ReasoningState>({ open: false, all: false });
  const kept = group && stateKey ? group.reasoning[stateKey] : undefined;
  const { open, all } = kept ?? local;
  const update = (next: Partial<ReasoningState>) => {
    const state = { open, all, ...next };
    if (group && stateKey) group.setReasoning(stateKey, state);
    else setLocal(state);
  };
  const setOpen = (value: boolean) => update({ open: value });
  const setAll = (value: boolean) => update({ all: value });
  const [clipped, setClipped] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const body = useRef<HTMLDivElement>(null);
  const words = thoughtWords(text);
  useEffect(() => {
    const el = body.current;
    if (!open || !el) return;
    const measure = () => setClipped(el.scrollHeight > el.clientHeight + 1);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [open, all, text]);
  const fold = (next: () => void) => {
    holdRow(root.current);
    next();
  };
  return (
    <Collapsible
      ref={root}
      open={open}
      onOpenChange={(next) => (next ? setOpen(true) : fold(() => setOpen(false)))}
      className="mb-5"
    >
      <CollapsibleTrigger className="-mx-2 -my-1 flex cursor-pointer items-center gap-1.5 rounded-lg px-2 py-1 text-xs text-muted-foreground transition-colors hover:bg-accent/30 hover:text-foreground">
        <ChevronDown
          className={cn("size-3.5 transition-transform", open && "rotate-180")}
        />
        Thinking
        <span className="tabular-nums opacity-70">
          · {words.toLocaleString()} words
        </span>
      </CollapsibleTrigger>
      <CollapsibleContent className="mt-1 border-l border-border pl-3">
        <div
          ref={body}
          data-find-part={stateKey ? `reasoning:${stateKey}` : undefined}
          className={cn(
            "relative text-muted-foreground",
            !all && "max-h-80 overflow-hidden",
          )}
        >
          <Markdown>{text}</Markdown>
          {!all && clipped && (
            <div className="pointer-events-none absolute inset-x-0 bottom-0 h-16 bg-linear-to-t/srgb from-background to-transparent" />
          )}
        </div>
        {(all || clipped) && (
          <div
            className={cn(
              "mt-1 flex w-fit items-center gap-1 rounded-lg p-0.5",
              all &&
                "sticky bottom-[calc(var(--composer-h,0px)+0.75rem)] z-10 border border-border bg-raised/95 shadow-sm backdrop-blur",
            )}
          >
            {all ? (
              <Button
                variant="quiet"
                size="xs"
                onClick={() => fold(() => setAll(false))}
              >
                Show less
              </Button>
            ) : (
              <Button variant="quiet" size="xs" onClick={() => setAll(true)}>
                Show all {words.toLocaleString()} words
              </Button>
            )}
            <Button
              variant="quiet"
              size="xs"
              onClick={() => fold(() => setOpen(false))}
            >
              Close
            </Button>
          </div>
        )}
      </CollapsibleContent>
    </Collapsible>
  );
}
