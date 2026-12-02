/* Enable a plugin for one agent. The preview is the writer's own report for
   the chosen agent, so what is shown here is what Enable writes. */
import { useEffect, useState } from "react";
import { Button } from "@gents/ui/components/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@gents/ui/components/dialog";
import { Field, FieldError, FieldLabel } from "@gents/ui/components/field";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@gents/ui/components/select";
import type {
  AgentView,
  PackWireEntry,
  WirePolicyWarning,
} from "@source-inc/gents-desktop-client";
import { useApp } from "@/app/AppContext";
import { useCopied } from "@/lib/clipboard";

export type WirePackDialogProps = {
  /** the plugin to wire, `<namespace>/<name>` */
  plugin: string;
  /** all plugins shipped by the pack, when it ships more than one */
  plugins?: string[];
  agents: AgentView[];
  /** the agent the select starts on */
  agent?: string;
  /** content packs whose AgentTargets join the job block */
  targetsFrom: string[];
  onClose: (wired: boolean) => void;
};

const message = (error: unknown) =>
  error instanceof Error ? error.message : String(error);

/* The runtime won't pin a plugin through GraphQL while it serves the node's
   home, because the commit's outcome could be unknown; its refusal names
   the command to run with the node stopped. */
const WHILE_RUNNING = "cannot publish a plugin pin through GraphQL";
export const refusedWhileRunning = (error: string) =>
  error.includes(WHILE_RUNNING) ? (error.match(/`([^`]+)`/)?.[1] ?? null) : undefined;

const shellArgument = (value: string) => `'${value.replace(/'/g, "'\\''")}'`;
const wireCommand = (plugin: string, agent: string, targetsFrom: string[]) =>
  [
    "gents config pack wire",
    shellArgument(plugin),
    "--agent",
    shellArgument(agent),
    ...targetsFrom.flatMap((target) => ["--targets-from", shellArgument(target)]),
    "--home 'NODE_HOME'",
  ].join(" ");

