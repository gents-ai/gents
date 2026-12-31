import { useEffect, useMemo, useState, type FormEvent } from "react";
import { useStore } from "zustand";
import { Check, ChevronLeft, ChevronRight, HelpCircle } from "lucide-react";
import type {
  QuestionOption,
  QuestionResponse,
  QuestionView,
} from "@source-inc/gents-desktop-client";
import { Button } from "@gents/ui/components/button";
import { cn } from "@gents/ui/lib/utils";
import { openQuestionsForSession } from "@/hooks/fleetStore";
import { questionReplyKey } from "@/hooks/questionActions";
import { useApp } from "@/ui/app/AppContext";
import { useFleet } from "@/ui/hooks/useFleet";

function orderedOptions(question: QuestionView["question"]): readonly QuestionOption[] {
  const order = question.recommended_order;
  if (!order || order.length === 0) return question.options;
  const byId = new Map(question.options.map((option) => [option.id, option]));
  const ordered: QuestionOption[] = [];
  for (const id of order) {
    const option = byId.get(id);
    if (option) {
      ordered.push(option);
      byId.delete(id);
    }
  }
  for (const remaining of byId.values()) ordered.push(remaining);
  return ordered;
}

export function SessionQuestionCard({
  nodeDid,
  sessionId,
}: {
  nodeDid: string | null;
  sessionId: string | null;
}) {
  const questions = useFleet((fleet) =>
    openQuestionsForSession(fleet, nodeDid, sessionId),
  );
  const [selectedQuestionId, setSelectedQuestionId] = useState<string | null>(null);

  useEffect(() => {
    setSelectedQuestionId(null);
  }, [nodeDid, sessionId]);

  if (questions.length === 0) return null;

  const matchedIndex = selectedQuestionId
    ? questions.findIndex((item) => item.questionId === selectedQuestionId)
    : -1;
  const currentIndex = matchedIndex >= 0 ? matchedIndex : 0;
  const current = questions[currentIndex];
  if (!current) return null;

  const step = (delta: number) => {
    const next =
      questions[(questions.length + currentIndex + delta) % questions.length];
    if (next) setSelectedQuestionId(next.questionId);
  };

  return (
    <QuestionCardForm
      key={current.questionId}
      item={current}
      onEngage={() => setSelectedQuestionId(current.questionId)}
      position={
        questions.length > 1
          ? { current: currentIndex + 1, total: questions.length, step }
          : null
      }
    />
  );
}

