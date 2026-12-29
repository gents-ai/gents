import type { ComponentType, ReactNode } from "react";
import { ArrowUpRight } from "lucide-react";

import { useApp } from "@/ui/app/AppContext";
import { navigate } from "@/ui/lib/router";
import { writeDraft } from "@/hooks/draftStore";

/** Opens a new chat with a message in its composer, unsent, after anything
    already written there. */
export function useStartMessage() {
  const { drafts, view } = useApp();
  return (message: string) => {
    navigate({ name: "session", sessionId: null });
    /* the new chat's draft is known once the shell has turned to it */
    window.setTimeout(
      () =>
        writeDraft(drafts, view.getState().draftKey, (draft) => {
          if (draft.includes(message)) return draft;
          return draft.trim() ? `${draft.trimEnd()}\n\n${message}` : message;
        }),
      0,
    );
  };
}

/** A page with nothing on it yet: what belongs here, and messages to try,
    each opening a new chat with the message written but not sent. */
export function EmptyPage({
  icon: Icon,
  title,
  children,
  action,
  tries = [],
}: {
  icon: ComponentType<{ className?: string }>;
  title: string;
  children?: ReactNode;
  action?: ReactNode;
  tries?: readonly string[];
}) {
  const start = useStartMessage();
  return (
    <section
      aria-label={title}
      className="grid justify-items-center gap-2 rounded-xl border border-dashed border-border/60 px-6 py-10 text-center"
    >
      <span className="grid size-12 place-items-center rounded-2xl bg-raised text-muted-foreground">
        <Icon className="size-6" />
      </span>
      <h2 className="mt-2 font-heading text-lg font-medium text-heading">{title}</h2>
      {children && <p className="max-w-md text-sm text-muted-foreground">{children}</p>}
      {action && <div className="mt-2">{action}</div>}
      {tries.length > 0 && (
        <ul
          aria-label="Messages to try"
          className="mt-4 grid w-full max-w-md gap-1 text-left"
        >
          {tries.map((message) => (
            <li key={message}>
              <button
                type="button"
                onClick={() => start(message)}
                className="group/try flex w-full cursor-pointer items-center gap-2 rounded-lg bg-muted/40 px-3 py-2 text-left text-sm hover:bg-accent"
              >
                <span className="min-w-0 flex-1">{message}</span>
                <ArrowUpRight className="size-3.5 shrink-0 text-muted-foreground group-hover/try:text-foreground" />
              </button>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
