import type { ReactNode } from "react";
import { ChevronDown } from "lucide-react";
import { cn } from "@gents/ui/lib/utils";
import { listViews, useListViews, type NavFold } from "./listViews";

/** A part of the side nav under a title that folds it away. */
export function NavSection({
  fold,
  title,
  actions,
  children,
}: {
  /** what this device remembers it folded as */
  fold: NavFold;
  title: string;
  /** beside the title, and there while it is folded too */
  actions?: ReactNode;
  children: ReactNode;
}) {
  const open = !useListViews((views) => views.navFolded.includes(fold));
  return (
    <section aria-label={title} data-testid={`nav-section-${fold}`}>
      <div className="mt-2 flex items-center gap-1 px-3">
        <button
          type="button"
          aria-expanded={open}
          onClick={() => listViews.foldNav(fold, open)}
          className="group/fold flex h-5 min-w-0 flex-1 cursor-pointer items-center gap-1 rounded-md px-2 font-mono text-[10px] tracking-wide text-muted-foreground uppercase outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
        >
          <span className="truncate">{title}</span>
          <ChevronDown
            aria-hidden
            className={cn(
              "size-3 shrink-0 transition-[rotate,opacity]",
              open
                ? "opacity-0 group-hover/fold:opacity-100 group-focus-visible/fold:opacity-100"
                : "-rotate-90 rtl:rotate-90",
            )}
          />
        </button>
        {actions}
      </div>
      {open && children}
    </section>
  );
}
