import { FieldLegend, FieldRow, FieldRows, FieldSet } from "@gents/ui/components/field";
import { Skeleton } from "@gents/ui/components/skeleton";
import type { SharingState } from "../../../hooks/sharing";
import type { NodeView } from "../../../hooks/fleetStore";
import { useSharing } from "@/hooks/useSharing";
import { historyNote } from "./History";
import { RequestsStrip } from "./Requests";
import { missingText, SharingTabs } from "./SharingTabs";

/** Requests to join through an invitation (the `sharing` flag): requests
    waiting at the top, then who joined and what was decided. */
export function JoinRequests({ deployment }: { deployment: NodeView }) {
  const name = deployment.node.displayName ?? deployment.label;
  const view = useSharing(deployment.nodeDid);
  return (
    <FieldSet aria-label="Invitations">
      <FieldLegend variant="eyebrow">Invitations</FieldLegend>
      <JoinRequestsBody name={name} nodeDid={deployment.nodeDid} view={view} />
    </FieldSet>
  );
}

function JoinRequestsBody({
  name,
  nodeDid,
  view,
}: {
  name: string;
  nodeDid: string;
  view: ReturnType<typeof useSharing>;
}) {
  return view.status === "loading" ? (
    <SharingLoading />
  ) : view.status === "error" ? (
    <ReadFailed name={name} message={view.message} />
  ) : view.status === "unavailable" ? (
    <Quiet>
      {`Sharing isn't available for ${name} from this desktop. Requests to join are decided on the node they ask for.`}
    </Quiet>
  ) : (
    <>
      {view.readError && <ReadFailed name={name} message={view.readError} />}
      <Shared nodeDid={nodeDid} name={name} state={view.state} />
    </>
  );
}

function ReadFailed({ name, message }: { name: string; message: string }) {
  return (
    <p role="alert" className="text-sm break-words text-destructive">
      Couldn't read who may use {name}: {message}
    </p>
  );
}

function Shared({
  nodeDid,
  name,
  state,
}: {
  nodeDid: string;
  name: string;
  state: SharingState;
}) {
  const { available, requests, members, history, historyLimits } = state;
  const missing = missingText(available, name);
  const note = missing && <Quiet>{missing}</Quiet>;
  const historyLeftOut = historyNote(historyLimits);
  const nothing =
    requests.length + members.length + history.length === 0 && historyLeftOut === null;
  return (
    <>
      <RequestsStrip nodeDid={nodeDid} nodeName={name} requests={requests} />
      {nothing ? (
        <>
          <Nothing
            line={
              available.members
                ? "No one has joined through an invitation yet."
                : `Nobody is waiting to join ${name} through an invitation.`
            }
          />
          {note && <div className="mt-3">{note}</div>}
        </>
      ) : (
        <SharingTabs
          nodeDid={nodeDid}
          name={name}
          available={available}
          members={members}
          history={history}
          historyLeftOut={historyLeftOut}
          note={note}
        />
      )}
    </>
  );
}

/* the one empty state */
function Nothing({ line }: { line: string }) {
  return (
    <div
      data-testid="sharing-empty"
      className="grid justify-items-center gap-3 rounded-2xl border border-border/60 bg-raised px-4 py-10 text-center"
    >
      <p className="text-sm text-muted-foreground">{line}</p>
    </div>
  );
}

function Quiet({ children }: { children: string }) {
  return <p className="text-xs text-muted-foreground">{children}</p>;
}

function SharingLoading() {
  return (
    <FieldRows aria-label="Loading sharing" aria-busy="true" className="mb-8">
      {[0, 1].map((i) => (
        <FieldRow key={i} className="flex-col items-stretch gap-1.5">
          <Skeleton className="h-3.5 w-48 max-w-full" />
          <Skeleton className="h-3 w-72 max-w-full" />
        </FieldRow>
      ))}
    </FieldRows>
  );
}
