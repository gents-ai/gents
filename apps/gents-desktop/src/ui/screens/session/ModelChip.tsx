import { Button, buttonVariants } from "@gents/ui/components/button";
import { Popover, PopoverContent, PopoverTrigger } from "@gents/ui/components/popover";
import { cn } from "@gents/ui/lib/utils";
import type { NodeView } from "@/hooks/fleetStore";
import { useNodeConfigReadOnly } from "@/ui/hooks/useClient";
import { useExclusivePopover } from "@/ui/hooks/useExclusivePopover";
import { nameBesideLogo } from "@/ui/lib/provider";
import { href } from "@/ui/lib/router";
import { ProviderLogo } from "@/ui/screens/ProviderLogo";
import { type ComposerModel, composerModel } from "./composerModel";

/** a chip on the composer: muted at rest, full on hover, focus or while open */
export const CHIP =
  "group/chip h-7 min-w-0 shrink gap-1.5 px-1.5 text-xs font-normal text-muted-foreground transition-colors hover:text-foreground focus-visible:text-foreground aria-expanded:text-foreground";
const CHIP_LOGO =
  "size-3.5 opacity-60 transition-opacity group-hover/chip:opacity-100 group-focus-visible/chip:opacity-100 group-aria-expanded/chip:opacity-100";
const CHIP_NAME = "max-w-60 truncate";
const CHIP_EFFORT =
  "shrink-0 text-muted-foreground/60 transition-colors group-hover/chip:text-muted-foreground group-focus-visible/chip:text-muted-foreground group-aria-expanded/chip:text-muted-foreground";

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
  return (
    <ModelPopover shown={shown} configure={readOnly === null ? configure : null} />
  );
}

/* mounted only while there is a model, so a popover open when the model
   went away doesn't reopen when it comes back */
function ModelPopover({
  shown,
  configure,
}: {
  shown: Extract<ComposerModel, { kind: "model" }>;
  configure: string | null;
}) {
  const popover = useExclusivePopover();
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
        aria-label={`Model ${shown.name}, ${shown.effortPhrase}`}
      >
        {logo(CHIP_LOGO)}
        <span className={CHIP_NAME} title={shown.name}>
          {nameBesideLogo(shown.name, provider)}
        </span>
        {shown.effort && <span className={CHIP_EFFORT}>{shown.effort}</span>}
      </PopoverTrigger>
      <PopoverContent
        ref={popover.popupRef}
        role={popover.open ? "dialog" : "presentation"}
        aria-label={popover.open ? "Model and effort" : undefined}
        aria-hidden={popover.open ? undefined : true}
        align="start"
        side="top"
        className="w-max max-w-80 gap-1 text-xs"
      >
        <div className="flex min-w-0 items-start gap-1.5">
          {logo("mt-px size-3.5")}
          <span
            title={shown.name}
            className="line-clamp-2 min-w-0 [overflow-wrap:anywhere]"
            data-testid="composer-model-name"
          >
            {shown.name}
          </span>
          {configure && (
            <a
              href={configure}
              className="ms-auto shrink-0 ps-3 whitespace-nowrap underline decoration-border underline-offset-4 hover:text-foreground"
            >
              Configure
            </a>
          )}
        </div>
        <p className="text-muted-foreground">{shown.effortPhrase}</p>
      </PopoverContent>
    </Popover>
  );
}
