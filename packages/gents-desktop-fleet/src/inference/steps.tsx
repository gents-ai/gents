import type { Detection } from "./constants.js";
import { BackendNameField, ProfileNameField } from "./ProfileNameField.js";

export function OpenAiStep({
  apiKey,
  model,
  profileName,
  submitting,
  onApiKeyChange,
  onModelChange,
  onProfileNameChange,
  onSubmit,
}: {
  apiKey: string;
  model: string;
  profileName: string;
  submitting: boolean;
  onApiKeyChange: (value: string) => void;
  onModelChange: (value: string) => void;
  onProfileNameChange: (value: string) => void;
  onSubmit: () => void;
}) {
  return (
    <div className="inference-wizard-form">
      <label className="field">
        <span>OpenAI API key</span>
        <input
          autoFocus
          data-testid="inference-openai-key"
          placeholder="sk-…"
          type="password"
          value={apiKey}
          onChange={(event) => onApiKeyChange(event.currentTarget.value)}
        />
      </label>
      <label className="field">
        <span>Model</span>
        <input
          data-testid="inference-openai-model"
          value={model}
          onChange={(event) => onModelChange(event.currentTarget.value)}
        />
      </label>
      <ProfileNameField
        profileName={profileName}
        submitting={submitting}
        onChange={onProfileNameChange}
      />
      <p className="muted small">
        The key is stored in the backend document on this agent.
      </p>
      <div className="inference-wizard-actions">
        <button
          className="primary-button"
          data-testid="inference-openai-save"
          disabled={
            submitting || !apiKey.trim() || !model.trim() || !profileName.trim()
          }
          onClick={onSubmit}
          type="button"
        >
          {submitting ? "Saving…" : "Save"}
        </button>
      </div>
    </div>
  );
}

export function LocalStep({
  backendName,
  detection,
  model,
  profileName,
  submitting,
  url,
  onBackendNameChange,
  onDetect,
  onModelChange,
  onProfileNameChange,
  onSubmit,
  onUrlChange,
}: {
  backendName: string;
  detection: Detection;
  model: string;
  profileName: string;
  submitting: boolean;
  url: string;
  onBackendNameChange: (value: string) => void;
  onDetect: () => void;
  onModelChange: (value: string) => void;
  onProfileNameChange: (value: string) => void;
  onSubmit: () => void;
  onUrlChange: (value: string) => void;
}) {
  return (
    <div className="inference-wizard-form">
      <label className="field">
        <span>Local server base URL</span>
        <div className="inference-wizard-inline">
          <input
            data-testid="inference-local-url"
            value={url}
            onChange={(event) => onUrlChange(event.currentTarget.value)}
          />
          <button
            className="ghost-button"
            disabled={submitting || detection.status === "probing"}
            onClick={onDetect}
            type="button"
          >
            {detection.status === "probing" ? "Detecting…" : "Detect"}
          </button>
        </div>
      </label>
      <BackendNameField
        backendName={backendName}
        submitting={submitting}
        onChange={onBackendNameChange}
      />
      <LocalDetectionHint detection={detection} />
      {detection.status === "found" && detection.models.length > 0 ? (
        <label className="field">
          <span>Model</span>
          <select
            data-testid="inference-local-model"
            value={model}
            onChange={(event) => onModelChange(event.currentTarget.value)}
          >
            {detection.models.map((entry) => (
              <option key={entry} value={entry}>
                {entry}
              </option>
            ))}
          </select>
        </label>
      ) : (
        <label className="field">
          <span>Model name</span>
          <input
            data-testid="inference-local-model"
            value={model}
            onChange={(event) => onModelChange(event.currentTarget.value)}
          />
        </label>
      )}
      <ProfileNameField
        profileName={profileName}
        submitting={submitting}
        onChange={onProfileNameChange}
      />
      <div className="inference-wizard-actions">
        <button
          className="primary-button"
          data-testid="inference-local-save"
          disabled={
            submitting ||
            !url.trim() ||
            !model.trim() ||
            !backendName.trim() ||
            !profileName.trim()
          }
          onClick={onSubmit}
          type="button"
        >
          {submitting ? "Saving…" : "Save"}
        </button>
      </div>
    </div>
  );
}

export function CustomStep({
  apiKey,
  backendName,
  model,
  profileName,
  submitting,
  url,
  onApiKeyChange,
  onBackendNameChange,
  onModelChange,
  onProfileNameChange,
  onSubmit,
  onUrlChange,
}: {
  apiKey: string;
  backendName: string;
  model: string;
  profileName: string;
  submitting: boolean;
  url: string;
  onApiKeyChange: (value: string) => void;
  onBackendNameChange: (value: string) => void;
  onModelChange: (value: string) => void;
  onProfileNameChange: (value: string) => void;
  onSubmit: () => void;
  onUrlChange: (value: string) => void;
}) {
  return (
    <div className="inference-wizard-form">
      <label className="field">
        <span>Backend base URL (incl. /v1)</span>
        <input
          autoFocus
          data-testid="inference-custom-url"
          placeholder="https://…/v1"
          value={url}
          onChange={(event) => onUrlChange(event.currentTarget.value)}
        />
      </label>
      <BackendNameField
        backendName={backendName}
        submitting={submitting}
        onChange={onBackendNameChange}
      />
      <label className="field">
        <span>Model name</span>
        <input
          data-testid="inference-custom-model"
          value={model}
          onChange={(event) => onModelChange(event.currentTarget.value)}
        />
      </label>
      <label className="field">
        <span>API key (optional)</span>
        <input
          data-testid="inference-custom-key"
          type="password"
          value={apiKey}
          onChange={(event) => onApiKeyChange(event.currentTarget.value)}
        />
      </label>
      <ProfileNameField
        profileName={profileName}
        submitting={submitting}
        onChange={onProfileNameChange}
      />
      <div className="inference-wizard-actions">
        <button
          className="primary-button"
          data-testid="inference-custom-save"
          disabled={
            submitting ||
            !url.trim() ||
            !model.trim() ||
            !backendName.trim() ||
            !profileName.trim()
          }
          onClick={onSubmit}
          type="button"
        >
          {submitting ? "Saving…" : "Save"}
        </button>
      </div>
    </div>
  );
}

