/* UX plugins for this desktop: what is loaded, from which door, and whether
   it is on. A toggle is live (no reload); Reload re-reads every runtime
   plugin from disk; Reveal opens the file. A row that failed shows why. */
import { useState } from "react";
import { Button } from "@gents/ui/components/button";
import { Switch } from "@gents/ui/components/switch";
import { toast } from "sonner";
import { revealInFolder } from "../../../lib/nativeShell";
import { revealInFolderLabel } from "../../../lib/shellPlatform";
import { listedOn, reloadRuntimeUxPlugins } from "@/contrib/runtime-door";
import {
  setUxPluginEnabled,
  uxDecisionKey,
  useUxDecisions,
  useUxPluginRecords,
  type UxPluginRecord,
} from "@/contrib/plugins-store";
import { href } from "@/lib/router";
import { PackGrouped } from "./ListDetail";
import { Group, Row } from "./rows";
import { toastFailure } from "@/lib/failure";

/* a pack's plugins sit under its header, which already says where they
   came from */
const DOOR_LABEL: Record<UxPluginRecord["door"], string | null> = {
  bundled: "Built in",
  dev: "Dev folder",
  pack: null,
  document: "Page on this node",
};

function describe(record: UxPluginRecord): string | undefined {
  const parts = [DOOR_LABEL[record.door], record.description].filter(Boolean);
  return parts.length > 0 ? parts.join(" · ") : undefined;
}

/* Plugins are the device's, listed from whichever node the window had
   selected, so a pack's link leads to the node its pages were listed on,
   which may not be the one this page is open on; none where that is not
   known or not one node. */
function packsOf(records: UxPluginRecord[]): string | null {
  const nodes = new Set(records.map(listedOn).filter((node) => node !== null));
  const [nodeDid] = nodes;
  return nodes.size === 1 && nodeDid
    ? href({ name: "agent", nodeDid, section: "packs" })
    : null;
}

export function UxPluginsPanel() {
  const records = useUxPluginRecords();
  const [busy, setBusy] = useState(false);
  const rows = Object.values(records).sort((a, b) => a.id.localeCompare(b.id));
  const reveal = revealInFolderLabel();

  async function reload() {
    setBusy(true);
    try {
      await reloadRuntimeUxPlugins();
      toast("UX plugins reloaded");
    } catch (error) {
      toastFailure("reload the plugins", error);
    } finally {
      setBusy(false);
    }
  }

  return (
    <div data-testid="ux-plugins-panel">
      <Group
        title="UX plugins"
        action={
          <Button
            size="sm"
            variant="outline"
            disabled={busy}
            onClick={() => void reload()}
          >
            Reload
          </Button>
        }
      >
        {rows.length === 0 && (
          <Row
            label="None loaded"
            description="Ask the Engineer for a page and it appears here. To add one by hand, drop a plugin.js into <home>/ux-plugins/<id>/ or install a pack that ships one, then Reload."
          />
        )}
        <PackGrouped
          section="ux-plugins"
          items={rows}
          packOf={(record) => record.pack}
          packsHref={packsOf}
          as="div"
          startsOpen={(entries) => entries.some((record) => record.status === "error")}
        >
          {(record) => (
            <Row
              key={record.id}
              label={
                <span className="flex items-center gap-2">
                  {record.name}
                  <span className="font-mono text-[10px] text-muted-foreground">
                    {record.id}
                  </span>
                </span>
              }
              description={describe(record)}
              error={record.status === "error" ? record.error : undefined}
            >
              <div
                className="flex items-center gap-2"
                data-testid={`ux-plugin-row-${record.id}`}
              >
                {record.file && reveal && (
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => void revealInFolder(record.file!).catch(() => {})}
                  >
                    {reveal}
                  </Button>
                )}
                <UxPluginSwitch record={record} />
              </div>
            </Row>
          )}
        </PackGrouped>
      </Group>
    </div>
  );
}

/** A plugin's on/off switch. The choice is this device's, applied live in
    every window; a plugin that failed can be switched only once chosen. */
export function UxPluginSwitch({ record }: { record: UxPluginRecord }) {
  const decisions = useUxDecisions();
  return (
    <Switch
      aria-label={`Enable ${record.name}`}
      checked={record.status === "loaded"}
      disabled={record.status === "error" && !(uxDecisionKey(record) in decisions)}
      onCheckedChange={(checked) =>
        void setUxPluginEnabled(record.id, checked).catch((error: unknown) =>
          toastFailure(`turn ${record.name} ${checked ? "on" : "off"}`, error),
        )
      }
    />
  );
}
