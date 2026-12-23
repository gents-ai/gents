export type RuntimeInvitePreview = {
  link: string;
  nodeDid: string;
  adminDid: string;
  graphql: string;
  label: string;
  scope: string;
  issuedAt: string;
  expiresAt: string;
  expired: boolean;
};

const INVITE_FIELDS = [
  "v",
  "id",
  "node",
  "admin",
  "graphql",
  "label",
  "scope",
  "issued",
  "expires",
  "sig",
] as const;

export function parseRuntimeInvite(value: string): RuntimeInvitePreview | null {
  const link = value.trim();
  if (!link.startsWith("gents://invite")) return null;
  let url: URL;
  try {
    url = new URL(link);
  } catch {
    return null;
  }
  if (url.protocol !== "gents:" || url.hostname !== "invite") return null;
  if (url.pathname !== "" && url.pathname !== "/") return null;
  if (url.hash) return null;
  const keys = [...url.searchParams.keys()];
  if (
    keys.length !== INVITE_FIELDS.length ||
    INVITE_FIELDS.some((field) => !url.searchParams.has(field)) ||
    keys.some((key) => !INVITE_FIELDS.includes(key as (typeof INVITE_FIELDS)[number]))
  ) {
    return null;
  }
  const field = (name: (typeof INVITE_FIELDS)[number]) =>
    url.searchParams.get(name) ?? "";
  if (field("v") !== "1" || field("scope") !== "node") return null;
  const graphql = field("graphql");
  let endpoint: URL;
  try {
    endpoint = new URL(graphql);
  } catch {
    return null;
  }
  if (
    (endpoint.protocol !== "http:" && endpoint.protocol !== "https:") ||
    endpoint.username ||
    endpoint.password ||
    endpoint.search ||
    endpoint.hash ||
    !endpoint.pathname.endsWith("/api/v0/graphql")
  ) {
    return null;
  }
  const issued = Date.parse(field("issued"));
  const expires = Date.parse(field("expires"));
  if (!Number.isFinite(issued) || !Number.isFinite(expires) || expires <= issued) {
    return null;
  }
  const required = ["id", "node", "admin", "label", "sig"] as const;
  if (required.some((name) => !field(name).trim())) return null;
  return {
    link,
    nodeDid: field("node"),
    adminDid: field("admin"),
    graphql,
    label: field("label"),
    scope: field("scope"),
    issuedAt: field("issued"),
    expiresAt: field("expires"),
    expired: expires <= Date.now(),
  };
}
