import { NO_TEXT_ASSIST } from "@/lib/textAssist";
import { usePreferences } from "@/preferences";

const UNSPELLED = { ...NO_TEXT_ASSIST, spellCheck: "false" };

/** The composer's text field: no text assistance, since a message is often
    code, names or commands. Spelling is underlined unless turned off. */
export const useComposerField = (): Record<string, string> =>
  usePreferences((p) => p.spelling) ? NO_TEXT_ASSIST : UNSPELLED;
