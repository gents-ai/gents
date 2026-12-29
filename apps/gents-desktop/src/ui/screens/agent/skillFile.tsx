import { useState, type ReactNode } from "react";
import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@gents/ui/components/alert-dialog";
import { Button } from "@gents/ui/components/button";
import { useApp } from "@/ui/app/AppContext";

export const SKILL_FILE_TYPES = ".md,.markdown,.txt,text/markdown,text/plain";

type SkillFile = Awaited<
  ReturnType<ReturnType<typeof useApp>["actions"]["readSkillFile"]>
>;

/** Reads a picked file through the runtime's own `SKILL.md` reader and hands
    it to `apply`, first asking whether to import it anyway when the reader
    says it departs from the skill format. */
export function useSkillFileImport(apply: (file: SkillFile) => void): {
  onLoad: (text: string, fileName: string) => Promise<void>;
  confirm: ReactNode;
} {
  const {
    actions: { readSkillFile },
  } = useApp();
  const [pending, setPending] = useState<{
    file: SkillFile;
    fileName: string;
  } | null>(null);
  const onLoad = async (text: string, fileName: string) => {
    const file = await readSkillFile({ contents: text });
    if (file.warnings.length === 0) apply(file);
    else setPending({ file, fileName });
  };
  const confirm = (
    <AlertDialog
      open={pending !== null}
      onOpenChange={(open) => {
        if (!open) setPending(null);
      }}
    >
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>
            {pending?.fileName} is not a well-formed skill
          </AlertDialogTitle>
          <AlertDialogDescription>
            Import it anyway to fill the form with what could be read. Nothing is saved
            until you choose Save.
          </AlertDialogDescription>
        </AlertDialogHeader>
        <ul className="max-h-48 list-disc space-y-1 overflow-y-auto pl-5 text-sm">
          {pending?.file.warnings.map((warning) => (
            <li key={warning}>{warning}</li>
          ))}
        </ul>
        <AlertDialogFooter>
          <AlertDialogCancel>Cancel</AlertDialogCancel>
          <Button
            onClick={() => {
              if (pending) apply(pending.file);
              setPending(null);
            }}
          >
            Import anyway
          </Button>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
  return { onLoad, confirm };
}
