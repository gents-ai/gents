import { Button } from "@gents/ui/components/button";
import { useApp } from "@/ui/app/AppContext";
import { Row } from "@/ui/screens/agent/rows";

/** Where no node runs beside this app, the way back to connecting to a node:
    forgets the app's identity, its nodes and its history, after showing what
    would go. */
export function StartFreshRow() {
  const { lifecycle } = useApp();
  const home = lifecycle.home;
  if (!home.canFullReset || !home.resetsClientOnly) return null;
  return (
    <Row
      label="Start fresh"
      description="Forget this app's identity, its nodes and its history, then connect to a node again."
    >
      <Button
        variant="destructive"
        data-testid="settings-start-fresh"
        onClick={() => void home.previewReset()}
      >
        Start fresh…
      </Button>
    </Row>
  );
}
