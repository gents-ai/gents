import type { NodeView } from "@/hooks/fleetStore";
import { useMemo, type ComponentType, type ReactNode } from "react";
import { Puzzle } from "lucide-react";
import { ContribBoundary, ContribRender } from "@/ui/contrib/react/boundary";
import { useContributions } from "@/ui/contrib/react/use-contributions";
import { AGENT_SECTIONS_AREA, type AgentSectionData } from "@/ui/contrib/types";
import type { FlagId } from "@/ui/lib/flags";
import { isOn, usePreferences } from "@/ui/preferences";
import { SHARING_SECTION } from "@/ui/lib/sharingSection";
import { SECTION_ICONS } from "./sectionIcons";
import { AgentPanel } from "./AgentPanel";
import { AllowedFoldersPanel } from "./AllowedFoldersPanel";
import { AgentsPanel } from "./BehaviorsPanel";
import { ContextsPanel } from "./ContextsPanel";
import { EventSourcesPanel } from "./EventSourcesPanel";
import { InferencePanel } from "./InferencePanel";
import { PacksPanel } from "./PacksPanel";
import { ProfilesPanel } from "./ProfilesPanel";
import { SchedulesPanel } from "./SchedulesPanel";
import { SharingPanel } from "./SharingPanel";
import { SkillsPanel } from "./SkillsPanel";
import { TasksPanel } from "./TasksPanel";
import { ToolServicesPanel } from "./ToolServicesPanel";
import { ToolsPanel } from "./ToolsPanel";
import { TriggersPanel } from "./TriggersPanel";
import { UxPluginsPanel } from "./UxPluginsPanel";
import { WorkflowsPanel } from "./WorkflowsPanel";

export type SectionPanelProps = {
  deployment: NodeView;
  item?: string;
};

type Listed = {
  group: string;
  label: string;
  icon: ComponentType<{ className?: string }>;
  count?: (deployment: NodeView) => number;
};

export type AgentSection = {
  id: string;
  Panel: ComponentType<SectionPanelProps>;
  /** the experimental feature it shows behind */
  flag?: FlagId;
} & (Listed | { under: string });

export const isListed = (section: AgentSection): section is AgentSection & Listed =>
  !("under" in section);

export const SECTIONS: AgentSection[] = [
  {
    group: "Configure",
    id: "agent",
    label: "Node",
    icon: SECTION_ICONS.agent,
    Panel: AgentPanel,
  },
  {
    group: "Configure",
    id: "agents",
    label: "Agents",
    icon: SECTION_ICONS.agents,
    count: (d) => d.agents.length,
    Panel: ({ deployment, item }) => (
      <AgentsPanel deployment={deployment} agentDid={item} />
    ),
  },
  { id: "contexts", under: "agents", Panel: ContextsPanel },
  {
    group: "Configure",
    id: "skills",
    label: "Skills",
    icon: SECTION_ICONS.skills,
    count: (d) => d.skills.length,
    Panel: SkillsPanel,
  },
  {
    group: "Configure",
    id: "profiles",
    label: "Providers",
    icon: SECTION_ICONS.profiles,
    count: (d) => d.inferenceBackends.length,
    Panel: ProfilesPanel,
  },
  {
    group: "Configure",
    id: SHARING_SECTION,
    label: "Sharing",
    icon: SECTION_ICONS[SHARING_SECTION],
    Panel: SharingPanel,
  },
  {
    id: "inference",
    under: "profiles",
    Panel: ({ deployment, item }) =>
      item ? (
        <InferencePanel deployment={deployment} item={item} />
      ) : (
        <ProfilesPanel deployment={deployment} />
      ),
  },
  {
    group: "Automation",
    id: "tasks",
    label: "Tasks",
    icon: SECTION_ICONS.tasks,
    count: (d) => d.tasks.length,
    Panel: TasksPanel,
  },
  {
    group: "Automation",
    id: "triggers",
    label: "Triggers",
    icon: SECTION_ICONS.triggers,
    count: (d) => d.triggers.length,
    Panel: TriggersPanel,
  },
  { id: "automations", under: "triggers", Panel: TriggersPanel },
  {
    group: "Automation",
    id: "schedules",
    label: "Schedules",
    icon: SECTION_ICONS.schedules,
    count: (d) => d.schedules.length,
    Panel: SchedulesPanel,
  },
  {
    group: "Automation",
    id: "event-sources",
    label: "Event sources",
    icon: SECTION_ICONS["event-sources"],
    count: (d) => d.eventSources.length,
    Panel: EventSourcesPanel,
  },
  {
    group: "Automation",
    id: "workflows",
    label: "Workflows",
    icon: SECTION_ICONS.workflows,
    Panel: WorkflowsPanel,
  },
  {
    group: "Tools",
    id: "tools",
    label: "Tools",
    icon: SECTION_ICONS.tools,
    count: (d) => d.tools.length,
    Panel: ToolsPanel,
  },
  {
    group: "Tools",
    id: "tool-services",
    label: "Remote Tools",
    icon: SECTION_ICONS["tool-services"],
    count: (d) => d.toolServiceRegistries.length,
    Panel: ToolServicesPanel,
  },
  {
    group: "Tools",
    id: "folders",
    label: "Allowed folders",
    icon: SECTION_ICONS.folders,
    Panel: AllowedFoldersPanel,
  },
  {
    group: "Packs",
    id: "packs",
    label: "Packs",
    icon: SECTION_ICONS.packs,
    Panel: PacksPanel,
  },
  {
    group: "Packs",
    id: "ux-plugins",
    label: "UX Plugins",
    icon: SECTION_ICONS["ux-plugins"],
    Panel: UxPluginsPanel,
  },
];

