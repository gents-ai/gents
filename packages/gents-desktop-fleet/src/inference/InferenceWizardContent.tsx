import { ChooseStep } from "./ChooseStep.js";
import { GoogleStep } from "./GoogleStep.js";
import { InferenceDoneState } from "./InferenceDoneState.js";
import {
  CODEX_DEFAULT_MODEL,
  GOOGLE_AI_ULTRA_DEFAULT_MODEL,
  GROK_DEFAULT_MODEL,
} from "./constants.js";
import {
  CodexStep,
  CustomStep,
  GrokStep,
  LocalStep,
  OpenAiStep,
} from "./steps.js";
import type { InferenceSetupController } from "./useInferenceSetup.js";

export function InferenceWizardContent({
  deploymentLabel,
  setup,
}: {
  deploymentLabel: string;
  setup: InferenceSetupController;
}) {
  return (
    <>
      <header className="inference-wizard-header">
        <h3 id="inference-wizard-title">Set up inference</h3>
        <p className="muted">
          Choose how <strong>{deploymentLabel}</strong> runs model inference.
        </p>
      </header>
      <div className="inference-wizard-body">
        {setup.done ? (
          <InferenceDoneState setup={setup} />
        ) : setup.step === "choose" ? (
          <ChooseStep
            detection={setup.detection}
            showGoogle={setup.googleAvailable}
            onPick={setup.setStep}
          />
        ) : (
          <button
            className="inference-wizard-back"
            type="button"
            disabled={setup.submitting}
            onClick={setup.backToOptions}
          >
            ← Back to options
          </button>
        )}

        {setup.error ? (
          <p
            className="inference-wizard-error"
            data-testid="inference-wizard-error"
          >
            {setup.error}
          </p>
        ) : null}
        {!setup.done ? <ActiveStep setup={setup} /> : null}
      </div>
    </>
  );
}

function ActiveStep({ setup }: { setup: InferenceSetupController }) {
  switch (setup.step) {
    case "openai":
      return (
        <OpenAiStep
          apiKey={setup.openaiKey}
          model={setup.openaiModel}
          profileName={setup.profileNameFor(setup.openaiModel, "OpenAI")}
          submitting={setup.submitting}
          onApiKeyChange={setup.setOpenaiKey}
          onModelChange={setup.setOpenaiModel}
          onProfileNameChange={setup.setProfileName}
          onSubmit={() => void setup.submitOpenai()}
        />
      );
    case "local":
      return (
        <LocalStep
          backendName={setup.backendNameFor("Local server", setup.localUrl)}
          detection={setup.detection}
          model={setup.localModel}
          profileName={setup.profileNameFor(
            setup.localModel,
            "Local server",
            setup.localUrl,
          )}
          submitting={setup.submitting}
          url={setup.localUrl}
          onBackendNameChange={setup.setBackendName}
          onDetect={() => void setup.reprobeLocal()}
          onModelChange={setup.setLocalModel}
          onProfileNameChange={setup.setProfileName}
          onSubmit={() => void setup.submitLocal()}
          onUrlChange={setup.setLocalUrl}
        />
      );
    case "custom":
      return (
        <CustomStep
          apiKey={setup.customKey}
          backendName={setup.backendNameFor("Custom backend", setup.customUrl)}
          model={setup.customModel}
          profileName={setup.profileNameFor(
            setup.customModel,
            "Custom backend",
            setup.customUrl,
          )}
          submitting={setup.submitting}
          url={setup.customUrl}
          onApiKeyChange={setup.setCustomKey}
          onBackendNameChange={setup.setBackendName}
          onModelChange={setup.setCustomModel}
          onProfileNameChange={setup.setProfileName}
          onSubmit={() => void setup.submitCustom()}
          onUrlChange={setup.setCustomUrl}
        />
      );
    case "grok":
      return (
        <GrokStep
          authUrl={setup.grokAuthUrl}
          profileName={setup.profileNameFor(
            GROK_DEFAULT_MODEL,
            "Grok subscription",
          )}
          signingIn={setup.signingIn}
          submitting={setup.submitting}
          onCancel={setup.cancelAndClose}
          onProfileNameChange={setup.setProfileName}
          onSubmit={() => void setup.signInWithGrok()}
        />
      );
    case "google":
      return (
        <GoogleStep
          authUrl={setup.googleAuthUrl}
          profileName={setup.profileNameFor(
            GOOGLE_AI_ULTRA_DEFAULT_MODEL,
            "Google AI Ultra",
          )}
          signingIn={setup.signingIn}
          submitting={setup.submitting}
          onCancel={setup.cancelAndClose}
          onProfileNameChange={setup.setProfileName}
          onSubmit={() => void setup.signInWithGoogle()}
        />
      );
    case "codex":
      return (
        <CodexStep
          authUrl={setup.codexAuthUrl}
          profileName={setup.profileNameFor(
            CODEX_DEFAULT_MODEL,
            "ChatGPT / Codex",
          )}
          signingIn={setup.signingIn}
          submitting={setup.submitting}
          onCancel={setup.cancelAndClose}
          onProfileNameChange={setup.setProfileName}
          onSubmit={() => void setup.signInWithChatGpt()}
        />
      );
    default:
      return null;
  }
}
