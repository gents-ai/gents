import { Fragment, useCallback, useEffect, useState } from "react";
import { Button } from "@gents/ui/components/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@gents/ui/components/dropdown-menu";
import { Input } from "@gents/ui/components/input";
import { Spinner } from "@gents/ui/components/spinner";
import { toast } from "sonner";
import type {
  InstalledPack,
  PackPluginSlot,
  PackSlotProfile,
  PackWireSources,
} from "@source-inc/gents-desktop-client";
import { useApp } from "@/ui/app/AppContext";
import { useWorkingNode } from "@/ui/hooks/useClient";
import { defaultAgentOf } from "@/ui/lib/agents";
import type { NodeView } from "@/hooks/fleetStore";
import { ChoiceRow } from "./editors";
import { Group, Row } from "./rows";
import { WirePackDialog, type WirePackDialogProps } from "./WirePackDialog";
import { RegistryPack } from "./RegistryPack";
import { errorText } from "@/lib/errorText";
import { href } from "@/ui/lib/router";
import { packContents } from "./packContents";
import { usePackActions } from "./usePackActions";
import { PackInstallReview } from "@/ui/screens/packs/PackInstallReview";
import { useRegistrySearch } from "./useRegistrySearch";
import { usePackInventory } from "@/ui/screens/packs/usePackInventory";
import type { InstalledPackList } from "@/ui/screens/packs/model";

const NO_SOURCES: PackWireSources = { plugins: [], target_packs: [] };

export function PacksPanel({ deployment }: { deployment: NodeView }) {
  const { local, listing, refresh } = usePackInventory(deployment);
  if (!local) return <InstalledRows deployment={deployment} listing={listing} />;
  return (
    <LocalPacksPanel
      deployment={deployment}
      listing={listing}
      refreshInventory={refresh}
    />
  );
}

