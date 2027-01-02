import { History } from "lucide-react";
import { runtimeConnectionBlocksAdmission } from "@source-inc/gents-desktop-client";
import { useShallow } from "zustand/react/shallow";
import { Button } from "@gents/ui/components/button";
import {
  Combobox,
  ComboboxCollection,
  ComboboxContent,
  ComboboxEmpty,
  ComboboxGroup,
  ComboboxInput,
  ComboboxItem,
  ComboboxList,
  ComboboxTrigger,
} from "@gents/ui/components/combobox";
import { cn } from "@gents/ui/lib/utils";
import { useHomeDid } from "@/ui/hooks/useClient";
import { useExclusivePopover } from "@/ui/hooks/useExclusivePopover";
import { useFleet } from "@/ui/hooks/useFleet";
import type { NodeView } from "@/hooks/fleetStore";
import { isLocalNode } from "@/ui/lib/firstRun";
import { useT } from "@/ui/lib/i18n";
import { fleetNodes } from "@/ui/lib/scope";
import { SEARCH_FIELD } from "@/ui/lib/textAssist";
import {
  preferences,
  useHiddenAgents,
  useHiddenNodes,
  useOpenOn,
} from "@/ui/preferences";
import { Group, Row, StackedRow } from "@/ui/screens/agent/rows";
import { NodeAvatar, nodeAvatarOf } from "@/ui/screens/AgentAvatar";
import { AppIdentityRow } from "./AppIdentityRow";
import { StartFreshRow } from "./StartFreshRow";

/* the choice that names no node: listed above the groups, and kept by any
   search, so the setting can always be cleared */
const LAST_USED = "";

/** The startup node, chosen from a searchable list: Last used on top, then
    this machine's node and the remote ones under their headings, each with
    its portrait and whether it answered, as the node switcher draws them. */
function StartupNodeRow({
  nodes,
  value,
  onChange,
  nameOf,
}: {
  nodes: readonly NodeView[];
  value: string | null;
  onChange: (nodeDid: string | null) => void;
  nameOf: (nodeDid: string) => string;
}) {
  const t = useT();
  const homeDid = useHomeDid();
  const popover = useExclusivePopover();
  const nodeOf = (nodeDid: string) => nodes.find((n) => n.nodeDid === nodeDid);
  /* a node chosen before it went away stays named, so the choice is visible */
  const gone = value && !nodeOf(value) ? [value] : [];
  const groups = [
    { value: "pinned", label: "", items: [LAST_USED] },
    {
      value: "local",
      label: t("settings.general.startupNode.local"),
      items: nodes.filter((n) => isLocalNode(n, homeDid)).map((n) => n.nodeDid),
    },
    {
      value: "remote",
      label: t("settings.general.startupNode.remote"),
      items: nodes.filter((n) => !isLocalNode(n, homeDid)).map((n) => n.nodeDid),
    },
    { value: "gone", label: "", items: gone },
  ].filter((g) => g.items.length > 0);
  const labelOf = (v: string) =>
    v === LAST_USED
      ? t("settings.general.startupNode.lastUsed")
      : nodeOf(v)
        ? nameOf(v)
        : t("settings.general.startupNode.notListed", { name: nameOf(v) });
  const mark = (v: string) => {
    if (v === LAST_USED)
      return (
        <span className="grid size-6 shrink-0 place-items-center text-muted-foreground">
          <History className="size-4" />
        </span>
      );
    const node = nodeOf(v);
    return (
      <span className="relative shrink-0">
        <NodeAvatar
          name={nameOf(v)}
          {...(node ? nodeAvatarOf(node) : {})}
          className="size-6"
        />
        {node && (
          <span
            aria-hidden
            className={cn(
              "absolute -end-0.5 -bottom-0.5 size-2 rounded-full border-2 border-popover",
              runtimeConnectionBlocksAdmission(node.runtimeConnection)
                ? "bg-border"
                : "bg-brand",
            )}
          />
        )}
      </span>
    );
  };
  return (
    <Row
      label={t("settings.general.startupNode")}
      description={t("settings.general.startupNode.description")}
      htmlFor="settings-open-on"
    >
      <Combobox
        items={groups}
        value={value ?? LAST_USED}
        onValueChange={(v) => {
          popover.onOpenChange(false);
          onChange(v ? String(v) : null);
        }}
        open={popover.open}
        onOpenChange={popover.onOpenChange}
        onOpenChangeComplete={popover.onOpenChangeComplete}
        itemToStringLabel={(v: string) => labelOf(v)}
        filter={(v: string, query: string) => {
          const q = query.trim().toLowerCase();
          return !q || v === LAST_USED || labelOf(v).toLowerCase().includes(q);
        }}
      >
        <ComboboxTrigger
          id="settings-open-on"
          className="flex h-9 w-72 min-w-0 items-center gap-2 rounded-2xl border border-transparent bg-input/50 px-3 text-sm whitespace-nowrap outline-none focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/30 max-md:w-full"
        >
          {value ? (
            <NodeAvatar
              name={nameOf(value)}
              {...(nodeOf(value) ? nodeAvatarOf(nodeOf(value)!) : {})}
              className="size-5"
            />
          ) : null}
          <span className="min-w-0 truncate">{labelOf(value ?? LAST_USED)}</span>
        </ComboboxTrigger>
        <ComboboxContent
          ref={popover.popupRef}
          aria-label={t("settings.general.startupNode.choose")}
          className="w-[22rem] min-w-[22rem] max-md:w-[calc(100vw-2rem)] max-md:min-w-0"
        >
          <ComboboxInput
            showTrigger={false}
            aria-label={t("settings.general.startupNode.search")}
            {...SEARCH_FIELD}
            placeholder={t("settings.general.startupNode.searchCount", {
              count: nodes.length,
            })}
          />
          <ComboboxEmpty>{t("settings.general.startupNode.none")}</ComboboxEmpty>
          <ComboboxList>
            {(group: (typeof groups)[number]) => (
              <ComboboxGroup
                key={group.value}
                items={group.items}
                aria-label={group.label || undefined}
              >
                {/* not the group's ComboboxLabel, which Base UI hides from
                    assistive technology; the group is named by aria-label */}
                {group.label && (
                  <div
                    aria-hidden
                    className="px-2 pt-2 pb-1 text-xs text-muted-foreground"
                  >
                    {group.label}
                  </div>
                )}
                <ComboboxCollection>
                  {(v: string) => (
                    <ComboboxItem key={v || "last-used"} value={v}>
                      <span className="flex min-w-0 flex-1 items-center gap-2.5">
                        {mark(v)}
                        <span className="min-w-0 truncate">{labelOf(v)}</span>
                      </span>
                    </ComboboxItem>
                  )}
                </ComboboxCollection>
              </ComboboxGroup>
            )}
          </ComboboxList>
        </ComboboxContent>
      </Combobox>
    </Row>
  );
}

