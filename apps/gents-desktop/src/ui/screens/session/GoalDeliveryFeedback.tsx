import { useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { Button } from "@gents/ui/components/button";
import { errorWords } from "../../../lib/reasonText";
import { Notice } from "../../components/Notice";
import { useApp } from "@/app/AppContext";
import { workspace } from "@/app/workspace";
import { navigate } from "@/lib/router";
import { runtimeName } from "../../../hooks/chatDelivery";
import {
  goalDraftCommand,
  goalDraftsFor,
  loadGoalDrafts,
  type GoalDraft,
} from "../../../hooks/goalDrafts";

function description(draft: GoalDraft) {
  try {
    const action = goalDraftCommand(draft).action;
    if (action.kind === "create" || action.kind === "edit") return action.objective;
    return {
      pause: "Pause the Goal",
      resume: "Resume the Goal",
      stop: "Remove the Goal",
    }[action.kind];
  } catch {
    return "The original input is unavailable. Checking delivery can still recover its outcome.";
  }
}

export function GoalDeliveryFeedback() {
  const { stores } = useApp();
  const snapshot = stores.client.use.snapshot();
  const nodeDid = stores.selection.use.nodeDid();
  const sessionId = stores.selection.use.sessionId();
  const entries = stores.chat.use.goalDrafts();
  const readError = stores.chat.use.goalDraftError();
  const sending = stores.chat.use.sending();
  const commands = stores.chat.use.goalCommandsInFlight();
  const clientDid = snapshot?.client?.clientDid ?? null;
  useEffect(() => {
    const reload = () => stores.chat.setState(loadGoalDrafts());
    window.addEventListener("storage", reload);
    return () => window.removeEventListener("storage", reload);
  }, [stores.chat]);
  const drafts = goalDraftsFor(entries, clientDid, nodeDid, sessionId);
  return (
    <>
      {readError && (
        <p role="alert" className="mt-2 text-xs text-destructive">
          {readError}
        </p>
      )}
      {drafts.map((draft) => (
        <SavedGoal
          key={draft.commandId}
          draft={draft}
          disabled={sending || commands.has(draft.commandId)}
          submitting={commands.has(draft.commandId)}
        />
      ))}
    </>
  );
}

function SavedGoal({
  draft,
  disabled,
  submitting,
}: {
  draft: GoalDraft;
  disabled: boolean;
  submitting: boolean;
}) {
  const { actions, stores } = useApp();
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const snapshot = stores.client.use.snapshot();
  const lastChecked = useRef<typeof snapshot | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    if (
      !draft.locallyRetained ||
      disabled ||
      busy ||
      snapshot?.client?.deployments.find((node) => node.nodeDid === draft.nodeDid)
        ?.runtimeConnection !== "connected"
    )
      return;
    if (lastChecked.current === snapshot) return;
    lastChecked.current = snapshot;
    void actions
      .recoverGoalChange(draft.commandId, false, () => mounted.current)
      .catch(() => {});
  }, [
    actions,
    snapshot,
    draft.commandId,
    draft.nodeDid,
    draft.locallyRetained,
    disabled,
    busy,
  ]);
  const [error, setError] = useState("");
  async function recover(resume: boolean) {
    if (busy || disabled) return;
    const intent = actions.captureComposeIntent();
    setBusy(true);
    setError("");
    try {
      const result = await actions.recoverGoalChange(
        draft.commandId,
        resume,
        () => mounted.current,
      );
      if (!mounted.current) return;
      if (!result && !draft.locallyRetained)
        setError(
          "This change is not confirmed yet. Check again or resume the saved change.",
        );
      else if (
        result &&
        actions.acceptsComposeIntent(intent) &&
        stores.selection.getState().sessionId === result.sessionId &&
        draft.selectedSessionId === null
      ) {
        workspace.adoptNewSessionDock(result.sessionId);
        navigate({ name: "session", sessionId: result.sessionId });
      }
    } catch (error) {
      if (mounted.current)
        setError(error instanceof Error ? error.message : String(error));
    } finally {
      if (mounted.current) setBusy(false);
    }
  }
  async function dismiss() {
    if (busy || disabled) return;
    setBusy(true);
    setError("");
    try {
      const { unasked } = await actions.dismissGoalChange(draft.commandId);
      if (unasked)
        toast.info(
          `Taken back. If it had already reached ${runtimeName(stores, draft.nodeDid)}, it will still take effect there.`,
        );
    } catch (error) {
      if (mounted.current)
        setError(error instanceof Error ? error.message : String(error));
    } finally {
      if (mounted.current) setBusy(false);
    }
  }
  const refusal = draft.rejection?.reason ?? draft.refusal;
  return (
    <Notice
      tone={refusal ? "destructive" : "info"}
      role="status"
      aria-label="Saved Goal change"
      className="mt-2"
      title={
        refusal
          ? "The goal change wasn't applied"
          : draft.result
            ? "Goal change saved"
            : busy
              ? "Checking the saved goal change…"
              : submitting
                ? "Saving the goal change…"
                : draft.locallyRetained
                  ? "Goal saved on this device; waiting for the runtime"
                  : "Goal change awaiting confirmation"
      }
      details={description(draft)}
      detailsText
      detailsLabel="Saved change"
      actions={
        <>
          <Button
            variant="outline"
            size="sm"
            disabled={busy || disabled}
            onClick={() => void recover(false)}
          >
            {busy ? "Checking…" : "Check goal delivery"}
          </Button>
          {refusal ? (
            <Button
              variant="ghost"
              size="sm"
              disabled={busy || disabled}
              onClick={() => void dismiss()}
            >
              {draft.rejection ? "Dismiss saved change" : "Discard saved change"}
            </Button>
          ) : (
            !draft.result &&
            !draft.locallyRetained && (
              <Button
                variant="ghost"
                size="sm"
                disabled={busy || disabled}
                onClick={() => void recover(true)}
              >
                Resume saved goal change
              </Button>
            )
          )}
        </>
      }
    >
      {(refusal || error) && (
        <p role="alert" tabIndex={0} className="text-destructive">
          {errorWords(draft.rejection?.reason || error || draft.refusal!)}
        </p>
      )}
    </Notice>
  );
}
