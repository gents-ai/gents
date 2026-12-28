import { memo, useCallback, useEffect, useState } from "react";
import { useStore } from "zustand";
import {
  ChevronDown,
  EllipsisVertical,
  Inbox,
  Plus,
  SlidersHorizontal,
} from "lucide-react";
import { toast } from "sonner";
import {
  projectRuntimeConnectionStatus,
  runtimeConnectionBlocksAdmission,
  type ClientAccessRequestView,
} from "@source-inc/gents-desktop-client";
import { Badge } from "@gents/ui/components/badge";
import { Button } from "@gents/ui/components/button";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@gents/ui/components/alert-dialog";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@gents/ui/components/dialog";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@gents/ui/components/dropdown-menu";
import { Input } from "@gents/ui/components/input";
import { Spinner } from "@gents/ui/components/spinner";
import { cn } from "@gents/ui/lib/utils";
import { ScrollArea } from "@gents/ui/components/scroll-area";
import { configIsRead, inferenceIsConfigured, isLocalNode } from "@/lib/firstRun";
import { connectionLine } from "@/lib/nodeConnection";
import { parseRuntimeInvite, type RuntimeInvitePreview } from "../../lib/runtimeInvite";
import { href, replace, type Route } from "@/lib/router";
import { RuntimeInviteReview } from "@/components/RuntimeInviteReview";
import { NodeAvatar, nodeAvatarOf } from "./AgentAvatar";
import { NodeHoverCard } from "./HoverCards";
import { StateDot, statusTone } from "./NodeFacts";
import { isWorkingNode } from "@/lib/nodes";
import { toastFailure } from "@/lib/failure";
import { useApp } from "@/app/AppContext";
import {
  useBootstrap,
  useAccessRequests,
  useHomeDid,
  useSelectedNode,
} from "@/hooks/useClient";
import { supportsLocalManagedServer } from "../../lib/shellPlatform";
import { SetupScreen } from "./setup/SetupScreen";
import { activityOf, useFleet } from "@/hooks/useFleet";
import { fleetNodes } from "@/lib/scope";
import { nodeOf, type NodeView } from "../../hooks/fleetStore";
import { useShallow } from "zustand/react/shallow";
import { errorText } from "../../lib/errorText";
import { nodeOperation, runNodeOperation } from "../../hooks/nodeOperation";
import { accessFailure, accessRequestRow } from "../../lib/accessStanding";
import { useHidden } from "@/lib/hidden";
import { usePackGroups } from "./agent/ListDetail";
import { preferences, useOpenOn } from "@/preferences";

const SETUP_PLACE: Route = { name: "localNodeSetup" };
const ADD_PLACE: Route = { name: "nodeAdd" };
const SETTINGS_PLACE: Route = { name: "localNodeSettings" };

/** Whether a node's row asks for its inference to be set up: its
    configuration is read here, it is connected, and nothing infers. */
const needsSetup = (d: NodeView, configRead: boolean) =>
  configRead &&
  projectRuntimeConnectionStatus(d.runtimeConnection).reason === "connected" &&
  !inferenceIsConfigured(d);

/** The local node's configuration, where its row's Configure goes, or its
    inference while its row says setup is needed; the nodes page when this
    machine has no node. */
export function LocalNodeSettings() {
  const { stores } = useApp();
  const bootstrap = useBootstrap();
  const nodeDid = bootstrap?.initNodeDid ?? null;
  const node = useFleet((fleet) => nodeOf(fleet, nodeDid));
  const configRead = useStore(stores.client, (state) =>
    state.snapshot && nodeDid ? configIsRead(state.snapshot, nodeDid) : false,
  );
  useEffect(() => {
    if (!bootstrap) return;
    replace(
      SETTINGS_PLACE,
      nodeDid
        ? {
            name: "agent",
            nodeDid,
            section: node && needsSetup(node, configRead) ? "inference" : "agent",
          }
        : { name: "nodes" },
    );
  }, [bootstrap, nodeDid, node, configRead]);
  return null;
}