export function WirePackDialog({
  plugin,
  plugins,
  agents,
  agent,
  targetsFrom,
  onClose,
}: WirePackDialogProps) {
  const { actions } = useApp();
  const pluginChoices = plugins?.length ? Array.from(new Set(plugins)) : [plugin];
  const [selectedPlugin, setSelectedPlugin] = useState(
    pluginChoices.includes(plugin) ? plugin : pluginChoices[0],
  );
  const [agentDid, setAgentDid] = useState(agent ?? agents[0]?.agentDid ?? "");
  const [preview, setPreview] = useState<PackWireEntry | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [refused, setRefused] = useState(false);
  const [busy, setBusy] = useState(false);
  const request = {
    plugin: selectedPlugin,
    agent: agentDid,
    targetsFrom,
    remove: false,
  };

  useEffect(() => {
    if (!agentDid) return;
    let current = true;
    setPreview(null);
    setError(null);
    setRefused(false);
    actions
      .wirePack({ ...request, preview: true })
      .then((result) => current && setPreview(result))
      .catch((e) => current && setError(message(e)));
    return () => {
      current = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [actions, selectedPlugin, agentDid, targetsFrom.join("\n")]);

  async function confirm() {
    setBusy(true);
    setError(null);
    try {
      await actions.wirePack({ ...request, preview: false });
      onClose(true);
    } catch (e) {
      const text = message(e);
      if (refusedWhileRunning(text) !== undefined) {
        setRefused(true);
      } else setError(text);
      setBusy(false);
    }
  }

  const planned = preview && !preview.skipped ? preview : null;
  const job = planned?.report.job;
  return (
    <Dialog open onOpenChange={(open) => !open && onClose(false)}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>Enable {selectedPlugin} for an agent</DialogTitle>
          <DialogDescription>Nothing is written until you enable it.</DialogDescription>
        </DialogHeader>
        <div className="grid gap-4">
          {pluginChoices.length > 1 && (
            <Field>
              <FieldLabel htmlFor="wire-plugin">Plugin</FieldLabel>
              <Select
                items={pluginChoices.map((name) => ({
                  value: name,
                  label: name,
                }))}
                value={selectedPlugin}
                onValueChange={(v) => v && setSelectedPlugin(v)}
              >
                <SelectTrigger id="wire-plugin" className="w-full">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {pluginChoices.map((name) => (
                    <SelectItem key={name} value={name}>
                      {name}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
          )}
          <Field>
            <FieldLabel htmlFor="wire-agent">Agent</FieldLabel>
            <Select
              items={agents.map((a) => ({
                value: a.agentDid,
                label: a.displayName,
              }))}
              value={agentDid}
              onValueChange={(v) => v && setAgentDid(v)}
            >
              <SelectTrigger id="wire-agent" className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {agents.map((a) => (
                  <SelectItem key={a.agentDid} value={a.agentDid}>
                    {a.displayName}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </Field>
          {preview?.skipped && (
            <div role="status" className="grid gap-1 text-sm">
              <p>
                {preview.plugin} can’t be enabled for this agent yet: its pack creates
                the agent “{preview.slot}” when it is installed.
              </p>
              <p>Install the pack first, then enable {preview.plugin} here.</p>
            </div>
          )}
          {planned && (
            <ul className="grid gap-1 text-sm">
              {job ? (
                <>
                  <li>Targets: {job.agent_targets.join(", ")}</li>
                  <li>Max spawns: {job.max_spawns}</li>
                  <li>Max live: {job.max_live}</li>
                  <li>Dynamic scripts: {job.policy.dynamic}</li>
                  <li>
                    Dynamic targets: {job.policy.dynamic_targets.join(", ") || "none"}
                  </li>
                  <li>
                    Trusted packs: {job.policy.trusted_packs.join(", ") || "none"}
                  </li>
                </>
              ) : (
                planned.report.next_call && <li>{planned.report.next_call}</li>
              )}
              {planned.authority && <li>Authority: {planned.authority}</li>}
              {planned.report.policy_warnings.map((warning) => (
                <li
                  key={`${warning.plugin}:${warning.code}`}
                  data-testid="wire-policy-warning"
                >
                  {keptPolicy(warning)}
                </li>
              ))}
              {planned.report.warnings.map((warning) => (
                <li key={warning}>{warning}</li>
              ))}
            </ul>
          )}
          {refused ? (
            <Refusal
              plugin={selectedPlugin}
              command={wireCommand(selectedPlugin, agentDid, targetsFrom)}
            />
          ) : (
            error && (
              <FieldError className="[overflow-wrap:anywhere]">{error}</FieldError>
            )
          )}
        </div>
        <DialogFooter>
          <Button variant="ghost" onClick={() => onClose(false)}>
            Cancel
          </Button>
          <Button
            variant="brand"
            disabled={busy || !planned || refused}
            onClick={() => void confirm()}
          >
            Enable
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

const policyText = (policy: WirePolicyWarning["kept"]) =>
  `${policy.dynamic}${
    policy.dynamic_targets.length ? ` for ${policy.dynamic_targets.join(", ")}` : ""
  }`;

/* what wiring kept of the agent's own dynamic-script setting, in words a
   person acts on: wiring never changes it */
export const keptPolicy = (warning: WirePolicyWarning) => {
  const change = `To change it, edit the job settings of ${warning.plugin} in the agent’s tools (${warning.tools_id}).`;
  if (warning.code === "dynamic_run_repinned")
    return `Dynamic scripts of the new version of ${warning.plugin} run, as you set for the version before (${policyText(warning.kept)}). ${change}`;
  const asked = warning.requested
    ? ` The pack asks for ${policyText(warning.requested)}.`
    : "";
  return `Your dynamic-script setting is kept: ${policyText(warning.kept)}.${asked} ${change}`;
};

/* why Enable can't work on a running node yet, with the command to run once
   it's stopped */
function Refusal({ plugin, command }: { plugin: string; command: string }) {
  const { copied, copy } = useCopied();
  return (
    <div role="alert" className="grid gap-2 rounded-xl bg-raised/50 p-3 text-sm">
      <p>
        {plugin} can’t be enabled from the app while this node is running yet. Until it
        can, stop the node, replace NODE_HOME with its home directory, then run this in
        a POSIX shell:
      </p>
      <div className="relative">
        <pre className="rounded-lg bg-background/70 p-2.5 pr-16 font-mono text-xs break-all whitespace-pre-wrap">
          {command}
        </pre>
        <button
          type="button"
          onClick={() => copy(command)}
          className="absolute top-1.5 right-2 rounded-md px-2 py-1 text-xs text-muted-foreground hover:text-foreground"
        >
          {copied ? "Copied" : "Copy"}
        </button>
      </div>
    </div>
  );
}
