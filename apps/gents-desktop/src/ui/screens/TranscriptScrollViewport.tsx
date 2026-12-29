import type { ReactNode } from "react";
import { cn } from "@gents/ui/lib/utils";
import { thinScrollbar } from "@/ui/lib/scrollbar";

export function TranscriptScrollViewport({
  children,
  className,
}: {
  children: ReactNode;
  className?: string;
}) {
  return (
    <div
      data-slot="scroll-area-viewport"
      tabIndex={0}
      className={cn(
        "size-full overflow-x-hidden overflow-y-auto rounded-[inherit] outline-none [scrollbar-gutter:stable] focus-visible:ring-[3px] focus-visible:ring-ring/50 focus-visible:outline-1",
        thinScrollbar,
        className,
      )}
    >
      {children}
    </div>
  );
}