function LocalPacksPanel({
  deployment,
  listing,
  refreshInventory,
}: {
  deployment: NodeView;
  listing: InstalledPackList;
  refreshInventory: () => Promise<void>;
}) {
  const { actions } = useApp();
  const working = useWorkingNode();
  const installed = listing.packs;
  const [account, setAccount] = useState<string | null>(null);
  /* the registry pack whose page is open under its line */
  const [opened, setOpened] = useState<string | null>(null);
  const [token, setToken] = useState("");
  const [slots, setSlots] = useState<PackPluginSlot[]>([]);
  const [profiles, setProfiles] = useState<PackSlotProfile[]>([]);
  const [sources, setSources] = useState<PackWireSources>(NO_SOURCES);
  const [wiring, setWiring] = useState<Omit<
    WirePackDialogProps,
    "agents" | "agent" | "onClose"
  > | null>(null);

  const refreshSettings = useCallback(async () => {
    try {
      const report = await actions.listPackPluginSlots();
      setSlots(report.plugins);
      setProfiles(report.profiles.filter((profile) => profile.usable));
    } catch (error) {
      setSlots([]);
      toast.error(errorText(error));
    }
    try {
      setSources(await actions.listPackWireSources());
    } catch (error) {
      setSources(NO_SOURCES);
      toast.error(errorText(error));
    }
    try {
      const me = await actions.readPackAccount();
      setAccount(me.account.username);
    } catch {
      setAccount(null);
    }
  }, [actions]);

  useEffect(() => {
    void refreshSettings();
  }, [refreshSettings]);
  async function refresh() {
    await refreshInventory();
    await refreshSettings();
  }
  const {
    busy,
    setBusy,
    install,
    update,
    remove,
    review,
    closeReview,
    installReviewed,
  } = usePackActions(refresh);
  const { query, setQuery, found, page, hasMore, searched, search } =
    useRegistrySearch();

  async function bindSlot(plugin: string, profile: string) {
    setBusy(plugin);
    try {
      await actions.bindPackPlugin(plugin, profile || null);
      await refresh();
    } catch (error) {
      toast.error(errorText(error));
    } finally {
      setBusy(null);
    }
  }

  async function signIn() {
    setBusy("account");
    try {
      await actions.signInToPackRegistry(token.trim());
      setToken("");
      await refresh();
    } catch (error) {
      toast.error(errorText(error));
    } finally {
      setBusy(null);
    }
  }

  async function signOut() {
    await actions
      .signOutOfPackRegistry()
      .catch((error) => toast.error(errorText(error)));
    await refresh();
  }

  /* one button a pack: a pack that ships several tools asks which one to
     enable, so its line does not repeat the same button per plugin */
  function enableFor(pack: string) {
    const plugins = sources.plugins.filter((p) => p.pack === pack).map((p) => p.plugin);
    if (plugins.length === 0) return null;
    if (plugins.length === 1) {
      const plugin = plugins[0]!;
      return (
        <Button
          size="sm"
          variant="outline"
          disabled={busy !== null}
          onClick={() => setWiring({ plugin, targetsFrom: [] })}
        >
          Enable for agent
        </Button>
      );
    }
    return (
      <DropdownMenu>
        <DropdownMenuTrigger
          render={<Button size="sm" variant="outline" disabled={busy !== null} />}
        >
          Enable for agent
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="w-auto min-w-40">
          {plugins.map((plugin) => (
            <DropdownMenuItem
              key={plugin}
              onClick={() => setWiring({ plugin, targetsFrom: [] })}
            >
              {plugin}
            </DropdownMenuItem>
          ))}
        </DropdownMenuContent>
      </DropdownMenu>
    );
  }

  return (
    <div>
      <PackInstallReview
        request={review}
        node={deployment}
        installed={installed}
        onCancel={closeReview}
        onInstall={installReviewed}
      />
      {wiring && (
        <WirePackDialog
          {...wiring}
          agents={deployment.agents}
          agent={defaultAgentOf(deployment)?.agentDid}
          onClose={(wired) => {
            setWiring(null);
            if (wired) void refresh();
          }}
        />
      )}
      <InstalledRows
        deployment={deployment}
        listing={listing}
        controls={(pack) => (
          <div className="flex gap-2">
            {enableFor(pack.pack)}
            {pack.outdated && (
              <Button
                size="sm"
                disabled={busy !== null}
                onClick={() => update(pack.pack)}
              >
                Update
              </Button>
            )}
            <Button
              size="sm"
              variant="outline"
              disabled={busy !== null}
              onClick={() => void remove(pack.pack, working)}
            >
              Remove
            </Button>
          </div>
        )}
      />

      {slots.length > 0 && (
        <Group title="Model calls">
          {slots.map((slot) => (
            <ChoiceRow
              key={slot.plugin}
              id={`slot-${slot.plugin}`}
              label={slot.plugin}
              description="Optional. Unset, the plugin runs without a model."
              value={slot.profile ?? ""}
              none="Not set"
              disabled={busy !== null}
              onChange={(profile) => void bindSlot(slot.plugin, profile)}
              items={profiles.map((profile) => ({
                value: profile.profile_id,
                label: profile.display_name || profile.model_name,
              }))}
            />
          ))}
        </Group>
      )}

      <Group title="Registry">
        <Row label="Search">
          <form
            className="flex items-center gap-2"
            onSubmit={(event) => {
              event.preventDefault();
              void search(1);
            }}
          >
            <Input
              type="search"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              placeholder="Packs and plugins"
              aria-label="Search the registry"
            />
          </form>
        </Row>
        {searched === null && (
          <Row label="Loading the registry…">
            <Spinner />
          </Row>
        )}
        {searched === false && found.length === 0 && (
          <Row
            label={query.trim() ? "No packs match" : "The registry has no packs yet"}
          >
            {null}
          </Row>
        )}
        {found.length > 0 && (
          /* one line a pack, in a box of its own height, so a long registry
             scrolls inside it rather than stretching the page */
          <ul
            aria-label="Registry packs"
            className="max-h-80 divide-y divide-border/40 overflow-y-auto"
          >
            {found.map((pack) => {
              const name = `${pack.namespace}/${pack.name}`;
              return (
                <RegistryPack
                  key={name}
                  pack={pack}
                  installed={installed?.some((p) => p.pack === name) ?? false}
                  installing={busy !== null}
                  onInstall={() => install(name)}
                  onKeyword={(word) => {
                    setOpened(null);
                    setQuery(word);
                  }}
                  open={opened === name}
                  onToggle={() => setOpened((was) => (was === name ? null : name))}
                />
              );
            })}
          </ul>
        )}
        {(page > 1 || hasMore) && (
          <Row label={`Page ${page}`}>
            <div className="flex gap-2">
              <Button
                size="sm"
                variant="outline"
                disabled={page === 1 || searched === true}
                onClick={() => search(page - 1)}
              >
                Previous
              </Button>
              <Button
                size="sm"
                variant="outline"
                disabled={!hasMore || searched === true}
                onClick={() => search(page + 1)}
              >
                Next
              </Button>
            </div>
          </Row>
        )}
      </Group>

      <Group title="Account">
        {account ? (
          <Row label={account} description="Signed in to the registry">
            <Button size="sm" variant="outline" onClick={signOut}>
              Sign out
            </Button>
          </Row>
        ) : (
          <Row label="Sign in" description="A token from your registry dashboard">
            <div className="flex items-center gap-2">
              <Input
                type="password"
                value={token}
                onChange={(event) => setToken(event.target.value)}
                placeholder="Registry token"
                aria-label="Registry token"
              />
              <Button disabled={!token.trim() || busy !== null} onClick={signIn}>
                Sign in
              </Button>
            </div>
          </Row>
        )}
      </Group>
    </div>
  );
}

function InstalledRows({
  deployment,
  listing: { packs: installed, unread },
  controls,
}: {
  deployment: NodeView;
  listing: InstalledPackList;
  controls?: (pack: InstalledPack) => React.ReactNode;
}) {
  return (
    <Group title="Installed">
      {installed === null && <Row label="Loading" />}
      {unread !== null && (
        <Row label="Couldn't read the installed packs" description={unread} />
      )}
      {unread === null && installed?.length === 0 && <Row label="No packs installed" />}
      {installed?.map((pack) => (
        <Row
          key={pack.pack}
          label={pack.pack}
          description={
            <>
              {pack.outdated ? (
                `${pack.installed}, ${pack.latest} available`
              ) : pack.error ? (
                <span title={pack.error}>
                  {pack.installed} · couldn't check for updates
                </span>
              ) : (
                pack.installed
              )}
              <PackAdds deployment={deployment} pack={pack.pack} />
            </>
          }
        >
          {controls?.(pack)}
        </Row>
      ))}
    </Group>
  );
}

/* what a pack installed, each kind linked to the section that lists it */
function PackAdds({ deployment, pack }: { deployment: NodeView; pack: string }) {
  const kinds = packContents(deployment, pack);
  if (!kinds.length) return null;
  return (
    <span className="block">
      Adds{" "}
      {kinds.map((kind, i) => (
        <Fragment key={kind.section}>
          {i > 0 && " · "}
          <a
            href={href({
              name: "agent",
              nodeDid: deployment.nodeDid,
              section: kind.section,
            })}
            className="text-foreground underline-offset-2 hover:underline"
          >
            {kind.count} {kind.count === 1 ? kind.one : kind.many}
          </a>
        </Fragment>
      ))}
    </span>
  );
}
