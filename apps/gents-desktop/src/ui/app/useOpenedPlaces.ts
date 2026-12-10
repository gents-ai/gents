import { useEffect } from "react";
import {
  inNativeShell,
  listenToWindow,
  OPEN_PLACE_EVENT,
  type OpenPlace,
} from "../../lib/nativeShell";
import { navigate, parseRoute, type Route } from "../lib/router";

/** This view goes where another window sent it: the place a clicked
    notification was about, opened in the view the person used last. The
    path is read as any of the app's own; one that names nothing opens the
    default place. */
export function useOpenedPlaces(go: (to: Route) => void = navigate) {
  useEffect(() => {
    if (!inNativeShell()) return;
    const stop = listenToWindow<OpenPlace>(OPEN_PLACE_EVENT, (asked) => {
      if (typeof asked?.path === "string") go(parseRoute(asked.path));
    });
    return () =>
      void stop.then(
        (unlisten) => unlisten(),
        () => {},
      );
  }, [go]);
}
