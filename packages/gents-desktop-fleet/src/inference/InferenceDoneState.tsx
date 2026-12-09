import type { InferenceSetupController } from "./useInferenceSetup.js";

export function InferenceDoneState({
  setup,
}: {
  setup: InferenceSetupController;
}) {
  const profile = setup.savedProfile;
  return (
    <div className="inference-wizard-done" data-testid="inference-wizard-done">
      <p className="inference-wizard-success">Inference is set up.</p>
      <p className="muted">{setup.done}</p>
      {profile ? (
        <div data-testid="inference-saved-profile">
          <p>
            Profile <strong>{profile.displayName}</strong>
          </p>
          <p className="muted">Model {profile.modelName}</p>
          {setup.openProfile ? (
            <button
              className="ghost-button"
              data-testid="inference-open-profile"
              onClick={() => setup.openProfile?.(profile.profileId)}
              type="button"
            >
              Open profile
            </button>
          ) : null}
        </div>
      ) : null}
      {setup.codexResult ? (
        <p className="muted">
          Signed in
          {setup.codexResult.chatgptPlanType
            ? ` · ${setup.codexResult.chatgptPlanType} plan`
            : ""}
          {setup.codexResult.accountId
            ? ` · ${setup.codexResult.accountId}`
            : ""}
        </p>
      ) : null}
      {setup.grokResult ? (
        <p className="muted">
          Signed in with Grok · credential {setup.grokResult.credentialId}
        </p>
      ) : null}
      {setup.googleResult ? (
        <p className="muted">
          Signed in with Google AI Ultra · credential{" "}
          {setup.googleResult.credentialId}
        </p>
      ) : null}
    </div>
  );
}
