import { href } from "@/ui/lib/router";
import { useCallback, useMemo, useRef, useState, type ComponentProps } from "react";
import { toast } from "sonner";
import type { DesktopSessionSnapshot } from "@source-inc/gents-desktop-client";
import { Search } from "lucide-react";
import { cn } from "@gents/ui/lib/utils";
import {
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuShortcut,
} from "@gents/ui/components/dropdown-menu";
import { TranscriptScrollViewport } from "@/ui/screens/TranscriptScrollViewport";
import { useApp, useView } from "@/ui/app/AppContext";
import { PanelMenu } from "@/ui/app/PanelMenu";
import { PaneBar } from "@/ui/app/PaneBar";
import { Slot } from "@/ui/contrib/react/slot";
import { SESSION_HEADER_ACTIONS_AREA } from "@/ui/contrib/types";
import {
  useHomeDid,
  useTurnInFlight,
  useSelectedNode,
  useSelectedNodeDid,
  useSessionLoad,
} from "@/ui/hooks/useClient";
import { toastFailure } from "@/ui/lib/failure";
import { isWorkingNode } from "@/ui/lib/nodes";
import { useScroller } from "@/ui/lib/scroll";
import { useSentTurnPlacement } from "@/ui/preferences";
import { listedSession, nodeOf } from "@/hooks/fleetStore";
import { useFleet } from "@/ui/hooks/useFleet";
import {
  useSelectedPreview,
  useSelectedSession,
  useSelectedSessionFields,
} from "@/ui/hooks/useSelectedSession";
import { interruptRoute } from "@/hooks/turnControl";
import { agentName } from "@/ui/screens/behavior";
import { NodeAgentStack } from "@/ui/screens/NodeBehaviorStack";
import { useParentWork } from "@/ui/screens/parentWork";
import { SessionContext } from "@/ui/screens/SessionContextMeter";
import { StartedSessionsButton } from "@/ui/screens/StartedSessionsButton";
import { BackgroundButton } from "@/ui/screens/BackgroundButton";
import { ReviewButton } from "@/ui/screens/ReviewButton";
import { useFlag } from "@/ui/preferences";
import { ParentLine, StartedByAutomation, Title } from "@/ui/screens/SessionHeader";
import {
  DROPDOWN_MENU,
  SessionItems,
  useRenameFromMenu,
} from "@/ui/screens/SessionMenu";
import { MOD } from "@/ui/screens/shortcutKeys";
import { openFind } from "./find";
import { LoadingStatus } from "@/ui/screens/LoadingStatus";
import { SessionLoading } from "@/ui/screens/SessionLoading";
import { SessionUnavailable, useSessionAbsence } from "./SessionUnavailable";
import { useComposerRoom, useHeaderScrolledOut } from "@/ui/screens/sessionLayout";
import { sentTurnKey } from "@/ui/screens/stream-reveal";
import {
  TranscriptPanel,
  type TranscriptOwner,
  type TranscriptSource,
} from "@/ui/screens/Transcript";
import { type WorkerActions } from "@/ui/screens/WorkerActions";
import { useSessionProvenance, useWorkers } from "@/ui/screens/workers";
import { ProviderRecovery } from "./ProviderRecovery";
import { OpenSessionComposer } from "./OpenSessionComposer";
import { SessionTimeline } from "./SessionTimeline";
import { useSessionOutline } from "./useSessionOutline";
import { openAt } from "@/ui/app/messagePlaces";
import { useMediaQuery } from "@/ui/lib/media";