export function CodexStep({
  authUrl,
  profileName,
  signingIn,
  submitting,
  onCancel,
  onProfileNameChange,
  onSubmit,
}: {
  authUrl: string | null;
  profileName: string;
  signingIn: boolean;
  submitting: boolean;
  onCancel: () => void;
  onProfileNameChange: (value: string) => void;
  onSubmit: () => void;
}) {
  return (
    <div className="inference-wizard-form">
      <p className="muted">
        Use your ChatGPT subscription. A browser window opens for you to sign
        in; the credential is stored on this agent and refreshed automatically.
      </p>
      {submitting && authUrl ? (
        <p className="muted small">
          Didn’t the browser open?{" "}
          <span className="mono inference-wizard-authurl">{authUrl}</span>
        </p>
      ) : null}
      <ProfileNameField
        profileName={profileName}
        submitting={submitting}
        onChange={onProfileNameChange}
      />
      <div className="inference-wizard-actions">
        {signingIn ? (
          <button
            className="ghost-button"
            data-testid="inference-codex-cancel"
            onClick={onCancel}
            type="button"
          >
            Cancel sign-in
          </button>
        ) : null}
        <button
          className="primary-button"
          data-testid="inference-codex-signin"
          disabled={submitting || !profileName.trim()}
          onClick={onSubmit}
          type="button"
        >
          {submitting ? "Waiting for sign-in…" : "Sign in with ChatGPT"}
        </button>
      </div>
    </div>
  );
}

export function GrokStep({
  authUrl,
  profileName,
  signingIn,
  submitting,
  onCancel,
  onProfileNameChange,
  onSubmit,
}: {
  authUrl: string | null;
  profileName: string;
  signingIn: boolean;
  submitting: boolean;
  onCancel: () => void;
  onProfileNameChange: (value: string) => void;
  onSubmit: () => void;
}) {
  return (
    <div className="inference-wizard-form">
      <p className="muted">
        Use SuperGrok or an eligible X Premium+ subscription. Open the device
        code URL, approve access, and the credential is stored on this agent
        (refreshed automatically; no console.x.ai API key).
      </p>
      {submitting && authUrl ? (
        <p className="muted small">
          Open this URL to finish sign-in:{" "}
          <span className="mono inference-wizard-authurl">{authUrl}</span>
        </p>
      ) : null}
      <ProfileNameField
        profileName={profileName}
        submitting={submitting}
        onChange={onProfileNameChange}
      />
      <div className="inference-wizard-actions">
        {signingIn ? (
          <button
            className="ghost-button"
            data-testid="inference-grok-cancel"
            onClick={onCancel}
            type="button"
          >
            Cancel sign-in
          </button>
        ) : null}
        <button
          className="primary-button"
          data-testid="inference-grok-signin"
          disabled={submitting || !profileName.trim()}
          onClick={onSubmit}
          type="button"
        >
          {submitting ? "Waiting for sign-in…" : "Sign in with Grok"}
        </button>
      </div>
    </div>
  );
}

export function GoogleStep({
  authUrl,
  profileName,
  signingIn,
  submitting,
  onCancel,
  onProfileNameChange,
  onSubmit,
}: {
  authUrl: string | null;
  profileName: string;
  signingIn: boolean;
  submitting: boolean;
  onCancel: () => void;
  onProfileNameChange: (value: string) => void;
  onSubmit: () => void;
}) {
  return (
    <div className="inference-wizard-form">
      <p className="muted">
        Use your personal Google AI Ultra plan. A browser window opens for you
        to sign in; the credential is stored on this agent and refreshed
        automatically. Usage via third-party apps is governed by Google&apos;s
        Gemini API Unpaid Services Terms
        (https://ai.google.dev/gemini-api/terms#unpaid-services).
      </p>
      {submitting && authUrl ? (
        <p className="muted small">
          Didn&apos;t the browser open?{" "}
          <span className="mono inference-wizard-authurl">{authUrl}</span>
        </p>
      ) : null}
      <ProfileNameField
        profileName={profileName}
        submitting={submitting}
        onChange={onProfileNameChange}
      />
      <div className="inference-wizard-actions">
        {signingIn ? (
          <button
            className="ghost-button"
            data-testid="inference-google-cancel"
            onClick={onCancel}
            type="button"
          >
            Cancel sign-in
          </button>
        ) : null}
        <button
          className="primary-button"
          data-testid="inference-google-signin"
          disabled={submitting || !profileName.trim()}
          onClick={onSubmit}
          type="button"
        >
          {submitting ? "Waiting for sign-in…" : "Sign in with Google"}
        </button>
      </div>
    </div>
  );
}

function LocalDetectionHint({ detection }: { detection: Detection }) {
  if (detection.status === "found") {
    return (
      <p className="muted small">
        Detected a running server at {detection.url}.
      </p>
    );
  }
  if (detection.status === "none") {
    return (
      <p className="muted small">
        No local server detected. Start one (Ollama or llama-server), then
        Detect.
      </p>
    );
  }
  return null;
}
