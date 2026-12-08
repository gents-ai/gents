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
              <button
                key={choice.label}
                type="button"
                className={
                  index === choices.length - 1
                    ? "text-sm font-medium text-foreground hover:underline"
                    : "text-sm font-medium text-muted-foreground hover:text-foreground"
                }
                onClick={() => {
                  toast.dismiss(t);
                  choice.onSelect();
                }}
              >
                {choice.label}
              </button>
            ))}
          </div>
        </div>
        <button
          type="button"
          aria-label="Close"
          className="absolute top-3 right-3 grid size-6 place-items-center rounded-md text-muted-foreground hover:bg-muted hover:text-foreground"
          onClick={() => toast.dismiss(t)}
        >
          <X className="size-4" />
        </button>
      </div>
    ),
    { id, duration: Infinity },
  );
}
