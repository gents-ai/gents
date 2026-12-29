import { inferenceActivityStatus } from "@source-inc/gents-desktop-chat";
import { Button } from "@gents/ui/components/button";
import { useFleet } from "@/ui/hooks/useFleet";
import { href } from "@/ui/lib/router";
import { nodeOf } from "@/hooks/fleetStore";
import { Notice } from "@/ui/components/Notice";
import { ProviderLogo } from "@/ui/screens/ProviderLogo";

function useRefusedInference(
  nodeDid: string | null,
  agentDid: string | null,
  refusedModel: string | null,
) {
  const node = useFleet((state) => (nodeDid ? nodeOf(state, nodeDid) : null));
  const agent =
    node?.agents.find((entry) => entry.agentDid === agentDid) ??
    node?.agents.find((entry) => entry.isDefault);
  const profile = node?.inferenceProfiles.find(
    (entry) => entry.profile_id === agent?.inferenceProfileId,
  );
  const current = node?.inferenceBackends.find(
    (entry) => entry.backendId === profile?.backend_id,
  );
  const advertised = (entry: typeof current) =>
    entry?.advertisedModels?.find((model) => model.model_name === refusedModel);
  const backend =
    [current, ...(node?.inferenceBackends ?? [])].find(advertised) ??
    (profile?.model_name === refusedModel ? current : undefined);
  return {
    profile,
    backend,
    model: advertised(backend)?.display_name ?? refusedModel,
  };
}

/** In place of the run's line while the provider refuses the model until the
    account buys usage credits: the runtime keeps retrying, so the person is
    shown why and where to change the agent's model. The request keeps the model
    it started with, so the notice names that one whatever the agent uses now. */
export function CreditsRequiredNotice({
  nodeDid,
  agentDid,
  refusedModel,
}: {
  nodeDid: string | null;
  agentDid: string | null;
  refusedModel: string | null;
}) {
  const status = inferenceActivityStatus("credits_required")!;
  const { profile, backend, model } = useRefusedInference(
    nodeDid,
    agentDid,
    refusedModel,
  );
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
