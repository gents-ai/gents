import { useEffect, useRef, useState } from "react";

import {
  LOCAL_PROBE_URLS,
  OLLAMA_DEFAULT_URL,
  type Detection,
} from "./constants.js";
import type { InferenceSetupOptions } from "./types.js";

export function useLocalDetection(
  onProbeInferenceEndpoint: undefined | InferenceSetupOptions["onProbeInferenceEndpoint"],
) {
  const generation = useRef<symbol | null>(null);
  const [editedUrl, setLocalUrl] = useState<string>();
  const [editedModel, setLocalModel] = useState<string>();
  const [detection, setDetection] = useState<Detection>({
    status: "idle",
    url: "",
    models: [],
  });

  useEffect(() => {
    if (!onProbeInferenceEndpoint) {
      setDetection({ status: "idle", url: "", models: [] });
      return;
    }
    const attempt = Symbol();
    generation.current = attempt;
    (async () => {
      setDetection({ status: "probing", url: "", models: [] });
      for (const url of LOCAL_PROBE_URLS) {
        try {
          const result = await onProbeInferenceEndpoint(url);
          if (attempt !== generation.current) return;
          if (result.reachable && result.models.length > 0) {
            setDetection({ status: "found", url, models: result.models });
            return;
          }
        } catch {
          if (attempt !== generation.current) return;
        }
      }
      if (attempt === generation.current) setDetection({ status: "none", url: "", models: [] });
    })();
    return () => {
      generation.current = null;
    };
  }, [onProbeInferenceEndpoint]);

  const found = detection.status === "found";
  const localUrl = editedUrl ?? (found ? detection.url : OLLAMA_DEFAULT_URL);
  const localModel = editedModel ?? (found ? detection.models[0] : "");

  async function reprobeLocal() {
    const url = localUrl.trim();
    if (!url || !onProbeInferenceEndpoint) return;
    const attempt = Symbol();
    generation.current = attempt;
    setDetection({ status: "probing", url, models: [] });
    try {
      const result = await onProbeInferenceEndpoint(url);
      if (attempt !== generation.current) return;
      if (result.reachable && result.models.length > 0) {
        setDetection({ status: "found", url, models: result.models });
      } else {
        setDetection({ status: "none", url, models: [] });
      }
    } catch {
      if (attempt !== generation.current) return;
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
