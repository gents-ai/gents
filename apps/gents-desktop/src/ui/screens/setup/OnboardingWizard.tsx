import { useEffect, useReducer, useRef, useState } from "react";
import { useStore } from "zustand";
import { ArrowRight, QrCode, Server, Wifi } from "lucide-react";
import { isSavedRemote } from "@source-inc/gents-desktop-client";
import type {
  DesktopClientSnapshot,
  ManagedServerAuthorityInput,
  ClientAccessRequestView,
} from "@source-inc/gents-desktop-client";
import { DEFAULT_NODE_NAME } from "@source-inc/gents-desktop-fleet";
import { Button } from "@gents/ui/components/button";
import { Input } from "@gents/ui/components/input";
import { Spinner } from "@gents/ui/components/spinner";
import {
  projectStartupLoadingStatus,
  startupSteps,
  type DesktopStartupPhase,
} from "../../../lib/loadingStatus";
import { SETUP_COMPLETE_DWELL_MS, StartupProgress } from "./StartupProgress";
import {
  isMobileTauriShell,
  supportsLocalManagedServer,
} from "../../../lib/shellPlatform";
import { CameraRefusedError, scanNodeAddress } from "../../../lib/nativeShell";
import { AvatarRoll } from "@/screens/AvatarRoll";
import { saveNodeAvatar } from "@/screens/agent/AgentCard";
import { avatarKey } from "@/lib/avatar";
import { chosenAvatar, holdAvatar, rollAvatar } from "@/lib/avatarRoll";
import { Mark } from "@/app/Mark";
import { setupErrorMessage } from "../../../lib/setupErrors";
import { accessFailure, accessStanding } from "../../../lib/accessStanding";
import { ManagedRuntimeAuthorityPicker } from "@/components/ManagedRuntimeAuthority";
import { authoritiesEqual, authorityForSelection } from "@/lib/managedRuntimeAuthority";
import { useApp } from "@/app/AppContext";
import { useBootstrap, useAccessRequests, useStartup } from "@/hooks/useClient";
import { useHomeFolder } from "@/hooks/useHomeFolder";
import { shortPath } from "@/lib/paths";
import { parseRuntimeInvite, type RuntimeInvitePreview } from "@/lib/runtimeInvite";
import { Field, Frame, Nav, Option, Title } from "./parts";
import { InferenceSetup } from "./InferenceSetup";
import type { ProviderId } from "./inferenceSetupForm";

type Step = "welcome" | "starting" | "enrollment" | "inference";

/* the roll of the avatar beside the name being typed, before its node exists */
const NAMING = "setup:naming";
const NAMING_PAUSE_MS = 400;
const APPROVAL_SETTLE_MS = 15_000;
const ACCESS_RECHECK_MS = 5_000;
const NO_ACCESS =
  "This device has no access. Ask the administrator to approve a new request.";
type FailedPhase = Exclude<DesktopStartupPhase, "ready">;
type StartupDetail = "managedServer" | "configuration" | "client";

type Run = {
  step: Step;
  busy: boolean;
  error: string | null;
  phase: FailedPhase;
  details: Partial<Record<StartupDetail, string>>;
  startedDid: string | null;
  readyName: string | null;
  provisionedAt: number | null;
};

type RunEvent =
  | { type: "begun"; phase: FailedPhase }
  | {
      type: "reached";
      phase: FailedPhase;
      detail?: [StartupDetail, string];
      startedDid?: string | null;
    }
  | { type: "provisioned"; at: number; client: string; name: string | null }
  | { type: "failed"; phase: FailedPhase; error: string }
  | { type: "ended" }
  | { type: "retried" }
  | { type: "wentBack" }
  | { type: "continued" }
  | { type: "requested" }
  | { type: "requesting" };

