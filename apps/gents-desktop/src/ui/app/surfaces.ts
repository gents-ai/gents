import type { ComponentType } from "react";
import type { FleetState } from "../../hooks/fleetStore";
import { createRegistry } from "./registry";

export type Placement = "dock" | "inline" | "sheet";

export type SurfaceContext = {
  placement: Placement;
  sessionId: string | null;
};

export type Surface = {
  id: string;
  title: string;
  /** a shorter name for its tab in the dock, where tabs share one row */
  tab?: string;
  icon: ComponentType<{ className?: string }>;
  placements: readonly Placement[];
  routes?: readonly string[];
  render: ComponentType<SurfaceContext>;
  badge?: (fleet: FleetState, sessionId: string | null) => SurfaceBadge | null;
  /** dynamic per-item tabs (e.g. eval trial watches): omitted from the "+"
      panel picker and cleaned up when closed */
  ephemeral?: boolean;
  onClose?: () => void;
};

/** A count by a tab's title. `label` says what it counts, for its hint and
    name; `mark` puts a dot beside it, red for `alert`. */
export type SurfaceBadge = {
  count: number;
  label?: string;
  mark?: "active" | "alert" | null;
};

const registry = createRegistry<Surface>();

export const registerSurface = registry.register;
export const getSurface = registry.get;
export const listSurfaces = (placement?: Placement): Surface[] =>
  registry.list().filter((s) => !placement || s.placements.includes(placement));
export const useSurfaces = registry.useList;
export const clearSurfaces = registry.clear;
