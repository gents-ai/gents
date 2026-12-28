import { ChevronDown } from "lucide-react";
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@gents/ui/components/collapsible";

/** the installer's own words, folded away */
export function ErrorDetail({ error }: { error: string }) {
  return (
    <Collapsible className="group/detail">
      <CollapsibleTrigger className="inline-flex cursor-pointer items-center gap-1 text-xs text-muted-foreground hover:text-foreground">
        Details
        <ChevronDown className="size-3 transition-transform duration-150 group-data-open/detail:rotate-180 motion-reduce:transition-none" />
      </CollapsibleTrigger>
      <CollapsibleContent>
        <p className="mt-1 max-h-32 overflow-y-auto text-xs wrap-anywhere whitespace-pre-wrap text-muted-foreground select-text">
          {error}
        </p>
      </CollapsibleContent>
    </Collapsible>
  );
}
