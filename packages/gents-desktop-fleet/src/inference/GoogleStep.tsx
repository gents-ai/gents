import { ProfileNameField } from "./ProfileNameField.js";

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