/* A section a UX plugin contributes through the `agent.sections` area: a
   listed tab in the group it names, drawing the page it carries. Its route
   id is the registry's namespaced contribution id (`<plugin>:<local>`),
   already unique and already a legal route segment. The page is mounted
   behind a boundary, so a plugin's throw stays on its own tab. */
function isSectionData(data: unknown): data is AgentSectionData {
  return (
    typeof data === "object" &&
    data !== null &&
    typeof (data as AgentSectionData).group === "string" &&
    typeof (data as AgentSectionData).label === "string" &&
    typeof (data as AgentSectionData).render === "function"
  );
}

/* the section id becomes a route segment; one that could not round-trip
   through the route is left out rather than left unreachable */
const isRouteSegment = (id: string) => !/[\s/?#]/.test(id);

/* a plugin's icon is a node, not a component; the sidebar wants a component */
const iconOf = (node: ReactNode): ComponentType<{ className?: string }> =>
  node === undefined || node === null ? Puzzle : () => <>{node}</>;

function contributedSection(id: string, data: AgentSectionData): AgentSection {
  return {
    group: data.group,
    id,
    label: data.label,
    icon: iconOf(data.icon),
    Panel: ({ deployment, item }) => (
      <ContribBoundary id={id} variant="pane">
        {/* the plugin's own render function, mounted once per registration:
            a throw is the boundary's to catch, its hooks are its own, and the
            screen's re-renders reach it as new props */}
        <ContribRender
          render={data.render}
          props={{ nodeDid: deployment.nodeDid, item }}
        />
      </ContribBoundary>
    ),
  };
}

/** The app's sections and every contributed one, in sidebar order;
    re-renders when a plugin registers or unregisters a section. */
export function useAgentSections(): readonly AgentSection[] {
  const contributed = useContributions(AGENT_SECTIONS_AREA);
  const flags = usePreferences((p) => p.flags);
  return useMemo(
    () => [
      ...SECTIONS.filter((s) => !s.flag || isOn(flags, s.flag)),
      ...contributed.flatMap((c) =>
        isSectionData(c.data) && isRouteSegment(c.id)
          ? [contributedSection(c.id, c.data)]
          : [],
      ),
    ],
    [contributed, flags],
  );
}