function runReducer(run: Run, event: RunEvent): Run {
  switch (event.type) {
    case "begun":
      return {
        ...run,
        step: "starting",
        busy: true,
        error: null,
        phase: event.phase,
        details: {},
        startedDid: null,
        readyName: null,
        provisionedAt: null,
      };
    case "reached":
      return {
        ...run,
        phase: event.phase,
        details: event.detail
          ? { ...run.details, [event.detail[0]]: event.detail[1] }
          : run.details,
        startedDid: event.startedDid === undefined ? run.startedDid : event.startedDid,
      };
    case "provisioned":
      return {
        ...run,
        details: { ...run.details, client: event.client },
        readyName: event.name,
        provisionedAt: event.at,
      };
    case "failed":
      return { ...run, phase: event.phase, error: event.error };
    case "ended":
      return { ...run, busy: false };
    case "retried":
      return { ...run, step: "welcome", error: null };
    case "wentBack":
      return { ...run, step: "welcome" };
    case "requesting":
      return { ...run, busy: true, error: null };
    case "requested":
      return { ...run, step: "enrollment", busy: false, error: null };
    case "continued":
      return { ...run, step: "inference", provisionedAt: null };
  }
}

function shortDid(did: string | null) {
  if (!did) return "a new node identity";
  return did.length > 24 ? `${did.slice(0, 14)}…${did.slice(-6)}` : did;
}

function InvitationReview({
  invite,
  onBack,
}: {
  invite: RuntimeInvitePreview;
  onBack: () => void;
}) {
  return (
    <div className="grid min-w-0 gap-3 text-sm">
      <p className="break-words font-medium">{invite.label} invited this device.</p>
      <dl className="grid gap-2 break-all text-muted-foreground">
        <div>
          <dt>Node</dt>
          <dd>{shortDid(invite.nodeDid)}</dd>
        </div>
        <div>
          <dt>Invited by</dt>
          <dd>{shortDid(invite.adminDid)}</dd>
        </div>
        <div>
          <dt>Access</dt>
          <dd>Full node access after the administrator approves this device</dd>
        </div>
        <div>
          <dt>Server</dt>
          <dd>{invite.graphql}</dd>
        </div>
        <div>
          <dt>Expires</dt>
          <dd>{new Date(invite.expiresAt).toLocaleString()}</dd>
        </div>
      </dl>
      {invite.expired && (
        <p role="alert" className="text-destructive">
          This invitation has expired.
        </p>
      )}
      <p className="text-xs text-muted-foreground">
        Accepting sends an access request. It does not grant access by itself.
      </p>
      <Button type="button" variant="outline" onClick={onBack}>
        Use another address
      </Button>
    </div>
  );
}

export function ceilingFromInit(
  value?: string | null,
): ManagedServerAuthorityInput["toolCeiling"] {
  switch (value?.trim().toLowerCase()) {
    case "meta-only":
    case "metaonly":
    case "meta_only":
      return "meta-only";
    case "readonly":
      return "readonly";
    default:
      return "readwrite";
  }
}

