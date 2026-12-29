import { dateAndTime, useTimeFormat } from "@/ui/lib/times";
import { useCallback, useEffect, useState } from "react";
import { toast } from "sonner";
import { UserPlus } from "lucide-react";
import type { NodeReachView } from "@source-inc/gents-desktop-client";
import { Button } from "@gents/ui/components/button";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@gents/ui/components/select";
import { Spinner } from "@gents/ui/components/spinner";
import { Switch } from "@gents/ui/components/switch";
import { useApp } from "@/ui/app/AppContext";
import { errorText } from "@/lib/errorText";
import { parseRuntimeInvite, type RuntimeInvitePreview } from "@/lib/runtimeInvite";
import { CopyButton } from "@/ui/screens/sharing/parts";
import { NodeQrCode } from "./NodeQrCode";
import { Fact, Group, Row, StackedRow } from "./rows";

function nodeAddress(address: string, port: number) {
  return `http://${address.includes(":") ? `[${address}]` : address}:${port}`;
}

/** Lets phones and other computers on this computer's network reach the
    local node by its address. */
export function OtherDevices({ nodeDid }: { nodeDid: string }) {
  useTimeFormat();
  const { stores, actions } = useApp();
  const status = stores.localServer.use.status();
  const operating = stores.localServer.use.operation() !== null;
  const [reach, setReach] = useState<NodeReachView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [chosen, setChosen] = useState<string | null>(null);
  const [acting, setActing] = useState(false);
  const [issuedInvite, setInvite] = useState<RuntimeInvitePreview | null>(null);
  const [inviteError, setInviteError] = useState<string | null>(null);
  const [creatingInvite, setCreatingInvite] = useState(false);
  const busy = acting || operating;
  const offered = actions.localServerOffers.reach;

  const read = useCallback(async () => {
    try {
      setReach(await actions.readLocalServerReach());
      setError(null);
    } catch (cause) {
      setError(errorText(cause));
    }
  }, [actions]);
  useEffect(() => {
    if (offered) void read();
  }, [offered, read, status?.state]);
  useEffect(() => {
    if (!issuedInvite) return;
    const timer = setTimeout(
      () => {
        setInvite(null);
      },
      Math.max(0, Date.parse(issuedInvite.expiresAt) - Date.now()),
    );
    return () => clearTimeout(timer);
  }, [issuedInvite]);
  if (!offered) return null;

  const listening = reach?.listenAddress ?? null;
  const addresses = reach?.offered ?? [];
  const gone = listening !== null && !addresses.some((a) => a.address === listening);
  const selected = chosen ?? listening ?? addresses[0]?.address ?? null;
  const advertised = reach?.advertisedAddress ?? null;
  const phoneAddress =
    advertised ??
    (listening !== null && reach && !gone ? nodeAddress(listening, reach.port) : null);
  const invite = issuedInvite?.nodeDid === nodeDid ? issuedInvite : null;

  const apply = async (address: string | null) => {
    setActing(true);
    setError(null);
    setInvite(null);
    setInviteError(null);
    try {
      const next = await actions.setLocalServerReach(address);
      if (!next.pairingReady) await actions.awaitLocalServerPairing();
      await read();
      await actions.refreshSnapshot();
      toast(
        address
          ? "Other devices on this network can now connect"
          : "The node now accepts connections from this computer only",
      );
    } catch (cause) {
      await read();
      setError(errorText(cause));
    } finally {
      setActing(false);
    }
  };

  const createInvite = async () => {
    setCreatingInvite(true);
    setInviteError(null);
    try {
      const link = await actions.createRuntimeInvite(nodeDid);
      const issued = parseRuntimeInvite(link);
      if (issued?.nodeDid !== nodeDid || issued.expired) {
        setInviteError("Could not create a current invitation for this node.");
        return;
      }
      setInvite(issued);
    } catch (cause) {
      setInviteError(errorText(cause));
    } finally {
      setCreatingInvite(false);
    }
  };

  return (
    <Group title="Other devices">
      {advertised === null && (
        <Row
          label="Allow devices on this network"
          htmlFor="other-devices-switch"
          description={
            addresses.length === 0 && listening === null
              ? "This computer isn't on a private network, so other devices can't reach the node."
              : "Phones and other computers on the same network can ask to connect. Each one still needs your approval under Sharing. Changing this restarts the node."
          }
          error={
            error ??
            (gone
              ? `This computer no longer has ${listening}, so the node can't listen there. Choose another address or turn this off.`
              : null)
          }
        >
          <span className="flex items-center gap-2">
            {busy && <Spinner />}
            <Switch
              id="other-devices-switch"
              aria-label="Allow devices on this network"
              checked={listening !== null}
              disabled={busy || !reach || (listening === null && selected === null)}
              onCheckedChange={(on) => void apply(on ? selected : null)}
            />
          </span>
        </Row>
      )}
      {advertised === null && addresses.length > 1 && (
        <Row
          label="Network"
          description="The address other devices use. Pick the network your phone is on."
        >
          <Select
            items={addresses.map((a) => ({
              value: a.address,
              label: `${a.address} (${a.interface})`,
            }))}
            value={selected}
            disabled={busy}
            onValueChange={(next) => {
              if (!next) return;
              setChosen(next);
              if (listening !== null && next !== listening) void apply(next);
            }}
          >
            <SelectTrigger className="w-full md:w-72" aria-label="Network">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {addresses.map((a) => (
                <SelectItem key={a.address} value={a.address}>
                  {a.address} ({a.interface})
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </Row>
      )}
      {phoneAddress !== null && (
        <>
          <Row
            label="Connect a phone"
            description="In Gents on the phone, choose Remote connect and scan this code, or enter the address. Then approve the phone under Sharing."
          >
            <span className="flex flex-col items-center gap-2">
              <NodeQrCode address={phoneAddress} />
              <span className="flex items-center gap-1">
                <Fact mono>{phoneAddress}</Fact>
                <CopyButton text={phoneAddress} label="Copy node address" />
              </span>
            </span>
          </Row>
          <StackedRow
            label="Invite a device"
            description="Approving this device under Sharing gives it full node access, including all agents. The recipient can review the invitation before requesting access."
            error={inviteError}
          >
            {invite ? (
              <div className="grid min-w-0 gap-2">
                <span className="flex min-w-0 items-center gap-1">
                  <Fact mono title={invite.link}>
                    {invite.link}
                  </Fact>
                  <CopyButton text={invite.link} label="Copy invitation link" />
                </span>
                <div className="flex flex-wrap items-center gap-2">
                  <span className="text-xs text-muted-foreground">
                    Expires {dateAndTime(invite.expiresAt)}
                  </span>
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    disabled={busy || creatingInvite}
                    onClick={() => void createInvite()}
                  >
                    {creatingInvite ? <Spinner /> : <UserPlus />}
                    {creatingInvite ? "Creating…" : "New invitation"}
                  </Button>
                </div>
              </div>
            ) : (
              <Button
                type="button"
                variant="outline"
                className="w-fit"
                disabled={busy || creatingInvite}
                onClick={() => void createInvite()}
              >
                {creatingInvite ? <Spinner /> : <UserPlus />}
                {creatingInvite ? "Creating…" : "Create invitation"}
              </Button>
            )}
          </StackedRow>
        </>
      )}
    </Group>
  );
}
