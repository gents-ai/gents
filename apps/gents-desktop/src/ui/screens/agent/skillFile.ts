import { useApp } from "@/app/AppContext";

export const SKILL_FILE_TYPES = ".md,.markdown,.txt,text/markdown,text/plain";

/** Reads a picked skill file through the runtime's own `SKILL.md` reader. */
export function useReadSkillFile() {
  const {
    actions: { readSkillFile },
  } = useApp();
  return (contents: string) => readSkillFile({ contents });
}
