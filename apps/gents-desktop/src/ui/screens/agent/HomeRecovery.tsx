import { useEffect, useState } from "react";
import { Button } from "@gents/ui/components/button";
import { useApp } from "@/ui/app/AppContext";
import { errorMessage } from "@/ui/screens/sharing/parts";

type Step = "idle" | "confirming" | "recovering" | "recovered";

/** Recovering a home shared between devices on this device, with this app's
    account key, once the device that ran the home is lost. Shown only where
    this device keeps the home as a backup. */
export function HomeRecovery({ nodeDid, name }: { nodeDid: string; name: string }) {
  const { actions } = useApp();
  const [available, setAvailable] = useState(false);
  const [step, setStep] = useState<Step>("idle");
  const [failure, setFailure] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    actions.homeRecoveryAvailable(nodeDid).then(
      (answer) => live && setAvailable(answer),
      () => live && setAvailable(false),
    );
    return () => {
      live = false;
    };
  }, [actions, nodeDid]);

  const recover = async () => {
    setStep("recovering");
    setFailure(null);
    try {
      await actions.recoverHome(nodeDid);
      setStep("recovered");
    } catch (cause) {
      setFailure(errorMessage(cause));
      setStep("confirming");
    }
  };

  if (!available && step !== "recovered") return null;
  return (
    <section className="mb-8" data-testid="home-recovery">
      <h3 className="mb-1 text-sm font-medium text-heading">
        Recover this home on this device
      </h3>
      <p className="mb-3 text-xs text-muted-foreground">
        {`If the device that ran ${name} is lost, this device can run it instead.`}
      </p>
      {step === "recovered" ? (
        <p role="status" className="text-sm">
          {`This device now runs ${name}.`}
        </p>
      ) : step === "idle" ? (
        <Button variant="outline" size="sm" onClick={() => setStep("confirming")}>
          Recover here…
        </Button>
      ) : (
        <div className="flex flex-col gap-2">
          <p className="text-sm">
            {`Only do this when the other device is gone for good. Anything it changed that this device never received is lost.`}
          </p>
          <div className="flex flex-wrap gap-2">
            <Button
              variant="destructive"
              size="sm"
              disabled={step === "recovering"}
              onClick={() => void recover()}
            >
              {step === "recovering" ? "Recovering…" : `Run ${name} on this device`}
            </Button>
            <Button
              variant="quiet"
              size="sm"
              disabled={step === "recovering"}
              onClick={() => {
                setFailure(null);
                setStep("idle");
              }}
            >
              Cancel
            </Button>
          </div>
        </div>
      )}
      {failure && (
        <p role="alert" className="mt-2 text-sm break-words text-destructive">
          {`Couldn't recover ${name} here: ${failure}`}
        </p>
      )}
    </section>
  );
}
