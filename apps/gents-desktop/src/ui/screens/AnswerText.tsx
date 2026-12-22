import { useMemo, type ReactNode } from "react";
import { Check } from "lucide-react";
import type { QuestionReplyView } from "@source-inc/gents-desktop-client";
import { useSessionFacts } from "@/hooks/useSelectedSession";
import { useFleet } from "../hooks/useFleet";
import { filedQuestion } from "./FiledQuestion";

/** A person's answer to a question, under the question it answers: the
    `ask` call in this transcript, or the question still listed for this
    reader (one an MCP task filed has no call to read). Without either, the
    reply reads as its plain text. */
export function AnswerText({
  reply,
  fallback,
}: {
  reply: QuestionReplyView;
  fallback: ReactNode;
}) {
  const tools = useSessionFacts()?.tools;
  const listed = useFleet(
    (state) =>
      Object.values(state.questionsOf)
        .flat()
        .find((q) => q.questionId === reply.sourceDocId)?.question ?? null,
  );
  const asked = useMemo(() => {
    for (const tool of tools ?? []) {
      const filed = filedQuestion(tool);
      if (filed?.questionId === reply.sourceDocId) return filed.question;
    }
    return null;
  }, [tools, reply.sourceDocId]);
  const question = asked ?? listed;
  const answer = reply.answer;
  if (!question) return <>{fallback}</>;
  const chosen = answer.option_ids.map(
    (id) => question.options.find((option) => option.id === id)?.label ?? id,
  );
  const text = answer.free_text?.trim();
  return (
    <span data-testid="question-answer" className="grid gap-3 py-0.5">
      <span className="grid gap-1">
        <span className="text-xs font-medium text-muted-foreground">Answered</span>
        <span className="break-words whitespace-pre-line text-sm text-muted-foreground">
          {question.prompt}
        </span>
      </span>
      {answer.skip ? (
        <span className="text-sm text-muted-foreground italic">Skipped</span>
      ) : (
        <span className="grid gap-2">
          {chosen.length > 0 && (
            <span className="flex flex-wrap gap-1.5">
              {chosen.map((label, i) => (
                <span
                  key={i}
                  data-testid="question-answer-choice"
                  className="inline-flex items-center gap-1.5 rounded-md border border-border bg-background/60 px-2.5 py-1 text-sm text-foreground"
                >
                  <Check aria-hidden className="size-3.5 text-brand" />
                  {label}
                </span>
              ))}
            </span>
          )}
          {text && <span className="whitespace-pre-wrap break-words">{text}</span>}
        </span>
      )}
    </span>
  );
}
