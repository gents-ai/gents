/* Removing a pack whose plugins an agent's tools still select. The runtime
   refuses to retire a plugin a Tools document selects, after its other
   refusals, so Remove says who uses them and takes them out of each agent's
   tools only when that refusal is the one that stopped it. */
import { toast } from "sonner";
import type {
  PackInstallRefusal,
  PackWireSources,
} from "@source-inc/gents-desktop-client";
import type { NodeView } from "@/hooks/fleetStore";
import { agentName } from "@/ui/screens/behavior";
import { toolsUsers } from "@/ui/screens/agent/ToolsSummary";
import { packOrigin } from "@/ui/screens/agent/ListDetail";
import { ErrorDetail } from "@/ui/components/ErrorDetail";
import type { Question } from "@/ui/components/useQuestion";
import { shortName } from "./model";

/** One agent whose tools select some of a pack's plugins. */
export type PackUse = {
  agentDid: string;
  name: string;
  /** the plugins it selects, `<namespace>/<name>`, in its tools' order */
  plugins: string[];
};

/** The agents whose tools select any of `pack`'s plugins, as far as `node`
    shows them: each agent's context names its tools, which list the plugins
    it is offered. A tool set no agent uses selects nothing that matters, and
    one the pack installed goes with it, so neither is counted: taking the
    plugins out of the pack's own tool set would only edit what is about to
    be deleted, and the runtime then refuses the removal as an edit. */
export function packUses(
  node: NodeView,
  sources: PackWireSources,
  pack: string,
): PackUse[] {
  const shipped = new Set(
    sources.plugins.filter((p) => p.pack === pack).map((p) => p.plugin),
  );
  if (shipped.size === 0) return [];
  const uses = new Map<string, PackUse>();
  for (const tools of node.tools) {
    if (packOrigin(tools.tags ?? null) === pack) continue;
    const selected = (tools.integrations?.plugins ?? [])
      .map((ref) => ref.plugin)
      .filter((plugin) => shipped.has(plugin));
    if (selected.length === 0) continue;
    for (const agent of toolsUsers(node, tools.tools_id)) {
      const use = uses.get(agent.agentDid) ?? {
        agentDid: agent.agentDid,
        name: agent.displayName,
        plugins: [],
      };
      for (const plugin of selected)
        if (!use.plugins.includes(plugin)) use.plugins.push(plugin);
      uses.set(agent.agentDid, use);
    }
  }
  return [...uses.values()];
}

/** a plugin's tool, as the model is offered it: its name */
const toolName = (plugin: string) => shortName(plugin);

/** What Remove asks before it removes `pack`, naming the agents that use
    its tools and saying they come out of their tools first. */
export function removalQuestion(pack: string, uses: readonly PackUse[]): Question {
  const name = shortName(pack);
  const question = {
    title: `Remove ${name}?`,
    description: `This removes ${pack} and everything it installed.`,
    yes: `Remove ${name}`,
    no: `Keep ${name}`,
  };
  if (uses.length === 0) return question;
  const who = uses.map(
    ({ name: agent, plugins }) =>
      `${agent} uses ${plugins.length} ${plugins.length === 1 ? "tool" : "tools"} from ${name}: ${plugins.map(toolName).join(", ")}.`,
  );
  const whose = uses.length === 1 ? "its" : "their";
  return {
    ...question,
    description: `${question.description} ${who.join(" ")} Removing ${name} takes them out of ${whose} tools first.`,
  };
}

/* the runtime's refusal to retire a plugin a Tools document still selects,
   read from its words: no typed refusal reaches the desktop */
const STILL_SELECTED = /still selects it through Tools/;
const SELECTING_AGENT = /agent "([^"]+)"/g;

/** Whether the runtime refused the removal because an agent's tools still
    select one of the pack's plugins. */
export const stillSelected = (error: string) => STILL_SELECTED.test(error);

/** The plain words for a removal the runtime refused because an agent's
    tools still select the pack's plugins, naming the agents as `node` does;
    null for any other failure. */
export function refusedRemoval(
  pack: string,
  error: string,
  node: NodeView | null,
): string | null {
  if (!stillSelected(error)) return null;
  const agents = [
    ...new Set([...error.matchAll(SELECTING_AGENT)].map((m) => m[1]!)),
  ].map((did) => agentName(did, node));
  const name = shortName(pack);
  const [who, whose] =
    agents.length === 0
      ? ["an agent still uses", "that agent's"]
      : agents.length === 1
        ? [`${agents[0]} still uses`, `${agents[0]}'s`]
        : [`${joined(agents)} still use`, "their"];
  return `Couldn't remove ${name}: ${who} tools from it. Take them out of ${whose} tools, then remove ${name} again.`;
}

const joined = (names: readonly string[]) =>
  names.length <= 2
    ? names.join(" and ")
    : `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;

/** a failure in plain words, with the runtime's text under Details */
export function failedWithDetails(message: string, error: string) {
  toast.error(message, {
    description: <ErrorDetail error={error} />,
    duration: Infinity,
  });
}

/** What a stopped removal already took out of agents' tools; empty when it
    took out nothing. */
export function takenOut(uses: readonly PackUse[]): string {
  return uses
    .filter((use) => use.plugins.length > 0)
    .map(
      ({ name, plugins }) =>
        `${joined(plugins.map(toolName))} ${plugins.length === 1 ? "was" : "were"} taken out of ${name}'s tools.`,
    )
    .join(" ");
}

/** What an update or a removal asks when the runtime refused it because
    documents the pack installed were edited since: an update can replace
    them or leave them, a removal deletes them with the rest. */
export function editedQuestion(
  pack: string,
  { coordinate, named, unnamed }: PackInstallRefusal,
  doing: "update" | "remove",
): Question {
  const name = shortName(pack);
  const count = named.length + unnamed;
  const which =
    named.length === 0
      ? ""
      : `: ${joined(unnamed > 0 ? [...named, `${unnamed} more`] : named)}`;
  const many = count === 0 ? "some" : `${count}`;
  const edited = `You've edited ${many} ${count === 1 ? "document" : "documents"} from ${shortName(coordinate ?? pack)} since installing it${which}.`;
  const them = count === 1 ? "it" : "them";
  return doing === "update"
    ? {
        title: "Replace your edits?",
        description: `${edited} Updating ${name} can replace ${them} with the new version, or leave ${them} as you edited ${them}.`,
        yes: "Replace my edits",
        no: "Keep my edits",
      }
    : {
        title: "Delete your edits too?",
        description: `${edited} Removing ${name} deletes ${them} too.`,
        yes: "Delete and remove",
        no: `Keep ${name}`,
      };
}