function QuestionCardForm({
  item,
  onEngage,
  position,
}: {
  item: QuestionView;
  onEngage: () => void;
  position: { current: number; total: number; step: (delta: number) => void } | null;
}) {
  const { actions, stores } = useApp();
  const clientDid = stores.client.use.snapshot()?.client?.clientDid ?? null;
  const replyStatus = useStore(actions.questionReplies, (state) =>
    clientDid
      ? (state.entries[questionReplyKey(clientDid, item.nodeDid, item.questionId)] ??
        null)
      : null,
  );
  const options = useMemo(() => orderedOptions(item.question), [item.question]);
  const [selected, setSelected] = useState<string[]>([]);
  const [freeText, setFreeText] = useState("");
  const [localError, setLocalError] = useState<string | null>(null);

  const sending = replyStatus?.phase === "sending";
  const sent = replyStatus?.phase === "sent";
  const locked = sending || sent;
  const error =
    localError ?? (replyStatus?.phase === "failed" ? replyStatus.message : null);

  const showFreeText = item.question.allow_free_text || options.length === 0;
  const trimmedNote = showFreeText ? freeText.trim() || null : null;
  const canSubmit = selected.length > 0 || trimmedNote !== null;
  const activeOptionPrompt =
    !item.question.multi_select && selected.length === 1
      ? (options.find((option) => option.id === selected[0])?.prompt ?? null)
      : null;

  const toggleOption = (id: string) => {
    if (locked) return;
    onEngage();
    setLocalError(null);
    if (item.question.multi_select) {
      setSelected((prev) =>
        prev.includes(id) ? prev.filter((value) => value !== id) : [...prev, id],
      );
      return;
    }
    setSelected((prev) => (prev[0] === id ? [] : [id]));
  };

  const submitAnswer = async (answer: QuestionResponse) => {
    if (locked) return;
    onEngage();
    setLocalError(null);
    try {
      await actions.answerQuestion(item, answer);
    } catch (failure) {
      setLocalError(
        failure instanceof Error ? failure.message : "Could not send the answer.",
      );
    }
  };

  const handleSubmit = (event: FormEvent) => {
    event.preventDefault();
    if (!canSubmit || locked) return;
    void submitAnswer({
      option_ids: selected,
      free_text: trimmedNote,
    });
  };

  const handleSkip = () => {
    if (!item.question.optional || locked) return;
    void submitAnswer({
      option_ids: [],
      free_text: null,
      skip: true,
    });
  };

  const submitLabel = sending
    ? "Sending…"
    : sent
      ? replyStatus.publication === "retained"
        ? "Saved"
        : "Sent"
      : "Send answer";

  return (
    <section
      role="region"
      aria-label={item.title}
      data-testid="session-question-card"
      data-question-id={item.questionId}
      className="mb-3 rounded-2xl border border-border bg-card p-4 text-card-foreground shadow-xs"
    >
      <form onSubmit={handleSubmit} className="flex flex-col gap-3">
        <div className="flex items-start justify-between gap-2">
          <div className="flex min-w-0 items-center gap-2">
            <HelpCircle className="size-4 shrink-0 text-amber-500" aria-hidden="true" />
            <h2 className="truncate text-sm font-medium text-foreground">
              {item.title}
            </h2>
            {item.question.optional && (
              <span className="rounded-full border border-border px-2 py-0.5 text-[11px] text-muted-foreground">
                Optional
              </span>
            )}
          </div>
          {position && (
            <div className="flex shrink-0 items-center gap-1 text-xs text-muted-foreground">
              <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                aria-label="Previous question"
                disabled={sending}
                onClick={() => position.step(-1)}
              >
                <ChevronLeft className="size-3.5" />
              </Button>
              <span data-testid="session-question-position">
                {position.current} / {position.total}
              </span>
              <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                aria-label="Next question"
                disabled={sending}
                onClick={() => position.step(1)}
              >
                <ChevronRight className="size-3.5" />
              </Button>
            </div>
          )}
        </div>

        <p className="text-sm whitespace-pre-wrap text-foreground">
          {item.question.prompt}
        </p>

        {options.length > 0 && (
          <div
            role={item.question.multi_select ? "group" : "radiogroup"}
            aria-label={item.title}
            className="flex flex-col gap-1.5"
          >
            {options.map((option) => {
              const checked = selected.includes(option.id);
              return (
                <button
                  key={option.id}
                  type="button"
                  role={item.question.multi_select ? "checkbox" : "radio"}
                  aria-checked={checked}
                  disabled={locked}
                  onClick={() => toggleOption(option.id)}
                  className={cn(
                    "flex w-full cursor-pointer items-start gap-2.5 rounded-xl border px-3 py-2 text-left text-sm transition-colors disabled:cursor-not-allowed disabled:opacity-60",
                    checked
                      ? "border-primary bg-accent text-foreground"
                      : "border-border bg-background hover:bg-accent/50",
                  )}
                >
                  <span
                    aria-hidden="true"
                    className={cn(
                      "mt-0.5 grid size-4 shrink-0 place-items-center border",
                      item.question.multi_select ? "rounded-sm" : "rounded-full",
                      checked
                        ? "border-primary bg-primary text-primary-foreground"
                        : "border-muted-foreground/40",
                    )}
                  >
                    {checked && <Check className="size-3" />}
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="block font-medium text-foreground">
                      {option.label}
                    </span>
                    {option.description && (
                      <span className="mt-0.5 block text-xs text-muted-foreground">
                        {option.description}
                      </span>
                    )}
                  </span>
                </button>
              );
            })}
          </div>
        )}

        {showFreeText && (
          <input
            type="text"
            value={freeText}
            disabled={locked}
            onChange={(event) => {
              onEngage();
              setLocalError(null);
              setFreeText(event.target.value);
            }}
            placeholder={
              activeOptionPrompt ??
              (options.length > 0 ? "Add a note (optional)" : "Write an answer…")
            }
            aria-label={
              activeOptionPrompt ?? (options.length > 0 ? "Optional note" : "Answer")
            }
            className="h-9 w-full rounded-xl border border-input bg-background px-3 text-sm text-foreground placeholder:text-muted-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:opacity-60"
          />
        )}

        {sent && (
          <p
            role="status"
            data-testid="session-question-sent-status"
            className="text-xs text-muted-foreground"
          >
            {replyStatus.publication === "retained"
              ? "Answer saved — will send when connected"
              : "Answer sent — waiting for agent…"}
          </p>
        )}

        {error && (
          <p role="alert" className="text-xs text-destructive">
            {error}
          </p>
        )}

        <div className="flex items-center justify-end gap-2">
          {item.question.optional && (
            <Button
              type="button"
              variant="ghost"
              size="sm"
              disabled={locked}
              onClick={handleSkip}
            >
              Skip
            </Button>
          )}
          <Button type="submit" size="sm" disabled={!canSubmit || locked}>
            {submitLabel}
          </Button>
        </div>
      </form>
    </section>
  );
}
