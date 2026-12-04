import { useState } from "react";
import { DEFAULT_NODE_NAME } from "@source-inc/gents-desktop-fleet";
import { Button } from "@gents/ui/components/button";
import { Input } from "@gents/ui/components/input";
import { useApp } from "@/app/AppContext";
import { setupErrorMessage } from "../../../lib/setupErrors";
import { Field, Frame, Nav, Title } from "./parts";

export function SharedHomeSetup({
  onBack,
  startBackup,
}: {
  onBack: () => void;
  startBackup: (name: string, nodeDid: string) => Promise<true | void>;
}) {
  const { joinSharedHome } = useApp().api;
  const [name, setName] = useState(DEFAULT_NODE_NAME);
  const [accountDid, setAccountDid] = useState("");
  const [invitation, setInvitation] = useState("");
  const [candidateDid, setCandidateDid] = useState("");
  const [joined, setJoined] = useState<{ name: string; nodeDid: string } | null>(null);
  const [runningBackup, setRunningBackup] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  async function join() {
    if (!joinSharedHome || busy) return;
    setBusy(true);
    setError("");
    setCandidateDid("");
    try {
      const nodeName = name.trim();
      const nodeDid = await joinSharedHome(
        { invitation: invitation.trim(), accountDid: accountDid.trim(), nodeName },
        setCandidateDid,
      );
      setJoined({ name: nodeName, nodeDid });
      setInvitation("");
    } catch (cause) {
      setError(setupErrorMessage(cause));
    } finally {
      setBusy(false);
    }
  }

  async function start() {
    if (!joined || busy) return;
    setBusy(true);
    setError("");
    try {
      if (await startBackup(joined.name, joined.nodeDid)) setRunningBackup(true);
    } catch (cause) {
      setError(setupErrorMessage(cause));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Frame>
      <Title
        note={
          runningBackup
            ? "Vera is running on this device. Set up a local agent separately when you want to run agent work here."
            : joined
              ? "The backup is ready to start on this computer."
              : "Use the invitation and account DID from the active device."
        }
      >
        {runningBackup
          ? "Vera backup running"
          : joined
            ? "Shared home joined"
            : "Join a shared home"}
      </Title>
      {!joined && (
        <form
          className="grid gap-3"
          onSubmit={(event) => {
            event.preventDefault();
            void join();
          }}
        >
          <Field label="Device name">
            <Input
              value={name}
              onChange={(event) => setName(event.target.value)}
              disabled={busy}
              required
            />
          </Field>
          <Field label="Account DID">
            <Input
              value={accountDid}
              onChange={(event) => setAccountDid(event.target.value)}
              disabled={busy}
              required
              autoCapitalize="none"
              autoCorrect="off"
            />
          </Field>
          <Field label="Invitation">
            <Input
              value={invitation}
              onChange={(event) => setInvitation(event.target.value)}
              disabled={busy}
              required
              autoCapitalize="none"
              autoCorrect="off"
            />
          </Field>
          <button type="submit" hidden />
        </form>
      )}
      {!joined && candidateDid && (
        <p role="status" className="mt-3 break-all text-sm text-muted-foreground">
          On the active device, approve the request from {candidateDid}.
        </p>
      )}
      {error && (
        <p role="alert" className="mt-3 text-sm text-destructive">
          {error}
        </p>
      )}
      {runningBackup && (
        <Button className="mt-4" onClick={onBack}>
          Done
        </Button>
      )}
      {joined && !runningBackup && (
        <Button className="mt-4" disabled={busy} onClick={() => void start()}>
          Start backup
        </Button>
      )}
      {!joined && (
        <Nav
          onBack={busy ? undefined : onBack}
          next={join}
          nextLabel="Request to join"
          busy={busy}
          disabled={!name.trim() || !accountDid.trim() || !invitation.trim()}
        />
      )}
    </Frame>
  );
}
