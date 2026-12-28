import type { ReactElement } from "react";
import { Kbd } from "@gents/ui/components/kbd";
import { Tooltip, TooltipContent, TooltipTrigger } from "@gents/ui/components/tooltip";

export const TOOLTIP_KBD = "ml-1.5";

export function Hint({
  label,
  keys,
  children,
}: {
  label: string;
  keys?: string;
  children: ReactElement;
}) {
  return (
    <Tooltip>
      <TooltipTrigger delay={600} render={children} />
      <TooltipContent>
        {label}
        {keys && <Kbd className={TOOLTIP_KBD}>{keys}</Kbd>}
      </TooltipContent>
    </Tooltip>
  );
}
