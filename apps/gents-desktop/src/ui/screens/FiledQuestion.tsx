import {
  parseQuestion,
  questionOpen,
  type Question,
  type RenderedToolCallView,
} from "@source-inc/gents-desktop-client";
import { useFleet } from "../hooks/useFleet";

/** The question an `ask` call put, read from its arguments, with the id its
    result names: a call the node refused files nothing and shows as a tool
    call. */
export function filedQuestion(
  tool: RenderedToolCallView,
): { questionId: string; question: Question } | null {
  const p = tool.presentation;
  if (tool.toolName !== "ask" || p.kind !== "generic") return null;
  try {
    const args = JSON.parse(p.input ?? "") as { question?: unknown };
    const result = JSON.parse(p.output ?? "") as { question?: { doc_id?: unknown } };
    const questionId = result.question?.doc_id;
    if (typeof questionId !== "string" || questionId === "") return null;
    const question = parseQuestion(args.question);
    return question ? { questionId, question } : null;
  } catch {
    return null;
  }
}

/** A question in the transcript where the agent asked it: the prompt, its
    choices, and whether it still waits for this reader's answer. */
export function FiledQuestion({
  questionId,
  question,
}: {
  questionId: string;
  question: Question;
}) {
  const open = useFleet((state) =>
    Object.values(state.questionsOf).some((questions) =>
      questions.some((q) => q.questionId === questionId && questionOpen(q)),
    ),
  );
  return (
    <div className="grid gap-1.5 pb-1 font-sans text-sm" data-testid="filed-question">
      <p className="break-words whitespace-pre-line text-foreground">
        {question.prompt}
      </p>
      {question.options.length > 0 && (
        <ul className="grid gap-1">
          {question.options.map((option) => (
            <li key={option.id} className="flex items-start gap-2.5">
              <span
                aria-hidden
                className="mt-2 size-1.5 shrink-0 rounded-full bg-muted-foreground/50"
              />
              <span className="min-w-0 break-words">
                <span className="text-foreground">{option.label}</span>
                {option.description && (
                  <span className="block text-xs text-muted-foreground">
                    {option.description}
                  </span>
                )}
              </span>
            </li>
          ))}
        </ul>
      )}
      <p className="text-xs text-muted-foreground">
        {[
          question.multi_select && "Any that apply",
          question.allow_free_text &&
            (question.options.length ? "Or a written answer" : "A written answer"),
          question.optional && "Optional",
          open && "Open question",
        ]
          .filter(Boolean)
          .join(" · ")}
      </p>
    </div>
  );
}
