import type { ManagedServerStatus } from "@source-inc/gents-desktop-client";

import type { ManagedServerWait } from "./managedServerStartup";
import { DEFAULT_NODE_NAME } from "@source-inc/gents-desktop-fleet";
import { errorText } from "./errorText";

type Unlisten = () => void;
type Listen = (event: string, handler: () => void) => Promise<Unlisten>;

export const MANAGED_SERVER_TRAY_START_EVENT = "desktop://managed-server-tray-start";
export const MANAGED_SERVER_TRAY_STOP_EVENT = "desktop://managed-server-tray-stop";

export type TrayServer = {
  readStatus: () => Promise<ManagedServerStatus>;
  start: (nodeName: string) => Promise<ManagedServerStatus>;
  stop: () => Promise<ManagedServerStatus>;
  offers: { start: boolean; stop: boolean };
  watchWait: (listener: (wait: ManagedServerWait | null) => void) => Unlisten;
};

export function installManagedServerTrayListeners(
  server: TrayServer,
  listen: Listen,
  reportError: (message: string) => void,
  showSetup: () => Promise<void> = async () => {},
  onWait: (wait: ManagedServerWait | null) => void = () => {},
): Unlisten {
  let cancelled = false;
  const cleanups: Unlisten[] = [];

  const register = (event: string, action: () => Promise<unknown>) => {
    void listen(event, () => {
      const unwatch = server.watchWait(onWait);
      void action()
        .catch((cause) => {
          reportError(errorText(cause));
        })
        .finally(() => {
          unwatch();
          onWait(null);
        });
    })
      .then((cleanup) => {
        if (cancelled) cleanup();
        else cleanups.push(cleanup);
      })
      .catch((cause) => {
        reportError(`Could not register the node menu command: ${errorText(cause)}`);
      });
  };

  register(MANAGED_SERVER_TRAY_START_EVENT, async () => {
    const current = await server.readStatus();
    if (!current.effectiveToolCeiling) {
      await showSetup();
      throw new Error(
        "Complete local node setup to review host access before starting the node.",
      );
    }
    if (!server.offers.start)
      throw new Error("Start Node is unavailable in this build.");
    await server.start(current.nodeName?.trim() || DEFAULT_NODE_NAME);
  });
  register(MANAGED_SERVER_TRAY_STOP_EVENT, async () => {
    const current = await server.readStatus();
    if (current.state === "external") {
      throw new Error(
        "This node was started outside the managed service. Stop that gents server process directly.",
      );
    }
    if (!server.offers.stop) throw new Error("Stop Node is unavailable in this build.");
    await server.stop();
  });

  return () => {
    cancelled = true;
    cleanups.splice(0).forEach((cleanup) => cleanup());
  };
}
