import type { ComponentType } from "react";
import {
  FolderOpen,
  ListChecks,
  Package,
  Play,
  Plug,
  Puzzle,
  Radio,
  Route,
  Sparkles,
  Timer,
  Users,
  Waypoints,
  Workflow,
  Wrench,
  Zap,
} from "lucide-react";
import { SHARING_SECTION } from "@/ui/lib/sharingSection";

/** Each listed section's icon, by section id: the sidebar draws it, and so
    does an item named outside its section. */
export const SECTION_ICONS = {
  agent: Waypoints,
  agents: Workflow,
  skills: ListChecks,
  profiles: Sparkles,
  [SHARING_SECTION]: Users,
  tasks: Play,
  triggers: Zap,
  schedules: Timer,
  "event-sources": Radio,
  workflows: Route,
  tools: Wrench,
  "tool-services": Plug,
  folders: FolderOpen,
  packs: Package,
  "ux-plugins": Puzzle,
} satisfies Record<string, ComponentType<{ className?: string }>>;
