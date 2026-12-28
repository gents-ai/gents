import { useRef } from "react";
import { Plus } from "lucide-react";
import { Button } from "@gents/ui/components/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@gents/ui/components/dropdown-menu";
import { Hint } from "@/ui/screens/Hint";
import type { ComposerAction } from "./composerActions";

/** The "+" at the start of the composer's action row. */
export function ComposerActionsMenu({ actions }: { actions: ComposerAction[] }) {
  /* an action that opens a popup of its own, held until this menu closes;
     that popup takes the focus, so the menu leaves it alone */
  const chosen = useRef<(() => void) | null>(null);
  const handedOff = useRef(false);
  return (
    <DropdownMenu
      onOpenChange={(open) => {
        if (open) handedOff.current = false;
      }}
      onOpenChangeComplete={(open) => {
        if (open) return;
        const run = chosen.current;
        chosen.current = null;
        run?.();
      }}
    >
      <Hint label="Add to message">
        <DropdownMenuTrigger
          render={
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label="Add to message"
              disabled={actions.every((action) => action.disabled)}
            />
          }
        >
          <Plus />
        </DropdownMenuTrigger>
      </Hint>
      <DropdownMenuContent
        side="top"
        align="start"
        finalFocus={() => !handedOff.current}
        className="w-56"
      >
        {actions.map((action) => (
          <DropdownMenuItem
            key={action.id}
            disabled={action.disabled}
            onClick={() => {
              if (!action.opensPopup) return action.run();
              chosen.current = action.run;
              handedOff.current = true;
            }}
          >
            <action.icon />
            {action.label}
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