/** The node the app starts on, what this device leaves out of the menus
    that offer nodes and agents (each with a way to show it again), and the
    identity nodes know this app by. */
export function NodesGroup() {
  const t = useT();
  const nodes = useFleet(useShallow(fleetNodes));
  const openOn = useOpenOn();
  const hiddenNodes = useHiddenNodes();
  const hiddenAgents = useHiddenAgents();
  const nodeOf = (nodeDid: string) => nodes.find((x) => x.nodeDid === nodeDid);
  const nameOf = (nodeDid: string) => {
    const n = nodeOf(nodeDid);
    /* a node no longer listed has only its DID's tail, as the nav shows it */
    return n
      ? (n.node.displayName ?? n.label)
      : t("settings.general.unnamedNode", { id: nodeDid.slice(-8) });
  };
  const agents = hiddenAgents.map((key) => {
    const at = key.indexOf(" ");
    const nodeDid = key.slice(0, at);
    const agentDid = key.slice(at + 1);
    const agent = nodes
      .find((n) => n.nodeDid === nodeDid)
      ?.agents.find((a) => a.agentDid === agentDid);
    return { key, nodeDid, agentDid, name: agent?.displayName ?? agentDid };
  });
  /* agents draw their node's portrait, since an agent has none of its own */
  const items = [
    ...hiddenNodes.map((nodeDid) => ({
      key: nodeDid,
      nodeDid,
      node: nodeOf(nodeDid),
      name: nameOf(nodeDid),
      kind: t("settings.general.hidden.node"),
      show: () => preferences.setNodeHidden(nodeDid, false),
    })),
    ...agents.map((a) => ({
      key: a.key,
      nodeDid: a.nodeDid,
      node: nodeOf(a.nodeDid),
      name: a.name,
      kind: t("settings.general.hidden.agent", { node: nameOf(a.nodeDid) }),
      show: () => preferences.setAgentHidden(a.nodeDid, a.agentDid, false),
    })),
  ];
  return (
    <Group title={t("settings.general.nodes")}>
      <StartupNodeRow
        nodes={nodes}
        value={openOn}
        onChange={(nodeDid) => preferences.setOpenOn(nodeDid)}
        nameOf={nameOf}
      />
      <StackedRow
        label={t("settings.general.hidden")}
        description={t(
          items.length === 0
            ? "settings.general.hidden.none"
            : "settings.general.hidden.description",
        )}
      >
        {items.length > 0 && (
          <ul
            aria-label={t("settings.general.hidden")}
            className="divide-y divide-border/60 rounded-xl border border-border/60"
          >
            {items.map((item) => (
              <li
                key={item.key}
                className="flex min-w-0 items-center gap-2.5 px-3 py-2"
              >
                <NodeAvatar
                  name={nameOf(item.nodeDid)}
                  {...(item.node ? nodeAvatarOf(item.node) : {})}
                  className="size-5"
                />
                <span className="min-w-0 truncate text-sm">{item.name}</span>
                <span className="min-w-0 truncate text-xs text-muted-foreground">
                  {item.kind}
                </span>
                <Button
                  variant="outline"
                  size="sm"
                  className="ms-auto shrink-0"
                  aria-label={t("settings.general.hidden.showNamed", {
                    name: item.name,
                  })}
                  onClick={item.show}
                >
                  {t("settings.general.hidden.show")}
                </Button>
              </li>
            ))}
          </ul>
        )}
      </StackedRow>
      <AppIdentityRow />
      <StartFreshRow />
    </Group>
  );
}