/** The nodes page. `setUpLocal` opens it on setting up a node on this
    machine while none is configured, and keeps setup open while setup
    itself configures one; closing it comes back to the page. With a local
    node configured, the place gives way to that node's page, where it is
    started. `addNode` opens it with "Add node" open, as "Add node…" in the
    menus asks; where a node could be set up on this machine too, the page
    itself is the choice between the two and nothing opens over it. Either
    way the place becomes the plain page at once, so coming back to it in
    the history opens nothing. */
export function AgentsScreen({
  setUpLocal = false,
  addNode = false,
}: { setUpLocal?: boolean; addNode?: boolean } = {}) {
  const {
    stores,
    actions: { removeRuntime, renameRuntime },
  } = useApp();
  const nodes = useFleet(useShallow(fleetNodes));
  const [adding, setAdding] = useState(false);
  const [addingLocal, setAddingLocal] = useState(false);
  const [renaming, setRenaming] = useState<{
    nodeDid: string;
    label: string;
  } | null>(null);
  const [removing, setRemoving] = useState<{
    nodeDid: string;
    label: string;
  } | null>(null);
  const [removingBusy, setRemovingBusy] = useState(false);
  const pending = useAccessRequests();
  const homeDid = useHomeDid();
  const bootstrap = useBootstrap();
  const hidden = useHidden();
  const openOn = useOpenOn();
  const selected = useSelectedNode()?.nodeDid ?? null;
  const [hiding, setHiding] = useState<{
    nodeDid: string;
    name: string;
    why: "active" | "openOn";
  } | null>(null);
  /* hiding the node in use, or the one the app opens on, asks first, since
     neither then shows in the menus that would lead back to it */
  const hide = useCallback(
    (node: NodeView, hide: boolean) => {
      const why =
        node.nodeDid === selected
          ? "active"
          : node.nodeDid === openOn
            ? "openOn"
            : null;
      if (hide && why)
        return setHiding({
          nodeDid: node.nodeDid,
          name: node.node.displayName ?? node.label,
          why,
        });
      preferences.setNodeHidden(node.nodeDid, hide);
    },
    [selected, openOn],
  );
  const waiting = (pending ?? []).flatMap((request) => {
    const node = nodes.find((node) => node.nodeDid === request.nodeDid);
    const row = accessRequestRow(request.state, node?.runtimeConnection);
    return row.standing === "connected" ? [] : [{ request, row, node }];
  });
  const listed = nodes.filter(
    (node) => !waiting.some(({ request }) => request.nodeDid === node.nodeDid),
  );
  const shown = listed.filter((node) => !hidden.node(node.nodeDid));
  const hiddenNodes = listed.filter((node) => hidden.node(node.nodeDid));
  const hiddenRequests = waiting.filter(({ request }) => hidden.node(request.nodeDid));
  const groupChoices = usePackGroups("nodes");
  const hiddenOpen = groupChoices.isOpen("hidden", false);
  const offerLocalSetup =
    bootstrap?.initConfigStatus === "absent" && supportsLocalManagedServer();
  const localNodeDid = bootstrap?.initNodeDid ?? null;
  useEffect(() => {
    if (!setUpLocal || addingLocal || !bootstrap) return;
    if (offerLocalSetup) setAddingLocal(true);
    else
      replace(
        SETUP_PLACE,
        localNodeDid
          ? { name: "agent", nodeDid: localNodeDid, section: "agent" }
          : { name: "nodes" },
      );
  }, [setUpLocal, addingLocal, bootstrap, offerLocalSetup, localNodeDid]);
  /* whether this machine could get a node is known once the bootstrap is,
     and at once where it can run none */
  const localSetupKnown = Boolean(bootstrap) || !supportsLocalManagedServer();
  useEffect(() => {
    if (!addNode || !localSetupKnown) return;
    if (!offerLocalSetup) setAdding(true);
    replace(ADD_PLACE, { name: "nodes" });
  }, [addNode, localSetupKnown, offerLocalSetup]);
  if (addingLocal || (setUpLocal && offerLocalSetup)) {
    const close = () => {
      setAddingLocal(false);
      if (setUpLocal) replace(SETUP_PLACE, { name: "nodes" });
    };
    return <SetupScreen localOnly onCancel={close} onDone={close} />;
  }

  const groups = [
    {
      key: "local",
      label: "Local node",
      nodes: shown.filter((d) => isWorkingNode(d, homeDid)),
      requests: [],
    },
    {
      key: "remote",
      label: "Remote nodes",
      nodes: shown
        .filter((d) => !isWorkingNode(d, homeDid))
        .sort(
          (a, b) =>
            Number(runtimeConnectionBlocksAdmission(a.runtimeConnection)) -
            Number(runtimeConnectionBlocksAdmission(b.runtimeConnection)),
        ),
      requests: waiting.filter(({ request }) => !hidden.node(request.nodeDid)),
    },
    /* out of the menus on this device, and only here when there are any */
    ...(hiddenNodes.length + hiddenRequests.length > 0
      ? [
          {
            key: "hidden",
            label: "Hidden",
            nodes: hiddenNodes,
            requests: hiddenRequests,
          },
        ]
      : []),
  ];
  return (
    <ScrollArea className="h-full" data-testid="agents-screen">
      <div className="mx-auto max-w-page px-page-gutter py-8">
        <div className="flex h-10 items-center justify-between">
          <h1 className="font-heading text-lg font-medium text-heading">Nodes</h1>
          <Button variant="secondary" size="sm" onClick={() => setAdding(true)}>
            <Plus /> Add node
          </Button>
        </div>
        {pending === null && (
          <p className="mt-4 rounded-2xl border border-border/60 bg-raised px-5 py-4 text-sm text-muted-foreground">
            Device access status is unavailable. You can still request access using a
            node’s server address.
          </p>
        )}
        {groups.map((g) => (
          <section key={g.key} className="mt-6">
            {g.key === "hidden" ? (
              /* folded unless opened, since these were put out of the way */
              <h2>
                <button
                  type="button"
                  aria-expanded={hiddenOpen}
                  onClick={() => groupChoices.toggle("hidden", false)}
                  className="flex items-center gap-2 font-mono text-[11px] tracking-wide text-muted-foreground uppercase hover:text-foreground"
                >
                  <ChevronDown
                    aria-hidden
                    className={cn(
                      "size-3.5 transition-transform",
                      !hiddenOpen && "-rotate-90",
                    )}
                  />
                  {g.label}
                  <span className="text-muted-foreground/70">
                    {g.nodes.length + g.requests.length}
                  </span>
                </button>
              </h2>
            ) : (
              <h2 className="flex items-baseline gap-2 font-mono text-[11px] tracking-wide text-muted-foreground uppercase">
                {g.label}
                {g.key === "remote" && (
                  <span className="text-muted-foreground/70">
                    {g.nodes.length + g.requests.length}
                  </span>
                )}
              </h2>
            )}
            {g.nodes.length + g.requests.length === 0 && (
              <div className="mt-3 rounded-2xl border border-dashed border-border px-5 py-4 text-sm text-muted-foreground">
                <p>
                  {g.key === "local"
                    ? "No node runs on this machine; work happens on the remote nodes."
                    : "No remote connections."}
                </p>
                {g.key === "local" && offerLocalSetup && (
                  <Button
                    className="mt-3"
                    variant="secondary"
                    size="sm"
                    onClick={() => setAddingLocal(true)}
                  >
                    Set up local node
                  </Button>
                )}
              </div>
            )}
            {(g.key !== "hidden" || hiddenOpen) && (
              <ul className="mt-3 grid grid-cols-[minmax(0,1fr)] gap-3">
                {g.requests.map(({ request, row, node }) => (
                  <PendingNodeRow
                    key={request.nodeDid}
                    request={request}
                    row={row}
                    hidden={g.key === "hidden"}
                    label={node?.node.displayName ?? node?.label}
                  >
                    {node && (
                      <NodeActions
                        node={node}
                        homeDid={homeDid}
                        hidden={g.key === "hidden"}
                        onHide={hide}
                        onRename={setRenaming}
                        onRemove={setRemoving}
                      />
                    )}
                  </PendingNodeRow>
                ))}
                {g.nodes.map((d) => (
                  <AgentRow
                    key={d.nodeDid}
                    node={d}
                    homeDid={homeDid}
                    hidden={g.key === "hidden"}
                    onHide={hide}
                    onRename={setRenaming}
                    onRemove={setRemoving}
                  />
                ))}
              </ul>
            )}
          </section>
        ))}
      </div>
      <AddAgentDialog open={adding} onClose={() => setAdding(false)} />
      <RenameDialog
        key={renaming?.nodeDid ?? "none"}
        title="Rename node"
        description="The saved label on this desktop; the node's own name does not change."
        value={renaming?.label ?? null}
        onSave={async (next) => {
          if (!renaming) return;
          const { nodeDid } = renaming;
          if (
            !(await runNodeOperation(stores.client, nodeDid, null, () =>
              renameRuntime(nodeDid, next),
            ))
          )
            return;
          toast("Renamed");
        }}
        onClose={() => setRenaming(null)}
      />
      <AlertDialog
        open={hiding !== null}
        onOpenChange={(open) => !open && setHiding(null)}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Hide {hiding?.name}?</AlertDialogTitle>
            <AlertDialogDescription>
              {hiding?.why === "active"
                ? "It's the node in use. It stays in use until you switch, but the node switcher, the sidebar and search won't offer it again."
                : "It's the startup node, and the app still starts on it, but the node switcher, the sidebar and search won't offer it."}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Keep it shown</AlertDialogCancel>
            <AlertDialogAction
              onClick={() => {
                if (hiding) preferences.setNodeHidden(hiding.nodeDid, true);
                setHiding(null);
              }}
            >
              Hide
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
      <AlertDialog
        open={removing !== null}
        onOpenChange={(open) => !open && !removingBusy && setRemoving(null)}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Remove {removing?.label}?</AlertDialogTitle>
            <AlertDialogDescription>
              This removes the saved connection from this desktop. It does not delete
              the remote node or change its access grants.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={removingBusy}>
              Keep connection
            </AlertDialogCancel>
            <AlertDialogAction
              disabled={removingBusy}
              onClick={async (event) => {
                event.preventDefault();
                if (!removing) return;
                setRemovingBusy(true);
                try {
                  const { nodeDid } = removing;
                  if (
                    !(await runNodeOperation(stores.client, nodeDid, null, () =>
                      removeRuntime(nodeDid),
                    ))
                  )
                    return;
                  toast("Connection removed");
                  setRemoving(null);
                } catch (error) {
                  toastFailure("remove the connection", error);
                } finally {
                  setRemovingBusy(false);
                }
              }}
            >
              {removingBusy ? "Removing…" : "Remove connection"}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </ScrollArea>
  );
}

function AddAgentDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const {
    actions: { requestRuntimeAccess },
  } = useApp();
  const [address, setAddress] = useState("");
  const [inviteReview, setInviteReview] = useState<RuntimeInvitePreview | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const close = () => {
    setError(null);
    setInviteReview(null);
    onClose();
  };
  const ready = /\S/.test(address);
  const submit = async () => {
    const target = address.trim();
    const invite = parseRuntimeInvite(target);
    if (invite && !inviteReview) {
      setInviteReview(invite);
      return;
    }
    if (invite?.expired) {
      setError("This invitation has expired. Ask for a new invitation link.");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const r = await requestRuntimeAccess(target);
      toast(`Access request ${r.requestId} sent · waiting for acceptance`);
      setAddress("");
      setInviteReview(null);
      close();
    } catch (e) {
      const reason = errorText(e);
      setError(`Couldn't request access: ${reason}`);
    } finally {
      setBusy(false);
    }
  };
  return (
    <Dialog open={open} onOpenChange={(o) => !o && close()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Add node</DialogTitle>
          <DialogDescription>
            {inviteReview
              ? "Review the node and access before sending a request."
              : "Enter a Gents server address or invitation link. Its administrator reviews your access request."}
          </DialogDescription>
        </DialogHeader>
        {inviteReview ? (
          <RuntimeInviteReview
            invite={inviteReview}
            onBack={() => setInviteReview(null)}
          />
        ) : (
          <form
            className="grid gap-2"
            onSubmit={(e) => {
              e.preventDefault();
              if (ready && !busy) void submit();
            }}
          >
            <label htmlFor="enrol-address" className="text-sm">
              Node server address
            </label>
            <Input
              id="enrol-address"
              inputMode="url"
              autoCapitalize="none"
              autoCorrect="off"
              value={address}
              onChange={(e) => {
                setAddress(e.target.value);
                setInviteReview(null);
              }}
              placeholder="https://your-node.example or gents://invite?…"
              className="font-mono"
              disabled={busy}
              autoFocus
              data-testid="fleet-add-server-address"
            />
          </form>
        )}
        {error ? (
          <p role="alert" className="text-sm text-destructive">
            {error}
          </p>
        ) : null}
        <DialogFooter>
          <Button variant="outline" onClick={close} disabled={busy}>
            Cancel
          </Button>
          <Button
            variant="brand"
            disabled={
              (!ready && !inviteReview) || busy || Boolean(inviteReview?.expired)
            }
            onClick={() => void submit()}
            data-testid="fleet-fetch-status"
          >
            {busy ? <Spinner /> : null}{" "}
            {busy ? "Working…" : inviteReview ? "Accept invitation" : "Request access"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

export function RenameDialog({
  title,
  description,
  value,
  onSave,
  onClose,
}: {
  title: string;
  description: string;
  value: string | null;
  onSave: (next: string) => Promise<void>;
  onClose: () => void;
}) {
  const [label, setLabel] = useState(value ?? "");
  const [error, setError] = useState<string | null>(null);
  const save = async () => {
    if (value === null) return;
    const next = label.trim();
    try {
      if (next && next !== value) await onSave(next);
      onClose();
    } catch (e) {
      setError(errorText(e));
    }
  };
  return (
    <Dialog open={value !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{description}</DialogDescription>
        </DialogHeader>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void save();
          }}
        >
          <Input value={label} onChange={(e) => setLabel(e.target.value)} autoFocus />
        </form>
        {error && (
          <p role="alert" className="text-sm text-destructive">
            {error}
          </p>
        )}
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="brand" onClick={() => void save()}>
            Save
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

type NodeActionsProps = {
  node: NodeView;
  homeDid: string | null;
  /** left out of the menus on this device */
  hidden: boolean;
  onHide: (node: NodeView, hide: boolean) => void;
  onRename: (peer: { nodeDid: string; label: string }) => void;
  onRemove: (peer: { nodeDid: string; label: string }) => void;
};

const AgentRow = memo(function AgentRow(props: NodeActionsProps) {
  const { node: d, hidden, homeDid, onHide } = props;
  const {
    stores,
    actions: { reconnectNode },
  } = useApp();
  const configRead = useStore(stores.client, (state) =>
    state.snapshot ? configIsRead(state.snapshot, d.nodeDid) : false,
  );
  const { running: live, waiting } = useFleet(
    useShallow((s) => activityOf(s, d.nodeDid)),
  );
  const name = d.node.displayName ?? d.label;
  const connection = projectRuntimeConnectionStatus(d.runtimeConnection);

  /* the node the app is working with, ringed as the rail's avatar is */
  const active = useSelectedNode()?.nodeDid === d.nodeDid;
  const config = href({
    name: "agent",
    nodeDid: d.nodeDid,
    section: "agent",
  });

  const check = async () => {
    try {
      toast(
        connectionLine(
          name,
          projectRuntimeConnectionStatus(await reconnectNode(d.nodeDid)),
        ),
      );
    } catch (e) {
      toast(`Couldn't check ${name}: ${errorText(e)}`);
    }
  };
  return (
    <li
      key={d.nodeDid}
      className={cn(
        "flex items-center gap-4 rounded-2xl border border-border/60 bg-raised px-5 py-4 transition-colors hover:border-border hover:bg-accent",
        hidden && "opacity-75",
      )}
    >
      <a
        href={href({ name: "sessions", nodeDid: d.nodeDid })}

        aria-label={`${name} sessions`}
        aria-current={active ? "true" : undefined}
        className="-my-4 -ml-5 flex min-w-0 flex-1 items-center gap-3 overflow-hidden py-4 pl-5"
      >
        <NodeHoverCard deployment={d}>
          <span
            className={cn(
              "block shrink-0 rounded-full",
              active && "ring-2 ring-ink ring-offset-2 ring-offset-raised",
            )}
          >
            <NodeAvatar name={name} {...nodeAvatarOf(d)} className="size-8" />
          </span>
        </NodeHoverCard>
        <StateDot
          tone={statusTone(connection.kind)}
          label={connection.shortLabel}
          className="size-2"
        />
        <span className="grid min-w-0 flex-1 auto-cols-[minmax(0,max-content)] grid-flow-col items-baseline justify-start gap-3">
          <span className="truncate font-heading text-base font-medium text-heading">
            {name}
          </span>
          {d.node.enabled === false && <Badge variant="outline">Disabled</Badge>}
          {!isWorkingNode(d, homeDid) && d.label !== name && (
            <span className="min-w-0 truncate text-xs text-muted-foreground">
              {d.label}
            </span>
          )}
          {d.runtime?.lastReconcileError && (
            <span className="min-w-0 truncate text-xs text-muted-foreground">
              {d.runtime?.lastReconcileError}
            </span>
          )}
        </span>
      </a>
      {needsSetup(d, configRead) && (
        <Button
          size="sm"
          variant="outline"
          nativeButton={false}
          render={
            <a
              href={href({
                name: "agent",
                nodeDid: d.nodeDid,
                section: "inference",
              })}
            />
          }
          title={`Configure inference for ${d.label}`}
        >
          Setup needed
        </Button>
      )}
      {waiting > 0 && (
        <a
          href={href({ name: "mailbox", nodeDid: d.nodeDid })}

          className="flex items-center gap-1.5 rounded-full px-2 py-1 text-sm text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
          title={`${waiting} item${waiting === 1 ? "" : "s"} need${waiting === 1 ? "s" : ""} your attention`}
        >
          <Inbox className="size-4" /> {waiting}
        </a>
      )}
      {live > 0 && (
        <span
          className="flex items-center gap-2 text-sm text-muted-foreground"
          title={`${live} running`}
        >
          <Spinner className="text-foreground" /> {live}
        </span>
      )}
      {hidden && (
        <Button variant="outline" size="sm" onClick={() => onHide(d, false)}>
          Show
        </Button>
      )}
      <Button
        variant="quiet"
        size="icon-sm"
        aria-label={`Configure ${name}`}
        title="Configure"
        nativeButton={false}
        render={<a href={config} />}
      >
        <SlidersHorizontal />
      </Button>
      <NodeActions {...props} config={config} check={check} />
    </li>
  );
});

function NodeActions({
  node: d,
  homeDid,
  hidden,
  onHide,
  onRename,
  onRemove,
  config,
  check,
}: NodeActionsProps & {
  config?: string;
  check?: () => Promise<void>;
}) {
  const { stores } = useApp();
  const disabled = useStore(
    stores.client,
    (state) => nodeOperation(state.nodeOperations.get(d.nodeDid), null).disabled,
  );
  const name = d.node.displayName ?? d.label;
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={
          <Button variant="quiet" size="icon-sm" aria-label={`${name} actions`} />
        }
      >
        <EllipsisVertical />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        <DropdownMenuGroup>
          {config && (
            <>
              <DropdownMenuItem
                nativeButton={false}
                render={
                  <a
                    href={href({
                      name: "sessions",
                      nodeDid: d.nodeDid,
                    })}
                  />
                }
              >
                Open sessions
              </DropdownMenuItem>
              <DropdownMenuItem nativeButton={false} render={<a href={config} />}>
                Configure
              </DropdownMenuItem>
            </>
          )}
          <DropdownMenuItem
            disabled={disabled}
            onClick={() => onRename({ nodeDid: d.nodeDid, label: d.label })}
          >
            Rename
          </DropdownMenuItem>
          {check && (
            <DropdownMenuItem
              disabled={disabled}
              onClick={() =>
                void runNodeOperation(stores.client, d.nodeDid, null, check)
              }
            >
              Check connection
            </DropdownMenuItem>
          )}
          <DropdownMenuItem onClick={() => onHide(d, !hidden)}>
            {hidden ? "Show in menus" : "Hide from menus"}
          </DropdownMenuItem>
        </DropdownMenuGroup>
        {!isLocalNode(d, homeDid) && (
          <>
            <DropdownMenuSeparator />
            <DropdownMenuGroup>
              <DropdownMenuItem
                variant="destructive"
                disabled={disabled}
                onClick={() =>
                  onRemove({
                    nodeDid: d.nodeDid,
                    label: d.label,
                  })
                }
              >
                Remove connection
              </DropdownMenuItem>
            </DropdownMenuGroup>
          </>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

function PendingNodeRow({
  request: r,
  row: { standing, connection, action },
  hidden,
  label,
  children,
}: {
  request: ClientAccessRequestView;
  row: ReturnType<typeof accessRequestRow>;
  hidden: boolean;
  label: string | undefined;
  children: React.ReactNode;
}) {
  const {
    api,
    stores,
    actions: { reconnectNode, refreshSnapshot, requestRuntimeAccess },
  } = useApp();
  const bootstrap = useBootstrap();
  const saved = bootstrap?.savedRuntimes.find(
    (runtime) => runtime.nodeDid === r.nodeDid,
  );
  const address = saved?.graphql?.trim();
  const name = label || saved?.label || r.nodeDid;
  const failure = accessFailure(standing, name);
  const check = action === "checkConnection";
  const nodeDid = r.nodeDid.trim();
  const available =
    Boolean(nodeDid) &&
    (check
      ? Boolean(api.reconnectNode)
      : action === "requestAgain" && Boolean(address));
  const intent = JSON.stringify([r.clientDid, r.requestId, action]);
  const operation = useStore(stores.client, (state) =>
    state.nodeOperations.get(nodeDid),
  );
  const { disabled, busy, error } = nodeOperation(operation, intent);
  const run = () => {
    if (!available) return;
    return runNodeOperation(stores.client, nodeDid, intent, async () => {
      if (check) {
        await reconnectNode(nodeDid);
        // An unchanged observer may emit no event. Only a fresh snapshot
        // can replace the request row, never the check's return value.
        await refreshSnapshot();
      } else if (action === "requestAgain" && address) {
        await requestRuntimeAccess(address);
      }
    });
  };
  return (
    <li
      data-testid="pending-node"
      className="flex items-center gap-4 rounded-2xl border border-dashed border-border px-5 py-4"
    >
      <span className="grid size-8 shrink-0 place-items-center rounded-full ring-1 ring-border ring-dashed">
        {failure || connection.kind === "blocked" ? (
          <Inbox className="size-3.5 text-muted-foreground" />
        ) : (
          <Spinner className="size-3.5 text-muted-foreground" />
        )}
      </span>
      <div className="min-w-0 flex-1">
        <p className="truncate font-heading text-base font-medium text-heading">
          {name}
        </p>
        <p className="text-sm text-muted-foreground">
          Connection: {connection.shortLabel}
        </p>
        <p className="break-words text-sm text-muted-foreground">
          {failure ??
            (standing === "approved" ? "Access approved" : "Access request pending")}
        </p>
        {error && (
          <p role="alert" className="break-words text-sm text-destructive">
            {error}
          </p>
        )}
        <div className="flex flex-wrap gap-2 py-1">
          {available && (
            <Button
              variant="outline"
              size="sm"
              disabled={disabled}
              onClick={() => void run()}
            >
              {check
                ? busy
                  ? "Checking…"
                  : "Check connection"
                : busy
                  ? "Requesting…"
                  : "Request access again"}
            </Button>
          )}
          {hidden && (
            <Button
              variant="outline"
              size="sm"
              aria-label={`Show ${name}`}
              onClick={() => preferences.setNodeHidden(r.nodeDid, false)}
            >
              Show
            </Button>
          )}
        </div>
        <p className="truncate font-mono text-[11px] text-muted-foreground">
          {r.requestId}
        </p>
      </div>
      {children}
    </li>
  );
}