export function OnboardingWizard({
  onDone,
  initialStep = "welcome",
  nodeDid,
  onCancel,
  provider,
  localOnly = false,
}: {
  onDone: (snapshot: DesktopClientSnapshot, nodeDid?: string) => void;
  initialStep?: Step;
  nodeDid?: string;
  onCancel?: () => void;
  provider?: ProviderId;
  localOnly?: boolean;
}) {
  const bootstrap = useBootstrap();
  const home = useHomeFolder();
  const { stores, actions } = useApp();
  const { initLocalRuntime, refreshSnapshot, changeConfig } = actions;
  const { diagnosticsHint } = useStartup();
  const { incompatibleHome } = useStartup();
  const [run, dispatch] = useReducer(runReducer, {
    step: initialStep,
    busy: false,
    error: null,
    phase: "checking-managed-server",
    details: {},
    startedDid: null,
    readyName: null,
    provisionedAt: null,
  });
  const {
    step,
    busy,
    error,
    phase,
    details: startupDetails,
    startedDid,
    readyName,
    provisionedAt,
  } = run;
  const allowLocal = supportsLocalManagedServer();
  const [where, setWhere] = useState<"local" | "remote">(
    allowLocal ? "local" : "remote",
  );
  const [address, setAddress] = useState("");
  const [inviteReview, setInviteReview] = useState<RuntimeInvitePreview | null>(null);
  const canScan = isMobileTauriShell();
  const accessRequests = useAccessRequests();
  const snapshot = useStore(stores.client, (state) => state.snapshot);
  const [enrollment, setEnrollment] = useState<ClientAccessRequestView | null>(null);
  const existingHome = Boolean(
    bootstrap?.nodeHomeExists && bootstrap?.initNodeDid?.trim(),
  );
  const [name, setName] = useState(
    bootstrap?.initNodeName?.trim() || DEFAULT_NODE_NAME,
  );
  const existingName = existingHome ? bootstrap?.initNodeName?.trim() || null : null;
  /* a home whose provisioning committed this name but never started it */
  const unfinishedName = bootstrap?.localSetupUnfinished ? existingName : null;
  const nodeName = existingName ?? name;
  const [avatar, setAvatar] = useState<string | null>(null);
  /* until one is picked, the portrait rolls to the name's once typing pauses */
  useEffect(() => {
    if (avatar) return;
    const to = avatarKey(nodeName);
    const from = chosenAvatar(NAMING);
    if (!from) return holdAvatar(NAMING, to);
    if (from === to) return;
    const timer = setTimeout(() => rollAvatar(NAMING, from, to), NAMING_PAUSE_MS);
    return () => clearTimeout(timer);
  }, [avatar, nodeName]);
  const [homeRoot, setHomeRoot] = useState<string | null>(
    actions.localServerOffers.status ? null : (bootstrap?.initToolRoot ?? null),
  );
  const [toolCeiling, setToolCeiling] = useState<
    ManagedServerAuthorityInput["toolCeiling"]
  >(() => ceilingFromInit(bootstrap?.initToolCeiling));
  const [selectedDirectory, setSelectedDirectory] = useState<string | null | undefined>(
    bootstrap?.initToolRoot ?? undefined,
  );
  const [authorityError, setAuthorityError] = useState<string | null>(null);
  const managedWait = stores.localServer.use.wait();
  const readSuggestedRoot = () =>
    actions.refreshLocalServer().then((status) => {
      if (status?.suggestedToolRoot) setHomeRoot(status.suggestedToolRoot);
      else
        setAuthorityError(
          status
            ? "The user home directory is unavailable."
            : (stores.localServer.getState().readFailure ??
                "The user home directory is unavailable."),
        );
    });
  const [readyShownAt, setReadyShownAt] = useState<number | null>(null);
  useEffect(() => {
    if (provisionedAt === null) setReadyShownAt(null);
  }, [provisionedAt]);
  useEffect(() => {
    if (readyShownAt === null) return;
    const timer = window.setTimeout(
      () => dispatch({ type: "continued" }),
      Math.max(0, readyShownAt + SETUP_COMPLETE_DWELL_MS - Date.now()),
    );
    return () => window.clearTimeout(timer);
  }, [readyShownAt]);
  const root = bootstrap?.defaultNodeHome ?? "~/.gents";
  const toolRoot = selectedDirectory === undefined ? homeRoot : selectedDirectory;
  const authority = authorityForSelection(toolCeiling, toolRoot);

  useEffect(() => {
    if (
      step !== "welcome" ||
      !allowLocal ||
      !actions.localServerOffers.status ||
      homeRoot
    )
      return;
    void readSuggestedRoot();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [actions, homeRoot, step, allowLocal]);

  const finishProvisioning = async (nodeDid: string) => {
    const next = await actions.readSnapshot();
    const nextDeployment = next.client?.deployments.find(
      (node) => node.nodeDid === nodeDid,
    );
    if (!nextDeployment)
      throw new Error("The initialized node is not available in the client snapshot.");
    if (avatar)
      await saveNodeAvatar(changeConfig, nextDeployment, avatar).catch(() => undefined);
    await refreshSnapshot();
    dispatch({
      type: "provisioned",
      at: Date.now(),
      client: `Connected securely to ${nextDeployment.label}`,
      name: nextDeployment.label,
    });
  };

  const createNode = async () => {
    const requestedName = nodeName.trim();
    if (!requestedName) return;
    if (!authority) {
      setAuthorityError(
        homeRoot
          ? "Choose and validate an existing directory."
          : "The user home directory is still being resolved.",
      );
      dispatch({ type: "wentBack" });
      return;
    }
    dispatch({ type: "begun", phase: "checking-managed-server" });
    let failedPhase: FailedPhase = "managed-server-error";
    try {
      if (actions.localServerOffers.start) {
        const status = await actions.startLocalServer(requestedName, authority);
        if (status.nodeName && status.nodeName !== requestedName) {
          void refreshSnapshot();
          throw new Error(
            `This computer already has a local node named ${status.nodeName}, so ${requestedName} was not created. Go back to continue with ${status.nodeName}.`,
          );
        }
        const confirmed: ManagedServerAuthorityInput | null =
          status.effectiveToolCeiling
            ? {
                toolCeiling: status.effectiveToolCeiling,
                toolRoot: status.effectiveToolRoot,
              }
            : null;
        if (!confirmed || !authoritiesEqual(confirmed, authority)) {
          throw new Error(
            "The managed runtime started with different authority than the reviewed settings.",
          );
        }
        dispatch({
          type: "reached",
          phase: "checking-managed-server",
          detail: ["managedServer", `${requestedName} is running`],
          startedDid: status.nodeDid,
        });
      }
      dispatch({ type: "reached", phase: "loading-configuration" });
      failedPhase = "configuration-error";
      const initialized = await initLocalRuntime(requestedName);
      dispatch({
        type: "reached",
        phase: "starting-client",
        detail: ["configuration", `Saved the connection to ${requestedName}`],
      });
      failedPhase = "client-error";
      await actions.commitLocalServerAutoStart(requestedName);
      await actions.enrollLocalServer();
      await actions.awaitLocalServerPairing();
      await finishProvisioning(initialized.nodeDid);
    } catch (e) {
      dispatch({ type: "failed", phase: failedPhase, error: setupErrorMessage(e) });
      await incompatibleHome?.adopt(e);
    } finally {
      dispatch({ type: "ended" });
    }
  };
  const enrol = async (submitted: string = address) => {
    const target = submitted.trim();
    const invite = parseRuntimeInvite(target);
    if (invite && !inviteReview) {
      setAddress(target);
      setInviteReview(invite);
      return;
    }
    if (invite?.expired) {
      dispatch({
        type: "failed",
        phase: "client-error",
        error: "This invitation has expired. Ask for a new invitation link.",
      });
      return;
    }
    dispatch({ type: "requesting" });
    try {
      const request = await actions.requestRuntimeAccess(target);
      setEnrollment(request);
      dispatch({ type: "requested" });
    } catch (e) {
      dispatch({ type: "failed", phase: "client-error", error: setupErrorMessage(e) });
    } finally {
      dispatch({ type: "ended" });
    }
  };
  const scanAndEnrol = async () => {
    let scanned: string | null;
    try {
      scanned = await scanNodeAddress();
    } catch (cause) {
      dispatch({
        type: "failed",
        phase: "client-error",
        error:
          cause instanceof CameraRefusedError
            ? cause.message
            : setupErrorMessage(
                cause,
                "The camera could not scan. Type the address instead.",
              ),
      });
      return;
    }
    if (scanned === null) return;
    setAddress(scanned);
    await enrol(scanned);
  };
  if (step === "enrollment" && enrollment) {
    return (
      <Enrollment
        enrollment={enrollment}
        onBack={() => {
          setEnrollment(null);
          dispatch({ type: "wentBack" });
        }}
        onRequested={setEnrollment}
        onDone={onDone}
      />
    );
  }
  if (step === "inference")
    return (
      <InferenceSetup
        purpose="onboarding"
        checkRuntime={initialStep === "inference"}
        onDone={onDone}
        nodeDid={nodeDid}
        onCancel={onCancel}
        provider={provider}
        onBack={
          initialStep === "inference" ? undefined : () => dispatch({ type: "wentBack" })
        }
      />
    );
  if (step === "welcome") {
    return (
      <Frame>
        <Mark className="mb-6 h-5 w-7 text-ink" />
        <Title
          note={
            localOnly
              ? "Start a node on this computer."
              : allowLocal
                ? "Start a node on this computer, or connect to a node that already runs."
                : "Connect this device to Gents running on your computer or server. Your agents and their history stay on that node."
          }
        >
          {allowLocal ? "Let’s get set up" : "Connect to your node"}
        </Title>
        {snapshot?.client?.deployments
          .filter(
            (node) =>
              node.runtimeConnection === "connected" &&
              (!allowLocal ||
                Boolean(
                  bootstrap?.savedRuntimes.some(
                    (peer) =>
                      peer.nodeDid === node.nodeDid &&
                      isSavedRemote(peer, bootstrap.initNodeDid),
                  ),
                )),
          )
          .map((node) => (
            <Button
              key={node.nodeDid}
              className="mb-3 w-full"
              variant="outline"
              disabled={busy}
              onClick={() => onDone(snapshot, node.nodeDid)}
            >
              <span className="truncate">Continue with {node.label}</span>
            </Button>
          ))}
        {!allowLocal && accessRequests && accessRequests.length > 0 && (
          <div className="mb-6 grid min-w-0 gap-2">
            <p className="text-sm text-muted-foreground">
              Saved access requests. If the administrator cannot find your request,
              enter the node address below to send it again.
            </p>
            {accessRequests.map((request) => (
              <Button
                key={request.requestId}
                className="min-w-0 w-full"
                variant="outline"
                disabled={busy}
                onClick={() => {
                  setEnrollment(request);
                  dispatch({ type: "requested" });
                }}
              >
                <span className="truncate">View request to {request.nodeDid}</span>
              </Button>
            ))}
          </div>
        )}
        <div className="grid gap-3">
          {allowLocal && (
            <Option
              disabled={busy}
              selected={where === "local"}
              onSelect={() => setWhere("local")}
              title="Local node"
              hint={
                existingHome
                  ? "Continue the node already on this computer."
                  : "Create a node that runs independently in the background."
              }
              icon={Server}
            >
              {unfinishedName ? (
                <div className="grid gap-2" data-testid="setup-unfinished-home">
                  <p className="text-sm font-medium text-heading">
                    An earlier setup on this computer didn’t finish.
                  </p>
                  <p className="text-sm text-muted-foreground">
                    A node home named {unfinishedName} was created at{" "}
                    <span className="font-mono break-all">{root}</span>, but it never
                    started.
                  </p>
                  <div className="flex flex-wrap gap-2">
                    <Button disabled={busy} onClick={() => void createNode()}>
                      Continue with {unfinishedName}
                    </Button>
                    <Button
                      variant="outline"
                      disabled={busy || !incompatibleHome?.canReset}
                      onClick={() => void incompatibleHome?.startOver()}
                    >
                      Start over with a new name
                    </Button>
                  </div>
                </div>
              ) : (
                <div className="flex items-center gap-4">
                  <AvatarRoll
                    rollId={NAMING}
                    name={nodeName}
                    avatar={avatar}
                    onChange={setAvatar}
                    disabled={busy}
                    className="ring-offset-raised"
                  />
                  <div className="min-w-0 flex-1">
                    <Field
                      label="Node name"
                      htmlFor="setup-node-name"
                      info={
                        <>
                          Its identity and data live in{" "}
                          <span className="font-mono break-all">{root}</span>. Your
                          operating system runs it as a background service: closing this
                          window or quitting Desktop leaves it running, and the menu
                          bar’s Stop Node stops it. Starting at login is a separate
                          setting.
                        </>
                      }
                    >
                      <Input
                        id="setup-node-name"
                        value={nodeName}
                        onChange={(event) => setName(event.target.value)}
                        readOnly={existingName !== null}
                        aria-readonly={existingName !== null}
                      />
                    </Field>
                  </div>
                </div>
              )}
              <p className="text-xs text-muted-foreground">
                Continuing connects this desktop and grants it access to the local node.
              </p>
              {homeRoot ? (
                <ManagedRuntimeAuthorityPicker
                  home={homeRoot}
                  toolCeiling={toolCeiling}
                  toolRoot={toolRoot}
                  onCeilingChange={setToolCeiling}
                  onRootChange={setSelectedDirectory}
                  validateRoot={actions.validateLocalServerRoot}
                  error={authorityError}
                  onError={setAuthorityError}
                />
              ) : (
                <div className="grid gap-2 text-sm text-muted-foreground">
                  {authorityError ? (
                    <>
                      <p role="alert" className="text-destructive">
                        {authorityError}
                      </p>
                      <Button
                        variant="outline"
                        onClick={() => {
                          setAuthorityError(null);
                          void readSuggestedRoot();
                        }}
                      >
                        Try again
                      </Button>
                    </>
                  ) : (
                    <p className="flex items-center gap-2">
                      <Spinner /> Resolving your home directory…
                    </p>
                  )}
                </div>
              )}
              <p className="break-all text-xs text-muted-foreground">
                Gents home:{" "}
                <span className="font-mono" title={root}>
                  {shortPath(root, { home })}
                </span>
              </p>
              {existingHome ? (
                <p className="text-xs text-muted-foreground">
                  Found an existing Gents home
                  {bootstrap?.initNodeName ? ` for ${bootstrap?.initNodeName}` : ""}.
                  Next keeps that identity, native service, and reviewed host authority.
                </p>
              ) : null}
            </Option>
          )}
          {!localOnly && (
            <Option
              disabled={busy}
              selected={where === "remote"}
              onSelect={() => setWhere("remote")}
              title="Remote connect"
              hint="Connect to an existing Gents node."
              icon={Wifi}
            >
              {inviteReview ? (
                <InvitationReview
                  invite={inviteReview}
                  onBack={() => setInviteReview(null)}
                />
              ) : (
                <form
                  className="grid min-w-0 gap-3"
                  onSubmit={(event) => {
                    event.preventDefault();
                    if (!busy && address.trim()) void enrol();
                  }}
                >
                  <Field label="Server address">
                    <Input
                      inputMode="url"
                      disabled={busy}
                      enterKeyHint="go"
                      autoCapitalize="none"
                      autoCorrect="off"
                      value={address}
                      onChange={(event) => {
                        setAddress(event.target.value);
                        setInviteReview(null);
                      }}
                      placeholder="https://your-node.example or gents://invite?…"
                    />
                  </Field>
                  <button type="submit" hidden />
                  {canScan && (
                    <Button
                      type="button"
                      variant="outline"
                      disabled={busy}
                      onClick={() => void scanAndEnrol()}
                    >
                      <QrCode /> Scan QR code
                    </Button>
                  )}
                  <p className="text-xs text-muted-foreground">
                    Enter the node’s server address or invitation link, or scan its QR
                    code. For a node on a computer, these are shown under the node’s Other
                    devices. The node’s administrator must approve this device’s access
                    request.
                  </p>
                </form>
              )}
            </Option>
          )}
        </div>
        {error ? (
          <p role="alert" className="mt-3 text-sm text-destructive">
            {error}
          </p>
        ) : null}
        <Nav
          onBack={onCancel}
          next={where === "local" ? createNode : () => void enrol()}
          nextLabel={where === "local" ? "Next" : inviteReview ? "Accept invitation" : "Request access"}
          busy={busy}
          disabled={
            where === "local"
              ? !nodeName.trim() || !authority || !homeRoot
              : inviteReview
                ? inviteReview.expired
              : !address.trim()
          }
        />
      </Frame>
    );
  }
  if (step === "starting") {
    const status = projectStartupLoadingStatus(phase, true);
    const done = provisionedAt !== null;
    const detail = {
      node: startupDetails.managedServer,
      connections: startupDetails.configuration,
      client: startupDetails.client,
    };
    return (
      <Frame>
        <StartupProgress
          title={status.title}
          doneTitle="Gents is ready"
          summary={
            readyName
              ? {
                  title:
                    where === "local"
                      ? `${readyName} is running`
                      : `Connected to ${readyName}`,
                  facts: [
                    ...(startedDid
                      ? [
                          {
                            label: "Identity",
                            value: shortDid(startedDid),
                            full: startedDid,
                          },
                        ]
                      : []),
                    ...(where === "local" ? [{ label: "Data", value: root }] : []),
                  ],
                }
              : undefined
          }
          steps={startupSteps(status, { remote: where !== "local" }).map((s) => ({
            ...s,
            state: done ? "complete" : s.state,
            detail: detail[s.key] ?? null,
          }))}
          failedLabel={status.currentLabel}
          done={done}
          wait={managedWait}
          waitTestId="setup-managed-server-wait"
          loginItemsTestId="setup-open-login-items"
          onOpenLoginItems={
            actions.localServerOffers.loginItems
              ? actions.openLocalServerLoginItems
              : undefined
          }
          error={error}
          diagnosticsHint={diagnosticsHint ?? bootstrap?.diagnosticsHint}
          actions={
            <Button variant="brand" onClick={() => dispatch({ type: "retried" })}>
              Try again
            </Button>
          }
          onFinished={() => setReadyShownAt(Date.now())}
          footer={
            <Button
              data-testid="setup-continue"
              variant="brand"
              onClick={() => dispatch({ type: "continued" })}
            >
              Continue <ArrowRight />
            </Button>
          }
        />
      </Frame>
    );
  }
  return null;
}

/** Waiting for a node to approve this device. An approval outranks a
    refusal read before it, and once the connection is ready the screen
    says so and continues by itself, as setting up a local node does. A
    declined request says so and offers a new one, which this screen then
    waits for. */
function Enrollment({
  enrollment,
  onBack,
  onRequested,
  onDone,
}: {
  enrollment: ClientAccessRequestView;
  onBack: () => void;
  onRequested: (request: ClientAccessRequestView) => void;
  onDone: (snapshot: DesktopClientSnapshot, nodeDid?: string) => void;
}) {
  const { stores, actions } = useApp();
  const { refreshSnapshot, reconnectNode, requestRuntimeAccess } = actions;
  const accessRequests = useAccessRequests();
  const snapshot = useStore(stores.client, (state) => state.snapshot);
  const active = accessRequests?.find(
    (request) => request.requestId === enrollment.requestId,
  );
  const target = snapshot?.client?.deployments.find(
    (deployment) => deployment.nodeDid === enrollment.nodeDid,
  );
  const [reaskedRequestId, setReaskedRequestId] = useState<string | null>(null);
  const ready = target?.runtimeConnection === "connected";
  const approved = active?.state === "approved";
  const observed = accessRequests != null;
  const awaitingReask = reaskedRequestId === enrollment.requestId && active == null;
  /* a request still loading or just sent again is waiting; once the list
     has loaded without it, a refusal surfaces so the user can ask again */
  const waiting = active?.state === "pending" || !observed || awaitingReask;
  const standing = accessStanding(active?.state, target?.runtimeConnection);
  /* a declined or revoked request waits for a new one, not for the node */
  const decided = standing === "declined" || standing === "revoked";
  /* the connection may still hold a refusal read before the approval landed;
     it is shown again if it outlasts APPROVAL_SETTLE_MS */
  const [approvalSettled, setApprovalSettled] = useState(false);
  useEffect(() => {
    setApprovalSettled(false);
    if (!approved) return;
    const timer = window.setTimeout(() => setApprovalSettled(true), APPROVAL_SETTLE_MS);
    return () => window.clearTimeout(timer);
  }, [approved]);
  /* a node refuses a device until it approves it, so a refusal says no
     access only once the request is no longer waiting */
  const activationError =
    standing === "revoked" ||
    (target?.runtimeConnection === "refused" &&
      !waiting &&
      (!approved || approvalSettled))
      ? NO_ACCESS
      : null;
  const label = target?.label ?? enrollment.nodeDid;
  const failure =
    standing === "declined" ? accessFailure(standing, label) : activationError;
  const address = target?.graphql;
  const [asking, setAsking] = useState(false);
  const [askError, setAskError] = useState<string | null>(null);
  const askAgain = async () => {
    if (!address) return;
    setAsking(true);
    setAskError(null);
    try {
      const next = await requestRuntimeAccess(address);
      setReaskedRequestId(next.requestId);
      onRequested(next);
    } catch (cause) {
      setAskError(setupErrorMessage(cause));
    } finally {
      setAsking(false);
    }
  };
  /* while waiting, the node is tried again every few seconds rather than
     after the connection's own backoff, so an approval shows at once; a
     declined or revoked request waits for a new one instead */
  const inFlight = useRef(false);
  useEffect(() => {
    if (ready || decided) return;
    const timer = window.setInterval(() => {
      if (inFlight.current) return;
      inFlight.current = true;
      void (async () => {
        try {
          await Promise.allSettled([
            reconnectNode?.(enrollment.nodeDid),
            refreshSnapshot(),
          ]);
        } finally {
          inFlight.current = false;
        }
      })();
    }, ACCESS_RECHECK_MS);
    return () => window.clearInterval(timer);
  }, [ready, decided, reconnectNode, refreshSnapshot, enrollment.nodeDid]);
  const finished = useRef(false);
  const finish = () => {
    const current = stores.client.getState().snapshot;
    if (finished.current) return;
    if (
      current?.client?.deployments.some(
        (deployment) =>
          deployment.nodeDid === enrollment.nodeDid &&
          deployment.runtimeConnection === "connected",
      )
    ) {
      finished.current = true;
      onDone(current, enrollment.nodeDid);
    }
  };
  const finishRef = useRef(finish);
  finishRef.current = finish;
  /* it continues by itself only when the connection becomes ready while
     this screen waits for it; one ready already is left to Continue */
  const readyAtOpen = useRef(ready);
  useEffect(() => {
    if (!ready || readyAtOpen.current) return;
    const timer = window.setTimeout(() => finishRef.current(), SETUP_COMPLETE_DWELL_MS);
    return () => window.clearTimeout(timer);
  }, [ready]);
  return (
    <Frame>
      <div role="status" aria-live="polite">
        {/* a failure is said once, by the alert below the title */}
        <Title
          note={
            ready
              ? `Your secure connection to ${label} is ready.`
              : failure
                ? undefined
                : approved
                  ? (target?.chatRefusal?.detail ??
                    "Approval received. Finishing your secure connection…")
                  : !observed
                    ? "Approval status is unavailable. Refresh to check again."
                    : active
                      ? "Ask the node’s administrator to approve this device."
                      : "This request is no longer listed. If the connection does not become ready, request access again."
          }
        >
          {ready
            ? "Connected to your node"
            : standing === "declined"
              ? "Access declined"
              : standing === "revoked"
                ? accessFailure(standing, label)
                : activationError
                  ? "Connection retrying"
                  : !observed
                    ? "Checking access"
                    : approved
                      ? "Connecting to your node"
                      : "Waiting for access"}
        </Title>
      </div>
      {!ready && failure && (
        <p role="alert" className="mb-4 break-words text-sm text-destructive">
          {failure}
        </p>
      )}
      {!ready && failure && address && (
        <Button
          className="mb-4"
          variant="outline"
          disabled={asking}
          onClick={() => void askAgain()}
        >
          {asking ? "Requesting…" : "Request access again"}
        </Button>
      )}
      {askError && (
        <p role="alert" className="mb-4 break-words text-sm text-destructive">
          {askError}
        </p>
      )}
      {!observed && (
        <Button variant="outline" onClick={() => void refreshSnapshot()}>
          Refresh status
        </Button>
      )}
      <div className="grid min-w-0 gap-3 text-sm">
        <p className="break-words">{label}</p>
        <details className="min-w-0 text-muted-foreground">
          <summary className="cursor-pointer">Connection details</summary>
          <dl className="mt-2 grid gap-2 break-all">
            <div>
              <dt>Node</dt>
              <dd>{enrollment.nodeDid}</dd>
            </div>
            <div>
              <dt>Request</dt>
              <dd>{enrollment.requestId}</dd>
            </div>
          </dl>
        </details>
      </div>
      {/* a declined or revoked request has no way on but a new request */}
      <Nav
        onBack={onBack}
        next={decided && !ready ? undefined : finish}
        nextLabel="Continue"
        disabled={!ready}
      />
    </Frame>
  );
}
