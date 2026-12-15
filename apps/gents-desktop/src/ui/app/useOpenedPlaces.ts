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
    default place. A place that names no node is opened on the sender's,
    which this view selects first. */
export function useOpenedPlaces(
  selectNode: (nodeDid: string) => void,
  go: (to: Route) => void = navigate,
) {
  useEffect(() => {
    if (!inNativeShell()) return;
    const stop = listenToWindow<OpenPlace>(OPEN_PLACE_EVENT, (asked) => {
      if (typeof asked?.path !== "string") return;
      const to = parseRoute(asked.path);
      if (typeof asked.nodeDid === "string" && !("nodeDid" in to && to.nodeDid))
        selectNode(asked.nodeDid);
      go(to);
    });
    return () =>
      void stop.then(
        (unlisten) => unlisten(),
        () => {},
      );
  }, [selectNode, go]);
}
