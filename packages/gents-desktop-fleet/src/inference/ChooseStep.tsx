import type { Detection, WizardStep } from "./constants.js";

export function ChooseStep({
  detection,
  showGoogle = false,
  onPick,
}: {
  detection: Detection;
  showGoogle?: boolean;
  onPick: (step: WizardStep) => void;
}) {
  const localMeta =
    detection.status === "found"
      ? `Detected at ${detection.url}`
      : detection.status === "probing"
        ? "Looking for a local server…"
        : "e.g. Ollama / llama-server";
  return (
    <ul
      className="inference-wizard-options"
      data-testid="inference-wizard-options"
    >
      <OptionCard
        testid="inference-option-openai"
        title="OpenAI API key"
        meta="Paste a key; stored in the backend document"
        onPick={() => onPick("openai")}
      />
      <OptionCard
        testid="inference-option-local"
        title="Local server"
        meta={localMeta}
        onPick={() => onPick("local")}
      />
      <OptionCard
        testid="inference-option-custom"
        title="Custom URL"
        meta="Any OpenAI-compatible endpoint"
        onPick={() => onPick("custom")}
      />
      <OptionCard
        testid="inference-option-codex"
        title="ChatGPT / Codex subscription"
        meta="Sign in with your ChatGPT plan"
        onPick={() => onPick("codex")}
      />
      <OptionCard
        testid="inference-option-grok"
        title="Grok subscription (SuperGrok / X Premium+)"
        meta="Sign in with your Grok / xAI account"
        onPick={() => onPick("grok")}
      />
      {showGoogle ? (
        <OptionCard
          testid="inference-option-google"
          title="Google AI Ultra subscription"
          meta="Sign in with your personal Google AI Ultra plan"
          onPick={() => onPick("google")}
        />
      ) : null}
    </ul>
  );
}

function OptionCard({
  testid,
  title,
  meta,
  onPick,
}: {
  testid: string;
  title: string;
  meta: string;
  onPick: () => void;
}) {
  return (
    <li>
      <button
        className="inference-wizard-option"
        data-testid={testid}
        onClick={onPick}
        type="button"
      >
        <span className="inference-wizard-option-title">{title}</span>
        <span className="inference-wizard-option-meta muted">{meta}</span>
      </button>
    </li>
  );
}
