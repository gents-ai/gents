import { WrapText } from "lucide-react";
import { Button } from "@gents/ui/components/button";
import { cn } from "@gents/ui/lib/utils";
import { toggleWrap, useWrap } from "./changes";
import { Hint } from "./Hint";

/** Whether the panel's diffs wrap their long lines or scroll sideways. */
export function WrapButton() {
  const wrap = useWrap();
  return (
    <Hint label={wrap ? "Turn off word wrap" : "Turn on word wrap"}>
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label="Word wrap"
        aria-pressed={wrap}
        className={cn("shrink-0", wrap && "bg-accent text-foreground")}
        onClick={toggleWrap}
      >
        <WrapText />
      </Button>
    </Hint>
  );
}
