import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@gents/ui/components/alert-dialog";

export type Question = {
  title: string;
  description: string;
  /** the button that goes ahead, named for what it does */
  yes: string;
  /** the button that doesn't, which Escape stands for too */
  no: string;
  /** a pack page asks, and this is its own text, shown whole and apart from
      the app's words */
  pageText?: string;
};

export type Ask = (question: Question) => Promise<boolean>;

/* the longest a double click takes, so its second half can't answer a
   question that opened under it */
const HOLD_MS = 500;

/** Asks before something that can't be undone: `ask` answers once a button
    or Escape does, and `question` is the dialog, for the caller to show. A
    question whose page goes away is a no. */
export function useQuestion(): [ask: Ask, question: ReactNode] {
  /* kept once answered, so the words stay while the dialog fades */
  const [asked, setAsked] = useState<Question | null>(null);
  const [open, setOpen] = useState(false);
  const [held, setHeld] = useState(false);
  const pending = useRef<((yes: boolean) => void) | null>(null);
  const gone = useRef(false);
  const answer = (yes: boolean) => {
    const settle = pending.current;
    pending.current = null;
    setOpen(false);
    settle?.(yes);
  };
  useEffect(() => {
    gone.current = false;
    return () => {
      gone.current = true;
      pending.current?.(false);
      pending.current = null;
    };
  }, []);
  useEffect(() => {
    if (!held) return;
    const timer = window.setTimeout(() => setHeld(false), HOLD_MS);
    return () => window.clearTimeout(timer);
  }, [held, asked]);
  const ask = useCallback<Ask>(
    (question) =>
      new Promise<boolean>((resolve) => {
        pending.current?.(false);
        if (gone.current) return resolve(false);
        pending.current = resolve;
        setAsked(question);
        setHeld(true);
        setOpen(true);
      }),
    [],
  );
  const question = (
    <AlertDialog open={open} onOpenChange={(next) => !next && answer(false)}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{asked?.title}</AlertDialogTitle>
          <AlertDialogDescription>{asked?.description}</AlertDialogDescription>
        </AlertDialogHeader>
        {asked?.pageText !== undefined && (
          <p className="max-h-64 overflow-y-auto rounded-lg border border-border bg-muted/40 px-3 py-2 text-sm break-words whitespace-pre-wrap">
            {asked.pageText}
          </p>
        )}
        <AlertDialogFooter>
          <AlertDialogCancel>{asked?.no}</AlertDialogCancel>
          <AlertDialogAction
            variant={asked?.pageText === undefined ? "destructive" : "default"}
            disabled={held}
            onClick={() => answer(true)}
          >
            {asked?.yes}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
  return [ask, question];
}
