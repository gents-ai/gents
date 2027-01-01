import { useEffect, useState } from "react";

import {
  LOCAL_PROBE_URLS,
  OLLAMA_DEFAULT_URL,
  type Detection,
} from "./constants.js";
import type { InferenceSetupOptions } from "./types.js";

export function useLocalDetection(
  onProbeInferenceEndpoint: undefined | InferenceSetupOptions["onProbeInferenceEndpoint"],
) {
  const [localUrl, setLocalUrl] = useState(OLLAMA_DEFAULT_URL);
  const [localModel, setLocalModel] = useState("");
  const [detection, setDetection] = useState<Detection>({
    status: "idle",
    url: "",
    models: [],
  });

  useEffect(() => {
    if (!onProbeInferenceEndpoint) return;
    let cancelled = false;
    (async () => {
      setDetection({ status: "probing", url: "", models: [] });
      for (const url of LOCAL_PROBE_URLS) {
        try {
          const result = await onProbeInferenceEndpoint(url);
          if (cancelled) return;
          if (result.reachable && result.models.length > 0) {
            setDetection({ status: "found", url, models: result.models });
            setLocalUrl(url);
            setLocalModel(result.models[0]);
            return;
          }
        } catch {
          if (cancelled) return;
        }
      }
      if (!cancelled) setDetection({ status: "none", url: "", models: [] });
    })();
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  async function reprobeLocal() {
    const url = localUrl.trim();
    if (!url || !onProbeInferenceEndpoint) return;
    setDetection({ status: "probing", url, models: [] });
    try {
      const result = await onProbeInferenceEndpoint(url);
      if (result.reachable && result.models.length > 0) {
        setDetection({ status: "found", url, models: result.models });
        setLocalModel((current) => current || result.models[0]);
      } else {
        setDetection({ status: "none", url, models: [] });
      }
    } catch {
      setDetection({ status: "none", url, models: [] });
    }
  }

  return {
    detection,
    localModel,
    localUrl,
    reprobeLocal: onProbeInferenceEndpoint ? reprobeLocal : undefined,
    setLocalModel,
    setLocalUrl,
  };
}
