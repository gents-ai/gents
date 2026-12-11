import { inferenceActivityStatus } from "@source-inc/gents-desktop-chat";
import { Button } from "@gents/ui/components/button";
import { useFleet } from "@/hooks/useFleet";
import { href } from "@/lib/router";
import { nodeOf } from "../../../hooks/fleetStore";
import { Notice } from "../../components/Notice";
import { ProviderLogo } from "../ProviderLogo";

export function useAgentInference(nodeDid: string | null, agentDid: string | null) {
  const node = useFleet((state) => (nodeDid ? nodeOf(state, nodeDid) : null));
  const agent =
    node?.agents.find((entry) => entry.agentDid === agentDid) ??
    node?.agents.find((entry) => entry.isDefault);
  const profile = node?.inferenceProfiles.find(
    (entry) => entry.profile_id === agent?.inferenceProfileId,
  );
  const backend = node?.inferenceBackends.find(
    (entry) => entry.backendId === profile?.backend_id,
  );
  return { profile, backend };
}

/** In place of the run's line while the provider refuses the model until the
    account buys usage credits: the runtime keeps retrying, so the person is
    shown why and where to change the agent's model. */
export function CreditsRequiredNotice({
  nodeDid,
  agentDid,
}: {
  nodeDid: string | null;
  agentDid: string | null;
}) {
  const status = inferenceActivityStatus("credits_required")!;
  const { profile, backend } = useAgentInference(nodeDid, agentDid);
  const model =
    backend?.advertisedModels?.find((entry) => entry.model_name === profile?.model_name)
      ?.display_name ?? profile?.model_name;
  const profilePage = nodeDid
    ? href({
        name: "agent",
        nodeDid,
        section: "profiles",
        ...(profile ? { item: profile.profile_id } : {}),
      })
    : null;
  return (
    <Notice
      tone="warning"
      aria-label="Usage credits required"
      data-testid="credits-required"
      className="my-2"
      icon={
        backend ? (
          <ProviderLogo
            kind={backend.providerKind}
            endpoint={backend.endpoint}
            className="size-4"
          />
        ) : undefined
      }
      title={model ? `${model} needs usage credits` : status.label}
      description={status.detail}
      actions={
        <>
          {profilePage && (
            <Button
              size="sm"
              variant="outline"
              nativeButton={false}
              render={<a href={profilePage} />}
            >
              Change model
            </Button>
          )}
        </>
      }
    />
  );
}