export function OpenSession() {
  const phase = useView((view) => view.shellProjection.workflow.kind);
  const {
    stores,
    actions: {
      interruptRequest,
      stopTurn,
      renameSession,
      loadSessionContextDetails,
      loadSessionRows,
    },
  } = useApp();
  const inFlight = useTurnInFlight();
  const selectedNodeDid = useSelectedNodeDid();
  const deployment = useSelectedNode();
  const selectedSessionId = stores.selection.use.sessionId();
  const sessionLoad = useSessionLoad();
  const loadingAction = useView((view) => view.loadingStatus?.action);
  const session = useSelectedSessionFields(selectScreenFacts);
  /* rows drawn while the first read runs carry no turn state, so nothing
     that acts on the session is offered beside them */
  const preview = useSelectedPreview();
  const drawn = session ? null : preview;
  const absence = useSessionAbsence(!session);
  const loadContextDetails = useCallback(
    (input: NonNullable<DesktopSessionSnapshot["context"]["lastRequest"]>) => {
      if (!session?.nodeDid) return Promise.resolve(null);
      return loadSessionContextDetails({
        nodeDid: session.nodeDid,
        sessionId: session.sessionId,
        requestId: input.requestId,
        callId: input.callId,
      });
    },
    [loadSessionContextDetails, session?.nodeDid, session?.sessionId],
  );
  const compactionSettings =
    session?.agentDid && session.nodeDid
      ? href({
          name: "agent",
          nodeDid: session.nodeDid,
          section: "agents",
          item: session.agentDid,
        })
      : undefined;
  const openCompaction = useCallback(
    (compaction: DesktopSessionSnapshot["context"]["compactions"][number]) => {
      if (!session?.sessionId || compaction.messageSequence == null) return;
      openAt({
        sessionId: session.sessionId,
        nodeDid: session.nodeDid,
        sequence: compaction.messageSequence,
        itemKey: compaction.itemKey,
        open: true,
      });
    },
    [session?.sessionId, session?.nodeDid],
  );
  const reviewing = useFlag("review-changes");
  const reviewScope = useMemo(
    () =>
      session?.nodeDid
        ? { nodeDid: session.nodeDid, sessionId: session.sessionId }
        : null,
    [session?.nodeDid, session?.sessionId],
  );
  const homeDid = useHomeDid();
  const column = useRef<HTMLDivElement | null>(null);
  const [scroller, ownScroller] = useScroller();
  const columnRef = useCallback(
    (element: HTMLDivElement | null) => {
      column.current = element;
      ownScroller(element);
    },
    [ownScroller],
  );
  /* the transcript owns the scroll position; the composer needs its foot */
  const [owner, setOwner] = useState<TranscriptOwner>(NO_OWNER);
  const { atBottom, toBottom, settle } = owner;
  /* the gutter the ticks stand in is this wide from here up */
  const roomForTicks = useMediaQuery("(min-width: 640px)");
  const [sent, addSent] = useSessionOutline(
    session?.nodeDid,
    session?.sessionId,
    roomForTicks,
  );
  const anchorSentTurn = useSentTurnPlacement() === "anchor";
  const sentTurn = useSentTurnKey(selectedSessionId, session?.latestRequestId ?? null);
  /* once the full header scrolls out, a condensed one sticks to the top */
  const [condensed, headerEnd] = useHeaderScrolledOut(scroller);
  const provenance = useSessionProvenance();
  const workers = useWorkers(provenance);
  const parentWork = useParentWork(provenance);
  const composer = useComposerRoom(column, settle);
  const workerActions = useMemo<WorkerActions>(
    () => ({
      interrupt: (request) => {
        interruptRequest({
          requestId: request.requestId,
          nodeDid: request.nodeDid,
        }).catch((e: unknown) => toastFailure("stop", e));
      },
    }),
    [interruptRequest],
  );
  const summary = useFleet((s) =>
    listedSession(s, deployment?.nodeDid, session?.sessionId ?? drawn?.sessionId),
  );
  const nodeDid = session?.nodeDid ?? drawn?.nodeDid;
  const agentDid = session ? session.agentDid : (summary?.agentDid ?? null);
  const sessionNode = useFleet((s) => nodeOf(s, nodeDid));
  /* the session being renamed, and what is typed so far: the title is drawn
     in two places, and the field moves between them as the header scrolls */
  const [renamed, setRenamed] = useState<string | null>(null);
  const typedTitle = useRef<string | null>(null);
  const renaming = renamed !== null && renamed === session?.sessionId;
  const setRenaming = (on: boolean) => {
    typedTitle.current = null;
    setRenamed(on ? (session?.sessionId ?? null) : null);
  };
  const rename = useRenameFromMenu(session ? () => setRenaming(true) : null);
  /* the find bar's field keeps the focus the menu would hand back, as a
     rename's does */
  const find = useRenameFromMenu(openFind);

  const { owner: target, button: control } = interruptRoute(
    phase,
    selectedNodeDid,
    session,
    stores.chat.use.stoppingTurns(),
  );
  const stopping = control === "stopping";
  const stop = () => {
    if (target && control === "available")
      void stopTurn(target).catch((e: unknown) => toastFailure("stop", e));
  };

  if (absence === "missing") return <SessionUnavailable />;
  if (absence === "waiting") return <SessionLoading />;
  if (
    !session &&
    !drawn &&
    sessionLoad.phase !== "failed" &&
    sessionLoad.found !== false
  ) {
    if (sessionLoad.phase === "pending" && loadingAction)
      return (
        <div className="grid h-full place-items-center px-page-gutter">
          <LoadingStatus />
        </div>
      );
    return <SessionLoading />;
  }

  return (
    <div
      className="grid h-full min-h-0 grid-cols-[minmax(0,1fr)]"
      data-testid="session-screen"
    >
      {/* the fade's height, which a group's header sticks under */}
      <div className="relative flex min-h-0 min-w-0 flex-col [--transcript-fade:2rem]">
        <div
          aria-hidden="true"
          data-testid="transcript-top-fade"
          className={cn(
            "pointer-events-none absolute inset-x-0 top-0 z-20 h-[var(--transcript-fade)] bg-linear-to-b/srgb from-background to-transparent transition-opacity duration-200",
            condensed ? "opacity-100" : "opacity-0",
          )}
        />
        <div ref={columnRef} className="min-h-0 flex-1">
          <TranscriptScrollViewport>
            {session && roomForTicks && (
              <SessionTimeline
                key={session.sessionId}
                sessionId={session.sessionId}
                nodeDid={session.nodeDid}
                messages={sent}
                scroller={scroller}
                reading={owner.reading}
                loadRows={loadSessionRows}
              />
            )}
            <div
              data-transcript-content
              data-chat-column
              className={cn(
                "mx-auto flex min-h-full w-full max-w-page flex-col px-page-gutter pt-4",
                parentWork.hasSenders && "sm:pr-14",
              )}
            >
              <PaneBar>
                <div
                  aria-hidden={!condensed}
                  data-testid="pane-bar-condensed"
                  className={cn(
                    "flex min-w-0 flex-1 items-center gap-2 transition-[opacity,transform] duration-150 ease-out",
                    condensed
                      ? "translate-y-0 opacity-100"
                      : "pointer-events-none translate-y-1 opacity-0",
                  )}
                >
                  <div className="shrink-0">
                    <NodeAgentStack
                      nodeDid={nodeDid}
                      agentDid={agentDid}
                      size="sm"
                      keyboard
                    />
                  </div>
                  <div className="min-w-0 flex-1 [&_form]:min-w-0 [&_h1]:truncate [&_h1]:text-sm [&_input]:h-7 [&_input]:text-sm">
                    {session ? (
                      <Title
                        key={session.sessionId}
                        title={session.title ?? "Untitled session"}
                        onRename={async (title) => {
                          await renameSession(session.sessionId, title);
                          toast("Renamed");
                        }}
                        editing={renaming && condensed}
                        onEditingChange={setRenaming}
                        typed={typedTitle}
                      />
                    ) : (
                      <h1 className="font-heading text-sm font-medium text-heading">
                        {summary?.title ?? "Session"}
                      </h1>
                    )}
                  </div>
                </div>
                {session && (
                  <StartedSessionsButton
                    sessionId={session.sessionId}
                    className="max-md:hidden"
                  />
                )}
                {reviewing && reviewScope && (
                  <ReviewButton scope={reviewScope} className="max-md:hidden" />
                )}
                {session && (
                  <BackgroundButton
                    sessionId={session.sessionId}
                    className="max-md:hidden"
                  />
                )}
                {session?.context && (
                  <div
                    aria-hidden={!condensed}
                    className={cn(
                      /* the page's own header holds the meter on a phone */
                      "grid shrink-0 transition-[grid-template-columns,margin,opacity,transform] duration-150 ease-out max-md:hidden",
                      condensed
                        ? "ml-0 translate-y-0 grid-cols-[1fr] opacity-100"
                        : "pointer-events-none -ml-2 translate-y-1 grid-cols-[0fr] opacity-0",
                    )}
                  >
                    <div className="flex min-w-0 items-center overflow-hidden">
                      <SessionContext
                        context={session.context}
                        loadDetails={loadContextDetails}
                        onOpenCompaction={openCompaction}
                        compactionSettings={compactionSettings}
                        compact
                      />
                    </div>
                  </div>
                )}
                <Slot area={SESSION_HEADER_ACTIONS_AREA} />
                <PanelMenu
                  routeName="session"
                  finalFocus={
                    rename.finalFocus === false || find.finalFocus === false
                      ? false
                      : undefined
                  }
                  onOpenChange={(open) => {
                    rename.onOpenChange(open);
                    find.onOpenChange(open);
                  }}
                >
                  <DropdownMenuItem onClick={find.onRename!}>
                    <Search />
                    Find in session…
                    <DropdownMenuShortcut>{`${MOD}F`}</DropdownMenuShortcut>
                  </DropdownMenuItem>
                  <DropdownMenuSeparator />
                  {summary && (
                    <SessionItems
                      session={summary}
                      onRename={rename.onRename}
                      {...DROPDOWN_MENU}
                    />
                  )}
                </PanelMenu>
              </PaneBar>
              <div className="flex items-start justify-between gap-4">
                <div>
                  {session ? (
                    <Title
                      key={session.sessionId}
                      title={session.title ?? "Untitled session"}
                      onRename={async (title) => {
                        await renameSession(session.sessionId, title);
                        toast("Renamed");
                      }}
                      editing={renaming && !condensed}
                      onEditingChange={setRenaming}
                      typed={typedTitle}
                    />
                  ) : (
                    <h1 className="font-heading text-lg font-medium text-heading">
                      {summary?.title ?? "Session"}
                    </h1>
                  )}
                  {parentWork.parent && (
                    <div className="mt-1 mb-1">
                      <ParentLine work={parentWork} />
                    </div>
                  )}
                  {summary && (
                    <StartedByAutomation
                      summary={summary}
                      inherited={Boolean(parentWork.parent)}
                      className="mt-1 mb-1"
                    />
                  )}
                  <div className="mt-3 flex flex-wrap items-center gap-2">
                    <NodeAgentStack nodeDid={nodeDid} agentDid={agentDid} />
                    <span className="text-sm text-muted-foreground">
                      {agentName(agentDid, deployment)}
                      {sessionNode && !isWorkingNode(sessionNode, homeDid)
                        ? ` on ${sessionNode.node.displayName ?? sessionNode.label}`
                        : null}
                    </span>
                    {session?.context && (
                      <SessionContext
                        context={session.context}
                        loadDetails={loadContextDetails}
                        onOpenCompaction={openCompaction}
                        compactionSettings={compactionSettings}
                      />
                    )}
                  </div>
                </div>
              </div>

              <div ref={headerEnd} aria-hidden="true" />
              {session?.nodeDid && session.latestRequestId && (
                <ProviderRecovery
                  nodeDid={session.nodeDid}
                  sessionId={session.sessionId}
                  requestId={session.latestRequestId}
                  turnState={session.turnState}
                />
              )}
              <SelectedTranscript
                inFlight={inFlight && !drawn}
                stopping={stopping}
                scroller={scroller}
                sentTurn={sentTurn}
                anchorSentTurn={anchorSentTurn}
                onOwner={setOwner}
                onSent={roomForTicks ? addSent : undefined}
                workers={workers}
                parentWork={parentWork}
                workerActions={workerActions}
              />
              {drawn ? (
                <div
                  ref={composer}
                  className="sticky bottom-0 z-20 mt-auto bg-background pt-6 pb-6"
                >
                  <LoadingStatus />
                </div>
              ) : (
                <OpenSessionComposer
                  roomRef={composer}
                  atBottom={atBottom}
                  toBottom={toBottom}
                  control={control}
                  owner={target}
                  stop={stop}
                  running={session?.turnState === "running"}
                  agentDid={session?.agentDid ?? null}
                />
              )}
            </div>
          </TranscriptScrollViewport>
        </div>
      </div>
    </div>
  );
}

