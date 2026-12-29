import type { ReactNode } from "react";
import { registry } from "@/ui/contrib/registry";
import { PLUGIN_PAGE_AREA } from "@/ui/contrib/types";
import { ContribBoundary, ContribRender } from "./boundary";
import { useContributions } from "./use-contributions";

export function pluginPages(
  pluginId: string,
  pages = registry.getArea(PLUGIN_PAGE_AREA),
) {
  return pages.filter((page) => page.source === `plugin:${pluginId}` && page.render);
}

export function PluginPagePane({
  pluginId,
  unavailable,
  toolbar,
}: {
  pluginId: string;
  unavailable?: ReactNode;
  toolbar?: ReactNode;
}) {
  const [page] = pluginPages(pluginId, useContributions(PLUGIN_PAGE_AREA));
  if (!page?.render) {
    return (
      <div
        className="flex h-full items-center justify-center text-sm text-muted-foreground"
        data-testid="plugin-page-missing"
      >
        No page for the plugin “{pluginId}”: it is disabled, not installed, or has none.
      </div>
    );
  }
  if (unavailable) return unavailable;
  return (
    <div
      className="flex h-full min-h-0 w-full min-w-0 flex-col overflow-auto p-2 md:p-3"
      data-testid="plugin-page"
    >
      {toolbar}
      <ContribBoundary id={page.id} variant="pane">
        <ContribRender render={page.render} />
      </ContribBoundary>
    </div>
  );
}
