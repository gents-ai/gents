export function BackendNameField({
  backendName,
  submitting,
  onChange,
}: {
  backendName: string;
  submitting: boolean;
  onChange: (value: string) => void;
}) {
  return (
    <label className="field">
      <span>Backend name</span>
      <input
        data-testid="inference-backend-name"
        disabled={submitting}
        value={backendName}
        onChange={(event) => onChange(event.currentTarget.value)}
      />
    </label>
  );
}

export function ProfileNameField({
  profileName,
  submitting,
  onChange,
}: {
  profileName: string;
  submitting: boolean;
  onChange: (value: string) => void;
}) {
  return (
    <label className="field">
      <span>Profile name</span>
      <input
        data-testid="inference-profile-name"
        disabled={submitting}
        value={profileName}
        onChange={(event) => onChange(event.currentTarget.value)}
      />
    </label>
  );
}
