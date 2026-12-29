import type { ReactNode } from "react";
import { Button } from "@gents/ui/components/button";
import { useSetupCatalog } from "@/ui/hooks/useProviders";
import type { SUBSCRIPTION } from "./inferenceKinds";

export function ProviderSignIn({
  subscription,
  children,
}: {
  subscription: (typeof SUBSCRIPTION)[string];
  children: ReactNode;
}) {
  const { catalog, error, retry } = useSetupCatalog();
  if (error)
    return (
      <Button size="sm" variant="outline" onClick={retry}>
        Retry loading sign-in options
      </Button>
    );
  if (!catalog) return null;
  const supported = catalog.providers.some(
    (provider) =>
      provider.id === subscription.providerId &&
      provider.authMethods.includes(subscription.authMethod),
  );
  return supported ? (
    children
  ) : (
    <span className="text-xs text-muted-foreground">Sign in from the desktop app.</span>
  );
}
