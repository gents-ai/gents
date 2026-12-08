/** `ClientRuntimeAccess.Standing`: where this device's retained access
    request stands. */
export type AccessStanding =
  "waiting" | "approved" | "connected" | "declined" | "revoked" | "refused";

/** `ClientRuntimeAccess.standing`: a ready connection outranks every saved
    answer; otherwise the node's saved answer speaks, and an approval the node
    still refuses is `refused`. `saved` is the request's saved answer and
    `connection` the node's runtime connection status. */
export function accessStanding(
  saved: string | null | undefined,
  connection: string | null | undefined,
): AccessStanding {
  if (connection === "connected") return "connected";
  if (saved === "rejected") return "declined";
  if (saved === "revoked") return "revoked";
  if (saved === "approved") return connection === "refused" ? "refused" : "approved";
  return "waiting";
}

/** What a standing that needs a new request says, or null while the request
    can still succeed by itself. `node` names the node. */
export function accessFailure(standing: AccessStanding, node: string): string | null {
  switch (standing) {
    case "declined":
      return `${node} declined this device. Request access again, then ask its owner to approve.`;
    case "revoked":
      return "Access revoked";
    case "refused":
      return "Access refused";
    default:
      return null;
  }
}
