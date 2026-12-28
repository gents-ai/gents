import { useMemo, type MouseEvent } from "react";
import type { SessionSummary } from "@source-inc/gents-desktop-client";
import { nodeKeyOf, nodeOf, sessionKeyOf } from "@/hooks/fleetStore";
import { useFleet } from "@/ui/hooks/useFleet";
import { href } from "@/ui/lib/router";
import { isLive } from "@/ui/lib/live";
import type { SearchEntry } from "@/ui/lib/search";
import { NodeCard, SessionFacts } from "./HoverCards";
import { SessionStatus } from "./SessionStatus";

const NO_SESSIONS: readonly SessionSummary[] = [];
const SESSIONS_SHOWN = 5;

/** What the chosen result is, beside the list: the same facts as its hover
    card, and what a card has no room for. */
export function SearchPreview({
  entry,
  onLeave,
}: {
  entry: SearchEntry;
  /** a link in the preview was followed */
  onLeave: () => void;
}) {
  const followed = (event: MouseEvent) => {
    if ((event.target as Element).closest("a[href]")) onLeave();
  };
  return (
    <div onClick={followed}>
      {entry.kind === "node" ? (
        <NodePreview nodeDid={entry.nodeDid} onLeave={onLeave} />
      ) : entry.kind === "session" ? (
        <SessionPreview session={entry.session} />
      ) : null}
    </div>
  );
}

function SessionPreview({ session }: { session: SessionSummary }) {
  const asked = session.previewText?.trim();
  const reply = session.replyPreview?.trim();
  return (
    <>
      <SessionFacts session={session} />
      {asked && asked !== session.title && <Said by="Message" text={asked} />}
      {reply && <Said by="Last reply" text={reply} />}
    </>
  );
}

function Said({ by, text }: { by: string; text: string }) {
  return (
    <div className="mt-4 text-xs">
      <p className="text-muted-foreground">{by}</p>
      <p className="mt-1 line-clamp-6 leading-relaxed wrap-anywhere">{text}</p>
    </div>
  );
}

function NodePreview({ nodeDid, onLeave }: { nodeDid: string; onLeave: () => void }) {
  const node = useFleet((s) => nodeOf(s, nodeDid));
  const sessions = useFleet((s) =>
    node ? (s.sessionsOf[nodeKeyOf(node)] ?? NO_SESSIONS) : NO_SESSIONS,
  );
  /* the ones running, then the latest */
  const shown = useMemo(
    () =>
      sessions
        .filter((c) => c.archivedAt === null)
        .sort(
          (a, b) =>
            Number(isLive(b.turnState)) - Number(isLive(a.turnState)) ||
            (b.updatedAt ?? "").localeCompare(a.updatedAt ?? ""),
        )
        .slice(0, SESSIONS_SHOWN),
    [sessions],
  );
  if (!node) return null;
  return (
    <>
      <NodeCard deployment={node} onStart={onLeave} />
      {shown.length > 0 && (
        <div className="mt-5 text-xs">
          <p className="text-muted-foreground">Sessions</p>
          <ul className="-mx-2 mt-1">
            {shown.map((c) => (
              <li key={sessionKeyOf(c)}>
                <a
                  href={href({
                    name: "session",
                    sessionId: c.sessionId,
                    nodeDid: c.nodeDid,
                  })}
                  className="flex h-7 items-center gap-2 rounded-md px-2 outline-none hover:bg-accent focus-visible:bg-accent"
                >
                  <SessionStatus turnState={c.turnState} />
                  <span className="min-w-0 truncate">{c.title ?? "Untitled"}</span>
                </a>
              </li>
            ))}
          </ul>
        </div>
      )}
    </>
  );
}
