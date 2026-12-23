/* UX plugins for this desktop: what is loaded, from which door, and whether
   it is on. A toggle is live (no reload); Reload re-reads every runtime
   plugin from disk; Reveal opens the file. A row that failed shows why. */
import { useState } from "react";
import { Button } from "@gents/ui/components/button";
import { Switch } from "@gents/ui/components/switch";
import { toast } from "sonner";
import { revealInFolder } from "../../../lib/nativeShell";
import { revealInFolderLabel } from "../../../lib/shellPlatform";
import { reloadRuntimeUxPlugins } from "@/contrib/runtime-door";
import {
  setUxPluginEnabled,
  uxDecisionKey,
  useUxDecisions,
  useUxPluginRecords,
  type UxPluginRecord,
} from "@/contrib/plugins-store";
import { href } from "@/lib/router";
import type { NodeView } from "../../../hooks/fleetStore";
import { PackGrouped } from "./ListDetail";
import { Group, Row } from "./rows";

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

export function UxPluginsPanel({ deployment }: { deployment: NodeView }) {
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
      toast.error(error instanceof Error ? error.message : String(error));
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
          packsHref={href({
            name: "agent",
            nodeDid: deployment.nodeDid,
            section: "packs",
          })}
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
          toast.error(error instanceof Error ? error.message : String(error)),
        )
      }
    />
  );
}
