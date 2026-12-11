import { Button, buttonVariants } from "@gents/ui/components/button";
import { Popover, PopoverContent, PopoverTrigger } from "@gents/ui/components/popover";
import { cn } from "@gents/ui/lib/utils";
import type { NodeView } from "../../../hooks/fleetStore";
import { useNodeConfigReadOnly } from "@/hooks/useClient";
import { useExclusivePopover } from "@/hooks/useExclusivePopover";
import { href } from "@/lib/router";
import { ProviderLogo } from "../ProviderLogo";
import { composerModel } from "./composerModel";

/* the same size as the agent picker beside it, and quieter: muted at rest,
   full on hover, focus or while its popover is open */
const CHIP =
  "group/chip h-7 gap-1.5 px-1.5 text-xs font-normal text-muted-foreground transition-colors hover:text-foreground focus-visible:text-foreground aria-expanded:text-foreground";
const CHIP_LOGO =
  "size-3.5 opacity-60 transition-opacity group-hover/chip:opacity-100 group-focus-visible/chip:opacity-100 group-aria-expanded/chip:opacity-100";
const CHIP_EFFORT =
  "text-muted-foreground/60 transition-colors group-hover/chip:text-muted-foreground group-focus-visible/chip:text-muted-foreground group-aria-expanded/chip:text-muted-foreground";

/** The model and reasoning effort the agent's turns run on, in the
    composer's action row. */
export function ModelChip({
  deployment,
  agentDid,
}: {
  deployment: NodeView | null;
  agentDid: string | null;
}) {
  return deployment ? (
    <MountedModelChip deployment={deployment} agentDid={agentDid} />
  ) : null;
}

function MountedModelChip({
  deployment,
  agentDid,
}: {
  deployment: NodeView;
  agentDid: string | null;
}) {
  const readOnly = useNodeConfigReadOnly(deployment);
  const popover = useExclusivePopover();
  const shown = composerModel(deployment, agentDid, readOnly === null);
  if (!shown) return null;
  const configure = href({
    name: "agent",
    nodeDid: deployment.nodeDid,
    section: "agents",
    item: shown.agentDid,
  });
  if (shown.kind === "none") {
    return (
      <a
        href={configure}
        data-testid="composer-model"
        title={`Choose a model for ${shown.agentName}`}
        className={cn(buttonVariants({ variant: "ghost", size: "sm" }), CHIP)}
      >
        No model
      </a>
    );
  }
  const provider = shown.provider;
  const logo = (className: string) =>
    provider && (
      <ProviderLogo
        kind={provider.kind}
        endpoint={provider.endpoint}
        className={className}
      />
    );
  return (
    <Popover
      open={popover.open}
      onOpenChange={popover.onOpenChange}
      onOpenChangeComplete={popover.onOpenChangeComplete}
    >
      <PopoverTrigger
        render={<Button variant="ghost" size="sm" className={CHIP} />}
        data-testid="composer-model"
        aria-label={`Model ${shown.name}${shown.effort ? `, effort ${shown.effort}` : ""}`}
      >
        {logo(CHIP_LOGO)}
        <span>{shown.name}</span>
        {shown.effort && <span className={CHIP_EFFORT}>{shown.effort}</span>}
      </PopoverTrigger>
      <PopoverContent
        ref={popover.popupRef}
        role={popover.open ? "dialog" : "presentation"}
        aria-label={popover.open ? "Model and effort" : undefined}
        aria-hidden={popover.open ? undefined : true}
        align="start"
        side="top"
        className="gap-2 text-xs"
      >
        <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1">
          <dt className="text-muted-foreground">Model</dt>
          <dd className="flex min-w-0 items-center gap-1.5">
            {logo("size-3.5")}
            <span className="truncate">{shown.name}</span>
          </dd>
          <dt className="text-muted-foreground">Effort</dt>
          <dd>{shown.effort ?? "Provider default"}</dd>
        </dl>
        {readOnly === null && (
          <a
            href={configure}
            className="self-start underline decoration-border underline-offset-4 hover:text-foreground"
          >
            Configure
          </a>
        )}
      </PopoverContent>
    </Popover>
  );
}