const NO_OWNER: TranscriptOwner = {
  atBottom: true,
  toBottom: () => {},
  settle: () => {},
  reading: () => Infinity,
};

function SelectedTranscript(
  props: Omit<ComponentProps<typeof TranscriptPanel>, "session">,
) {
  const session = useSelectedSession();
  const preview = useSelectedPreview();
  const drawn = useMemo<TranscriptSource | null>(
    () =>
      preview && {
        sessionId: preview.sessionId,
        nodeDid: preview.nodeDid,
        timelineItems: preview.rows,
      },
    [preview],
  );
  return <TranscriptPanel {...props} session={session ?? drawn} />;
}

type ScreenFacts = Pick<
  DesktopSessionSnapshot,
  | "sessionId"
  | "nodeDid"
  | "agentDid"
  | "title"
  | "context"
  | "latestRequestId"
  | "latestRequestDocId"
  | "turnState"
  | "latestRequestOutcome"
>;

function selectScreenFacts(session: DesktopSessionSnapshot | null): ScreenFacts | null {
  if (!session) return null;
  return {
    sessionId: session.sessionId,
    nodeDid: session.nodeDid,
    agentDid: session.agentDid,
    title: session.title,
    context: session.context,
    latestRequestId: session.latestRequestId,
    latestRequestDocId: session.latestRequestDocId,
    turnState: session.turnState,
    latestRequestOutcome: session.latestRequestOutcome,
  };
}

/* The turn the view goes to after a send from here, by key. The session's
   folds of what was sent are read as one string, so a snapshot that
   changes nothing about them re-renders nothing here. */
export function useSentTurnKey(
  sessionId: string | null,
  latestRequestId: string | null,
) {
  const sentTurns = useView((view) => view.sentTurns);
  const { folds } = useSelectedSessionFields((held) => ({
    folds: JSON.stringify(
      (held?.foldedInputs ?? [])
        .filter((input) => sentTurns.some((turn) => turn.requestId === input.requestId))
        .map((input) => [input.requestId, input.foldedIntoRequestId]),
    ),
  }));
  return useMemo(
    () =>
      sentTurnKey(
        sentTurns,
        sessionId,
        latestRequestId,
        (JSON.parse(folds) as [string, string][]).map(
          ([requestId, foldedIntoRequestId]) => ({
            requestId,
            foldedIntoRequestId,
          }),
        ),
      ),
    [sentTurns, sessionId, latestRequestId, folds],
  );
}
