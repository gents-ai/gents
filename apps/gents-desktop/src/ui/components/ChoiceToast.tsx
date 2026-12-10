import { Button } from "@gents/ui/components/button";
import type { LucideIcon } from "lucide-react";
import { X } from "lucide-react";
import { toast } from "sonner";

export type Choice = { label: string; onSelect: () => void };

/** A notice that asks the person to choose. Its text takes the full width
    and the choices sit under it, the one that acts last; closing it is the
    same as choosing none. */
export function showChoice({
  id,
  title,
  description,
  icon: Icon,
  choices,
}: {
  id: string;
  title: string;
  description?: string;
  icon?: LucideIcon;
  choices: Choice[];
}) {
  toast.custom(
    (t) => (
      <div
        role="status"
        aria-label={title}
        className="relative flex w-[356px] gap-3 rounded-2xl border border-border bg-popover p-4 text-popover-foreground shadow-lg"
      >
        {Icon && (
          <span
            aria-hidden
            className="grid size-8 shrink-0 place-items-center rounded-full bg-muted text-muted-foreground"
          >
            <Icon className="size-4" />
          </span>
        )}
        <div className="grid min-w-0 flex-1 gap-1 pr-6">
          <p className="text-sm font-medium leading-snug">{title}</p>
          {description && (
            <p className="text-sm leading-snug text-muted-foreground">{description}</p>
          )}
          <div className="mt-2 flex flex-wrap gap-x-4 gap-y-1">
            {choices.map((choice, index) => (
              <Button
                key={choice.label}
                variant="link"
                className={
                  index === choices.length - 1
                    ? "h-auto p-0 text-sm font-medium text-foreground"
                    : "h-auto p-0 text-sm font-medium text-muted-foreground hover:text-foreground hover:no-underline"
                }
                onClick={() => {
                  toast.dismiss(t);
                  choice.onSelect();
                }}
              >
                {choice.label}
              </Button>
            ))}
          </div>
        </div>
        <Button
          variant="ghost"
          size="icon-xs"
          aria-label="Close"
          className="absolute top-3 right-3 text-muted-foreground"
          onClick={() => toast.dismiss(t)}
        >
          <X className="size-4" />
        </Button>
      </div>
    ),
    { id, duration: Infinity },
  );
}
