import { useState } from "react";

import type { IncompatibleHome } from "../hooks/useIncompatibleHome";
import { Mark } from "../ui/app/Mark";

type IncompatibleHomeScreenProps = {
  home: IncompatibleHome;
  error: string | null;
};

const SCOPE_LABEL = {
  runtime: "Local node data",
  client: "Desktop app data",
} as const;

export function IncompatibleHomeScreen({ home, error }: IncompatibleHomeScreenProps) {
  const [confirmingDelete, setConfirmingDelete] = useState(false);
  const report = home.report;
  if (!report) return null;
  const location = report.managedHome ?? report.desktopHome ?? "this home";
  const clientReset = report.reason === "clientReset";
  /* a reset of a node beside the app finishes after Gents quits */
  const quits = home.fullReset && !clientReset;
  const older = report.stores.every((store) => store.older);
  const clientStateOnlyWithRuntime =
    report.managedHome !== null &&
    report.desktopHome !== null &&
    !report.stores.some((store) => store.scope === "client");
  const deletable = report.deleteConfirmation !== null;
  const unsafeKey = report.stores.some((store) => store.unsafeKey);
  const removesInstalledContent = report.deletePaths.some((path) =>
    /[\\/](packs|plugins)$/.test(path),
  );
  const pathList = (paths: string[], testId: string) => (
    <ul
      className="grid max-h-48 gap-1 overflow-y-auto rounded-lg border border-border/60 px-4 py-3 text-xs"
      aria-label="Files and folders this changes"
      data-testid={testId}
    >
      {paths.map((path) => (
        <li key={path}>
          <code className="break-all">{path}</code>
        </li>
      ))}
    </ul>
  );

  return (
    <section
      aria-labelledby="incompatible-home-title"
      className="viewport-frame grid place-items-center overflow-y-auto bg-background px-8 py-10 text-foreground"
      data-testid="incompatible-home"
    >
      <div className="grid w-full max-w-lg gap-6">
        <Mark className="h-5 w-7 text-ink" />
        {report.completed ? (
          <div className="grid gap-3" data-testid="incompatible-home-done">
            <h2
              id="incompatible-home-title"
              className="font-heading text-xl font-medium text-heading"
            >
              {clientReset
                ? "This app was reset"
                : report.disposition === "delete"
                  ? "Old home deleted"
                  : "Old home backed up"}
            </h2>
            {clientReset ? (
              <p className="text-sm">
                {report.backupPath ? (
                  <>
                    Its identity, nodes and history are in{" "}
                    <code
                      className="break-all"
                      data-testid="incompatible-home-backup-path"
                    >
                      {report.backupPath}
                    </code>
                    .{" "}
                  </>
                ) : null}
                Connect to a node to start again.
              </p>
            ) : report.backupPath ? (
              <p className="text-sm">
                Everything from the old home is in{" "}
                <code className="break-all" data-testid="incompatible-home-backup-path">
                  {report.backupPath}
                </code>
                . Gents will not read it again.
              </p>
            ) : (
              <p className="text-sm">The old home was permanently deleted.</p>
            )}
            {quits ? (
              <p className="text-sm">Quit and reopen Gents to set it up again.</p>
            ) : null}
            <button
              className="inline-flex h-8 w-fit items-center rounded-lg bg-brand px-3 text-sm font-medium text-brand-foreground"
              data-testid="incompatible-home-continue"
              disabled={home.busy}
              onClick={() => void (quits ? home.keep() : home.continueFresh())}
              type="button"
            >
              {quits
                ? "Quit Gents"
                : clientReset
                  ? "Connect to a node"
                  : "Set up Gents"}
            </button>
          </div>
        ) : (
          <div className="grid gap-4">
            <div className="grid gap-2">
              <h2
                id="incompatible-home-title"
                className="font-heading text-xl font-medium text-heading"
              >
                {clientReset
                  ? "Start fresh on this device"
                  : home.fullReset
                    ? "Reset Gents on this Mac"
                    : report.reason === "unfinishedSetup"
                      ? "An earlier setup didn’t finish"
                      : "This home needs a fresh start"}
              </h2>
              {clientReset ? (
                <p className="text-sm" data-testid="client-reset-summary">
                  Back up or delete this app&apos;s identity, its connections to nodes
                  and its history, and clear its browser storage. The nodes themselves
                  are not changed. Afterwards you connect to a node again, by address or
                  QR code.
                </p>
              ) : home.fullReset ? (
                <p className="text-sm">
                  Back up or delete this node’s data, the desktop app’s identity and
                  pairings, and its local service. Browser storage and caches are
                  cleared in both modes. Gents will close to finish the reset; reopen it
                  after the completion message.
                </p>
              ) : report.reason === "unfinishedSetup" ? (
                <p className="text-sm" data-testid="incompatible-home-unfinished">
                  This node home was created but never started, so nothing has been kept
                  in it. Back it up to start again under a new name; everything in it
                  moves to a dated backup and nothing is deleted.
                </p>
              ) : unsafeKey ? (
                <p className="text-sm" data-testid="incompatible-home-unsafe-key">
                  This home&apos;s keys were created by an older Gents version with
                  unsafe file permissions, so other users on this computer could read
                  them. Nothing in it has been changed. This release does not use a key
                  that may have been exposed; start fresh with a new identity.
                </p>
              ) : older ? (
                <p className="text-sm">
                  This home was created by an older Gents version, which this release
                  can&apos;t open or convert. Nothing in it has been changed. Back it up
                  or delete it to start fresh; nothing is carried over.
                </p>
              ) : (
                <p
                  className="text-sm"
                  data-testid="incompatible-home-different-version"
                >
                  This home was written by a different Gents version, possibly a newer
                  one, and this version can&apos;t open it. Nothing in it has been
                  changed. Use the version that wrote it, or back it up to start fresh.
                </p>
              )}
            </div>
            <ul
              className="grid gap-2 text-sm"
              aria-label="Stores this version cannot open"
            >
              {report.stores.map((store) => (
                <li
                  className="grid gap-1 rounded-lg border border-border/60 px-4 py-3"
                  key={`${store.scope}:${store.path}`}
                >
                  <span className="font-medium">{SCOPE_LABEL[store.scope]}</span>
                  <code className="break-all text-muted-foreground">{store.path}</code>
                </li>
              ))}
            </ul>
            {report.retainedPaths.length > 0 ? (
              <p
                className="text-sm text-muted-foreground"
                data-testid="incompatible-home-retained"
              >
                Other node homes inside it stay where they are:{" "}
                {report.retainedPaths.map((path) => (
                  <code className="block break-all" key={path}>
                    {path}
                  </code>
                ))}
              </p>
            ) : null}
            {confirmingDelete ? null : report.plannedPaths.length > 0 ? (
              <div className="grid gap-1 text-sm">
                <p>Starting fresh moves or deletes exactly these:</p>
                {pathList(report.plannedPaths, "incompatible-home-planned")}
              </div>
            ) : (
              <p className="text-sm" data-testid="incompatible-home-nothing-planned">
                No node or desktop app files were found to move or delete.
              </p>
            )}
            {report.browserPaths.length > 0 ? (
              <div className="grid gap-1 text-sm" data-testid="reset-browser-clear">
                <p>
                  Browser storage and caches are cleared permanently, including when you
                  choose Back up:
                </p>
                {pathList(report.browserPaths, "reset-browser-paths")}
              </div>
            ) : null}
            {quits && home.busy ? (
              <p role="status" className="text-sm">
                Closing Gents to finish the reset…
              </p>
            ) : null}
            {error ? <p className="text-sm text-destructive">{error}</p> : null}
            {confirmingDelete ? (
              <div
                className="grid gap-3 rounded-lg border border-destructive/40 p-3 text-sm"
                data-testid="incompatible-home-delete-confirmation"
              >
                <p>
                  Permanently delete the old home at{" "}
                  <code className="break-all">{location}</code>
                  {report.desktopHome && report.managedHome
                    ? " and the desktop app's data"
                    : ""}
                  ? This can&apos;t be undone.
                </p>
                {clientStateOnlyWithRuntime ? (
                  <p data-testid="incompatible-home-delete-client-note">
                    This also deletes this app&apos;s own identity key and its pairings
                    with remote nodes. Back up instead to keep them.
                  </p>
                ) : null}
                {removesInstalledContent ? (
                  <p data-testid="incompatible-home-delete-installed-note">
                    This also deletes the packs and plugins you installed for this node.
                  </p>
                ) : null}
                {pathList(report.deletePaths, "incompatible-home-delete-paths")}
                <div className="flex flex-wrap gap-2">
                  <button
                    className="inline-flex h-8 w-fit items-center rounded-lg bg-destructive px-3 text-sm font-medium text-destructive-foreground disabled:opacity-50"
                    data-testid="incompatible-home-delete-confirm"
                    disabled={home.busy}
                    onClick={() => void home.remove()}
                    type="button"
                  >
                    Delete permanently
                  </button>
                  <button
                    className="inline-flex h-8 w-fit items-center rounded-lg border border-border px-3 text-sm font-medium"
                    data-testid="incompatible-home-delete-cancel"
                    disabled={home.busy}
                    onClick={() => setConfirmingDelete(false)}
                    type="button"
                  >
                    Cancel
                  </button>
                </div>
              </div>
            ) : (
              <div className="grid gap-3">
                <div className="grid gap-2">
                  <button
                    className="inline-flex h-8 w-fit items-center rounded-lg bg-brand px-3 text-sm font-medium text-brand-foreground disabled:opacity-50"
                    data-testid="incompatible-home-backup"
                    disabled={home.busy}
                    onClick={() => void home.backUp()}
                    type="button"
                  >
                    Back up and start fresh
                  </button>
                  <p className="text-xs text-muted-foreground">
                    Moves the old home into a dated backup folder next to{" "}
                    <code className="break-all">{location}</code>. Nothing is imported.
                  </p>
                </div>
                <div className="flex flex-wrap gap-2">
                  {deletable ? (
                    <button
                      className="inline-flex h-8 w-fit items-center rounded-lg border border-destructive/60 px-3 text-sm font-medium text-destructive disabled:opacity-50"
                      data-testid="incompatible-home-delete"
                      disabled={home.busy}
                      onClick={() => setConfirmingDelete(true)}
                      type="button"
                    >
                      Delete and start fresh
                    </button>
                  ) : null}
                  <button
                    className="inline-flex h-8 w-fit items-center rounded-lg border border-border px-3 text-sm font-medium disabled:opacity-50"
                    data-testid="incompatible-home-keep"
                    disabled={home.busy}
                    onClick={() => (home.fullReset ? home.cancel() : void home.keep())}
                    type="button"
                  >
                    {home.fullReset ? "Cancel" : "Keep it and quit"}
                  </button>
                </div>
              </div>
            )}
          </div>
        )}
      </div>
    </section>
  );
}
