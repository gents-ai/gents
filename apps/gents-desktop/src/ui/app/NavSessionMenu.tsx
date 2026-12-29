import { cloneElement, type ReactElement, type ReactNode } from "react";
import { Ellipsis } from "lucide-react";
import { useMediaQuery } from "@/ui/lib/media";
import { Button } from "@gents/ui/components/button";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuTrigger,
} from "@gents/ui/components/context-menu";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuTrigger,
} from "@gents/ui/components/dropdown-menu";
import type { SessionSummary } from "@source-inc/gents-desktop-client";
import {
  CONTEXT_MENU,
  DROPDOWN_MENU,
  SessionItems,
  useRenameFromMenu,
} from "@/ui/screens/SessionMenu";

type MenuProps = {
  session: SessionSummary;
  /** starts its rename in the row */
  onRename: (() => void) | null;
  /** told when the menu opens and closes */
  onOpenChange?: (open: boolean) => void;
};

/** a nav row's menu, from a right-click or the menu key: what can be done to
    the session anywhere, without what belongs to the full list (its started
    sessions, the one that started it). Omitted on touch-only layouts where the
    actions button is always shown and Base UI's trigger would block sheet swipe. */
export function NavSessionMenu({
  trigger,
  children,
  session,
  onRename: start,
  onOpenChange: told,
}: MenuProps & { trigger: ReactElement; children: ReactNode }) {
  const { onRename, finalFocus, onOpenChange } = useRenameFromMenu(start);
  const noHover = useMediaQuery("(hover: none)");
  if (noHover) return cloneElement(trigger, undefined, children);
  return (
    <ContextMenu
      onOpenChange={(open) => {
        onOpenChange(open);
        told?.(open);
      }}
    >
      <ContextMenuTrigger render={trigger}>{children}</ContextMenuTrigger>
      <ContextMenuContent className="min-w-56" finalFocus={finalFocus}>
        <SessionItems session={session} onRename={onRename} {...CONTEXT_MENU} />
      </ContextMenuContent>
    </ContextMenu>
  );
}

/** the same menu, from the row's actions button */
export function NavSessionActions({
  className,
  session,
  onRename: start,
  onOpenChange: told,
}: MenuProps & { className?: string }) {
  const { onRename, finalFocus, onOpenChange } = useRenameFromMenu(start);
  return (
    <DropdownMenu
      onOpenChange={(open) => {
        onOpenChange(open);
        told?.(open);
      }}
    >
      <DropdownMenuTrigger
        render={
          <Button
            variant="quiet"
            size="icon-xs"
            aria-label={`${session.title ?? "Untitled session"} actions`}
            className={className}
          />
        }
      >
        <Ellipsis />
      </DropdownMenuTrigger>
      <DropdownMenuContent
        align="end"
        className="w-auto min-w-56"
        finalFocus={finalFocus}
      >
        <SessionItems session={session} onRename={onRename} {...DROPDOWN_MENU} />
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
